//! 国密 SSL 用的证书和私钥：读取 PEM 文件，校验证书链、有效期和主机名。
//!
//! 只认 SM2 密钥和 SM2withSM3 签名。系统里没有国密的根证书，要校验时必须指定 CA 证书。

use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::{Aes128, Aes256};
use base64::Engine;
use cipher::{BlockCipherDecrypt, KeyInit};
use hmac::Mac;
use ring::pbkdf2;
use sm2::dsa::signature::{Signer, Verifier};
use sm2::dsa::{Signature, SigningKey, VerifyingKey};
use sm2::pkcs8::DecodePrivateKey;
use sm2::{PublicKey, SecretKey};
use sm4::Sm4;
use thiserror::Error;
use x509_cert::Certificate;
use x509_cert::der::{Decode, Encode, oid::ObjectIdentifier};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, KeyUsage, SubjectAltName};

use crate::tlcp::mac;

/// 签名时混入的默认用户标识。
const DIST_ID: &str = "1234567812345678";
const EC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const SM2_CURVE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.156.10197.1.301");
const SM2_SM3: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.156.10197.1.501");
/// 证书链最多几级。
const MAX_DEPTH: usize = 6;
/// 私钥文件的密钥派生最多迭代多少次，防止坏文件让程序停住。
const MAX_ITERATIONS: u32 = 10_000_000;

/// 证书或私钥不能用。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CertError {
    #[error("a CA certificate is required to verify the server certificate")]
    NoCa,
    #[error("the server certificate is not signed by a trusted CA")]
    Untrusted,
    #[error("the server certificate has expired or is not valid yet")]
    Expired,
    #[error("the server certificate is not valid for {0}")]
    Host(String),
    #[error("the server requires a client certificate")]
    ClientRequired,
    #[error("cannot read the certificate: {0}")]
    File(String),
    #[error("cannot read the private key: {0}")]
    Key(String),
    #[error("the private key is encrypted, and the password is missing or wrong")]
    Password,
    #[error("the private key does not match the client certificate")]
    Mismatch,
}

type Result<T> = std::result::Result<T, CertError>;

/// 证书校验到什么程度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    /// 只加密，不校验。
    None,
    /// 只校验由信任的 CA 签发。
    Ca,
    /// 还要和主机名一致。
    Full,
}

/// 一张证书和它的原文。
#[derive(Clone)]
pub struct Cert {
    der: Vec<u8>,
    parsed: Certificate,
}

impl Cert {
    pub fn parse(der: &[u8]) -> Result<Self> {
        let parsed = Certificate::from_der(der).map_err(|e| CertError::File(e.to_string()))?;
        Ok(Cert {
            der: der.to_vec(),
            parsed,
        })
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// SM2 公钥，不是 SM2 的报错。
    pub fn public_key(&self) -> Result<PublicKey> {
        let spki = self.parsed.tbs_certificate().subject_public_key_info();
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.decode_as::<ObjectIdentifier>().ok());
        if spki.algorithm.oid != EC_KEY || curve != Some(SM2_CURVE) {
            return Err(CertError::File("not an SM2 certificate".into()));
        }
        PublicKey::from_sec1_bytes(spki.subject_public_key.raw_bytes())
            .map_err(|_| CertError::File("invalid SM2 public key".into()))
    }

    /// 用这张证书的公钥验证签名，data 按顺序连在一起。
    pub fn verify(&self, data: &[u8], sig: &[u8]) -> bool {
        let Ok(key) = self.public_key() else {
            return false;
        };
        let (Ok(key), Ok(sig)) = (VerifyingKey::new(DIST_ID, key), Signature::from_der(sig)) else {
            return false;
        };
        key.verify(data, &sig).is_ok()
    }

    /// 由 issuer 签发。
    fn issued_by(&self, issuer: &Cert) -> bool {
        self.parsed.tbs_certificate().issuer() == issuer.parsed.tbs_certificate().subject()
            && self.parsed.signature_algorithm().oid == SM2_SM3
            && tbs(&self.der).is_some_and(|t| issuer.verify(t, self.parsed.signature().raw_bytes()))
    }

    fn valid_at(&self, now: Duration) -> bool {
        let v = self.parsed.tbs_certificate().validity();
        v.not_before.to_unix_duration() <= now && now <= v.not_after.to_unix_duration()
    }

    /// 能不能签发证书，below 是它和服务器证书之间还有几级 CA。
    fn is_ca(&self, below: usize) -> bool {
        let t = self.parsed.tbs_certificate();
        let Ok(Some((_, c))) = t.get_extension::<BasicConstraints>() else {
            return false;
        };
        let usage = match t.get_extension::<KeyUsage>() {
            Ok(Some((_, u))) => u.key_cert_sign(),
            Ok(None) => true,
            Err(_) => false,
        };
        c.ca && usage && c.path_len_constraint.is_none_or(|n| below <= n as usize)
    }

    /// 用途里有其中一种，没有写用途时不限制。
    fn allows(&self, check: impl Fn(&KeyUsage) -> bool) -> bool {
        match self.parsed.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, u))) => check(&u),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    fn matches_host(&self, host: &str) -> bool {
        let t = self.parsed.tbs_certificate();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let ip = host.parse::<IpAddr>().ok();
        if let Ok(Some((_, names))) = t.get_extension::<SubjectAltName>() {
            let mut any = false;
            for n in &names.0 {
                match n {
                    GeneralName::DnsName(n) => {
                        any = true;
                        if ip.is_none() && host_matches(n.as_str(), host) {
                            return true;
                        }
                    }
                    GeneralName::IpAddress(b) => {
                        any = true;
                        let same = match ip {
                            Some(IpAddr::V4(a)) => a.octets() == b.as_bytes(),
                            Some(IpAddr::V6(a)) => a.octets() == b.as_bytes(),
                            None => false,
                        };
                        if same {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            // 写了备用名称时不再看通用名称。
            if any {
                return false;
            }
        }
        match t.subject().common_name() {
            Ok(Some(cn)) => {
                let cn = cn.value();
                cn.eq_ignore_ascii_case(host) || ip.is_none() && host_matches(&cn, host)
            }
            _ => false,
        }
    }
}

/// 通配符只能是最左边的一整段。
fn host_matches(pattern: &str, host: &str) -> bool {
    let (p, h) = (pattern.trim_end_matches('.'), host.trim_end_matches('.'));
    if let Some(rest) = p.strip_prefix("*.") {
        return rest.contains('.')
            && h.split_once('.')
                .is_some_and(|(first, tail)| !first.is_empty() && tail.eq_ignore_ascii_case(rest));
    }
    p.eq_ignore_ascii_case(h)
}

/// 读一个 DER 元素：标签、内容、整个元素的长度。
fn element(data: &[u8]) -> Option<(u8, &[u8], usize)> {
    let (&tag, &len) = (data.first()?, data.get(1)?);
    let (head, len) = if len < 0x80 {
        (2, len as usize)
    } else {
        let n = (len & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let bytes = data.get(2..2 + n)?;
        (
            2 + n,
            bytes.iter().fold(0usize, |a, &b| a << 8 | b as usize),
        )
    };
    let end = head.checked_add(len)?;
    Some((tag, data.get(head..end)?, end))
}

/// 序列里的各个元素。
fn elements(mut data: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let (tag, body, len) = element(data)?;
        out.push((tag, body));
        data = &data[len..];
    }
    Some(out)
}

/// 证书里被签名的那一段原文。
fn tbs(cert: &[u8]) -> Option<&[u8]> {
    let (_, body, _) = element(cert)?;
    let (_, _, len) = element(body)?;
    body.get(..len)
}

/// 服务器的两张证书（先签名、后加密）由 roots 里的 CA 签发，都在有效期内，verify 为 Full 时还要和主机名一致。
pub fn check_server(certs: &[Cert], roots: &[Cert], verify: Verify, host: &str) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    check_server_at(certs, roots, verify, host, now)
}

fn check_server_at(
    certs: &[Cert],
    roots: &[Cert],
    verify: Verify,
    host: &str,
    now: Duration,
) -> Result<()> {
    if verify == Verify::None {
        return Ok(());
    }
    if roots.is_empty() {
        return Err(CertError::NoCa);
    }
    let [sign, enc, rest @ ..] = certs else {
        return Err(CertError::Untrusted);
    };
    if !sign.allows(KeyUsage::digital_signature)
        || !enc.allows(|u| u.key_encipherment() || u.data_encipherment() || u.key_agreement())
    {
        return Err(CertError::Untrusted);
    }
    for leaf in [sign, enc] {
        chain(leaf, rest, roots, now)?;
        if verify == Verify::Full && !leaf.matches_host(host) {
            return Err(CertError::Host(host.into()));
        }
    }
    Ok(())
}

fn chain(leaf: &Cert, rest: &[Cert], roots: &[Cert], now: Duration) -> Result<()> {
    let mut cur = leaf;
    for below in 0..MAX_DEPTH {
        if !cur.valid_at(now) {
            return Err(CertError::Expired);
        }
        if roots.iter().any(|r| r.der == cur.der) {
            return Ok(());
        }
        if let Some(root) = roots.iter().find(|r| r.is_ca(below) && cur.issued_by(r)) {
            return if root.valid_at(now) {
                Ok(())
            } else {
                Err(CertError::Expired)
            };
        }
        cur = rest
            .iter()
            .find(|c| c.is_ca(below) && cur.issued_by(c))
            .ok_or(CertError::Untrusted)?;
    }
    Err(CertError::Untrusted)
}

/// PEM 里的各段：标签和内容。段外的文字忽略。
fn pem(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut open: Option<(String, String)> = None;
    for line in text.lines().map(str::trim) {
        if let Some(label) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|s| s.strip_suffix("-----"))
        {
            open = Some((label.to_string(), String::new()));
        } else if line.starts_with("-----END ") {
            if let Some((label, body)) = open.take()
                && let Ok(b) = base64::engine::general_purpose::STANDARD.decode(body)
            {
                out.push((label, b));
            }
        } else if let Some((_, body)) = &mut open {
            body.push_str(line);
        }
    }
    out
}

/// PEM 文件里的全部证书。
pub fn certificates(text: &str) -> Result<Vec<Cert>> {
    let list = pem(text)
        .iter()
        .filter(|(label, _)| label == "CERTIFICATE")
        .map(|(_, der)| Cert::parse(der))
        .collect::<Result<Vec<_>>>()?;
    if list.is_empty() {
        return Err(CertError::File("no certificate in the PEM file".into()));
    }
    Ok(list)
}

/// 客户端证书和私钥。
pub struct Identity {
    pub certs: Vec<Cert>,
    key: SigningKey,
}

impl Identity {
    /// 证书文件里第一张是客户端的签名证书；私钥可以加密。
    pub fn new(cert_pem: &str, key_pem: &str, password: &str) -> Result<Self> {
        let certs = certificates(cert_pem)?;
        let secret = private_key(key_pem, password)?;
        if certs[0].public_key()? != secret.public_key() {
            return Err(CertError::Mismatch);
        }
        let key = SigningKey::new(DIST_ID, &secret).map_err(|e| CertError::Key(e.to_string()))?;
        Ok(Identity { certs, key })
    }

    /// DER 格式的签名。
    pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>> {
        let sig: Signature = self
            .key
            .try_sign(data)
            .map_err(|e| CertError::Key(e.to_string()))?;
        sig.to_der()
            .to_der()
            .map_err(|e| CertError::Key(e.to_string()))
    }
}

fn private_key(text: &str, password: &str) -> Result<SecretKey> {
    let bad = |e: &dyn std::fmt::Display| CertError::Key(e.to_string());
    for (label, der) in pem(text) {
        return match label.as_str() {
            "PRIVATE KEY" => SecretKey::from_pkcs8_der(&der).map_err(|e| bad(&e)),
            "EC PRIVATE KEY" => SecretKey::from_sec1_der(&der).map_err(|e| bad(&e)),
            "ENCRYPTED PRIVATE KEY" => {
                let plain = decrypt_key(&der, password)?;
                SecretKey::from_pkcs8_der(&plain).map_err(|_| CertError::Password)
            }
            _ => continue,
        };
    }
    Err(CertError::Key("no private key in the PEM file".into()))
}

/// 解密 PKCS#8 私钥：PBES2，GmSSL 用 SM3 和 SM4，OpenSSL 默认用 SHA-256 和 AES。
fn decrypt_key(der: &[u8], password: &str) -> Result<Vec<u8>> {
    let invalid = || CertError::Key("invalid encrypted private key".into());
    let seq = |d| elements(d).ok_or_else(invalid);
    let oid = |x: Option<&(u8, &[u8])>| match x {
        Some((6, b)) => ObjectIdentifier::from_bytes(b)
            .map(|o| o.to_string())
            .map_err(|_| invalid()),
        _ => Err(invalid()),
    };
    let unsupported = |o: &str| CertError::Key(format!("unsupported algorithm {o}"));
    let (_, body, _) = element(der).ok_or_else(invalid)?;
    let top = seq(body)?;
    let [(_, algo), (4, data)] = top[..] else {
        return Err(invalid());
    };
    let algo = seq(algo)?;
    let scheme = oid(algo.first())?;
    if scheme != "1.2.840.113549.1.5.13" {
        return Err(unsupported(&scheme));
    }
    let params = seq(algo.get(1).ok_or_else(invalid)?.1)?;
    let [(_, kdf), (_, enc)] = params[..] else {
        return Err(invalid());
    };
    let (kdf, enc) = (seq(kdf)?, seq(enc)?);
    let name = oid(kdf.first())?;
    if name != "1.2.840.113549.1.5.12" {
        return Err(unsupported(&name));
    }
    let k = seq(kdf.get(1).ok_or_else(invalid)?.1)?;
    let [(4, salt), (2, rounds), more @ ..] = &k[..] else {
        return Err(invalid());
    };
    if rounds.len() > 4 {
        return Err(invalid());
    }
    let rounds = rounds.iter().fold(0u32, |a, &b| a << 8 | b as u32);
    if rounds == 0 || rounds > MAX_ITERATIONS {
        return Err(invalid());
    }
    let prf = match more.iter().find(|(tag, _)| *tag == 0x30) {
        Some((_, p)) => oid(seq(p)?.first())?,
        None => "1.2.840.113549.2.7".into(),
    };
    let cipher = oid(enc.first())?;
    let iv: [u8; 16] = enc
        .get(1)
        .and_then(|(_, iv)| (*iv).try_into().ok())
        .ok_or_else(invalid)?;
    let mut key = vec![
        0u8;
        match cipher.as_str() {
            "1.2.156.10197.1.104.2" | "2.16.840.1.101.3.4.1.2" => 16,
            "2.16.840.1.101.3.4.1.42" => 32,
            o => return Err(unsupported(o)),
        }
    ];
    let n = std::num::NonZeroU32::new(rounds).ok_or_else(invalid)?;
    let pass = password.as_bytes();
    match prf.as_str() {
        "1.2.156.10197.1.401.2" => pbkdf2_sm3(pass, salt, rounds, &mut key),
        "1.2.840.113549.2.9" => {
            pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, n, salt, pass, &mut key);
        }
        "1.2.840.113549.2.7" => {
            pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA1, n, salt, pass, &mut key);
        }
        o => return Err(unsupported(o)),
    }
    let plain = match cipher.as_str() {
        "1.2.156.10197.1.104.2" => cbc_open::<Sm4>(&key, iv, data),
        "2.16.840.1.101.3.4.1.2" => cbc_open::<Aes128>(&key, iv, data),
        _ => cbc_open::<Aes256>(&key, iv, data),
    };
    plain.ok_or(CertError::Password)
}

fn pbkdf2_sm3(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) {
    // 要算几万轮，密钥只处理一次。
    let keyed = mac(password);
    let sum = |parts: &[&[u8]]| -> [u8; 32] {
        let mut m = keyed.clone();
        parts.iter().for_each(|p| m.update(p));
        m.finalize().into_bytes().into()
    };
    for (i, chunk) in out.chunks_mut(32).enumerate() {
        let mut u = sum(&[salt, &(i as u32 + 1).to_be_bytes()]);
        let mut t = u;
        for _ in 1..rounds {
            u = sum(&[&u]);
            t.iter_mut().zip(u).for_each(|(a, b)| *a ^= b);
        }
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
}

fn cbc_open<C: KeyInit + BlockCipherDecrypt>(
    key: &[u8],
    iv: [u8; 16],
    data: &[u8],
) -> Option<Vec<u8>> {
    let c = C::new_from_slice(key).ok()?;
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let mut out = data.to_vec();
    let mut prev = &iv[..];
    for (b, sent) in out.chunks_mut(16).zip(data.chunks(16)) {
        c.decrypt_block((&mut *b).try_into().ok()?);
        b.iter_mut().zip(prev).for_each(|(a, k)| *a ^= k);
        prev = sent;
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || !out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const ROOT: &str = include_str!("../tests/gm/root.pem");
    pub const SERVER: &str = include_str!("../tests/gm/server.pem");
    pub const CLIENT: &str = include_str!("../tests/gm/client.pem");
    pub const CLIENT_KEY: &str = include_str!("../tests/gm/client-key.pem");

    /// 测试证书的有效期是 2026-12-28 到 2036-12-25。
    const NOW: Duration = Duration::from_secs(1_800_000_000);

    #[test]
    fn server_chain() {
        let (certs, roots) = (certificates(SERVER).unwrap(), certificates(ROOT).unwrap());
        let check = |certs: &[Cert], verify, host: &str, now| {
            check_server_at(certs, &roots, verify, host, now)
        };
        assert_eq!(check(&certs, Verify::Full, "localhost", NOW), Ok(()));
        assert_eq!(check(&certs, Verify::Full, "LOCALHOST", NOW), Ok(()));
        assert_eq!(
            check(&certs, Verify::Full, "db.example.com", NOW),
            Err(CertError::Host("db.example.com".into()))
        );
        assert_eq!(check(&certs, Verify::Ca, "db.example.com", NOW), Ok(()));
        for secs in [1_700_000_000, 2_200_000_000] {
            assert_eq!(
                check(&certs, Verify::Ca, "", Duration::from_secs(secs)),
                Err(CertError::Expired)
            );
        }
        assert_eq!(
            check_server_at(&certs, &[], Verify::Ca, "", NOW),
            Err(CertError::NoCa)
        );
        // 只有一张证书，或者两张的顺序反了。
        assert!(check(&certs[..1], Verify::Ca, "", NOW).is_err());
        let swapped = [certs[1].clone(), certs[0].clone()];
        assert!(check(&swapped, Verify::Ca, "", NOW).is_err());
        // 不是信任的 CA 签发的；客户端证书也不能当 CA。
        let other = certificates(CLIENT).unwrap();
        assert_eq!(
            check_server_at(&certs, &other, Verify::Ca, "", NOW),
            Err(CertError::Untrusted)
        );
        // 改动一个字节，签名就不对。
        let mut der = certs[0].der().to_vec();
        let at = der.windows(9).position(|w| w == b"localhost").unwrap();
        der[at] = b'L';
        let forged = [Cert::parse(&der).unwrap(), certs[1].clone()];
        assert_eq!(
            check(&forged, Verify::Ca, "", NOW),
            Err(CertError::Untrusted)
        );
        assert_eq!(check(&forged, Verify::None, "", NOW), Ok(()));
    }

    #[test]
    fn client_identity() {
        let id = Identity::new(CLIENT, CLIENT_KEY, "1234").unwrap();
        let sig = id.sign(b"hello").unwrap();
        assert!(id.certs[0].verify(b"hello", &sig));
        assert!(!id.certs[0].verify(b"hellp", &sig));
        assert!(!id.certs[0].verify(b"hello", &sig[1..]));
        let err = |cert, key, pw| Identity::new(cert, key, pw).err();
        assert_eq!(err(CLIENT, CLIENT_KEY, "x"), Some(CertError::Password));
        assert_eq!(err(CLIENT, CLIENT_KEY, ""), Some(CertError::Password));
        assert_eq!(err(ROOT, CLIENT_KEY, "1234"), Some(CertError::Mismatch));
        assert!(matches!(err(CLIENT, CLIENT, ""), Some(CertError::Key(_))));
        assert!(matches!(
            err(CLIENT_KEY, CLIENT_KEY, "1234"),
            Some(CertError::File(_))
        ));
    }

    #[test]
    fn host_names() {
        assert!(host_matches("db.example.com", "DB.example.com."));
        assert!(host_matches("*.example.com", "db.example.com"));
        assert!(!host_matches("*.example.com", "a.db.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(!host_matches("*.com", "example.com"));
    }

    #[test]
    fn damaged_der() {
        for b in [
            &[][..],
            &[0x30],
            &[0x30, 0x80],
            &[0x30, 0x85, 1, 1, 1, 1, 1],
            &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff],
            &[0x30, 5, 1],
        ] {
            assert!(element(b).is_none(), "{b:?}");
            assert!(Cert::parse(b).is_err());
            assert!(decrypt_key(b, "x").is_err());
        }
    }
}
