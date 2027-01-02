//! 工具窗口的 AES、RSA 加解密和签名验签。
//!
//! 浏览器的 WebCrypto 没有 ECB、192 位密钥和 RSA PKCS#1 v1.5 加密，所以放在后端计算。

use aes::cipher::array::ArraySize;
use aes::cipher::consts::{U12, U16};
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, BlockSizeUser, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{AesGcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::sha2::{Digest, Sha256, Sha384, Sha512};
use rsa::traits::PublicKeyParts;
use rsa::{Oaep, PrivateKey, Pss, PublicKey};
use serde::{Deserialize, Serialize};
use sha1::Sha1;

use crate::core::redis::{from_hex, to_hex};
use crate::i18n::Msg;

const BLOCK: usize = 16;

/// 二进制内容在界面上的写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    Text,
    Hex,
    Base64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AesMode {
    Cbc,
    Ecb,
    Ctr,
    Gcm,
}

/// 只用于 CBC 和 ECB。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AesPadding {
    Pkcs7,
    /// 补 0 到整块，正好是整块时不补；解密时去掉末尾全部的 0。
    Zero,
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AesReq {
    pub decrypt: bool,
    pub mode: AesMode,
    pub padding: AesPadding,
    pub key: String,
    pub key_encoding: Encoding,
    /// ECB 不使用。
    pub iv: String,
    pub iv_encoding: Encoding,
    /// GCM 的附加数据，按 UTF-8 文本处理。
    pub aad: String,
    pub input: String,
    pub plain_encoding: Encoding,
    pub cipher_encoding: Encoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RsaOp {
    Encrypt,
    Decrypt,
    Sign,
    Verify,
}

/// 加密用 OAEP 或 PKCS#1 v1.5，签名用 PSS 或 PKCS#1 v1.5。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RsaPadding {
    Oaep,
    Pss,
    Pkcs1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RsaReq {
    pub op: RsaOp,
    /// PEM，或去掉首尾两行的 Base64。
    pub key: String,
    pub padding: RsaPadding,
    pub hash: Hash,
    /// 只用于 OAEP。
    pub mgf_hash: Hash,
    pub input: String,
    /// 只用于验签。
    pub signature: String,
    pub plain_encoding: Encoding,
    /// 密文和签名的写法。
    pub cipher_encoding: Encoding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RsaResult {
    pub output: String,
    /// 验签的结果，其他操作为空。
    pub valid: Option<bool>,
}

// ---------- 编码 ----------

fn key_name() -> Msg {
    msg!("err.crypto.field.key", "密钥")
}

fn iv_name() -> Msg {
    msg!("err.crypto.field.iv", "IV")
}

fn input_name() -> Msg {
    msg!("err.crypto.field.input", "输入内容")
}

fn signature_name() -> Msg {
    msg!("err.crypto.field.signature", "签名")
}

/// 接受 URL 安全字符、换行和省略的填充。
fn from_base64(s: &str) -> Option<Vec<u8>> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .collect();
    STANDARD_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

/// field 是出错时显示的名称。
fn read(s: &str, encoding: Encoding, field: fn() -> Msg) -> Result<Vec<u8>, Msg> {
    match encoding {
        Encoding::Text => Ok(s.as_bytes().to_vec()),
        Encoding::Hex => {
            let s: String = s
                .replace("0x", "")
                .replace("\\x", "")
                .chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, ':' | ',' | '-'))
                .collect();
            from_hex(&s).ok_or_else(|| {
                msg!(
                    "err.crypto.notHex",
                    "{field}不是有效的十六进制",
                    field = field()
                )
            })
        }
        Encoding::Base64 => from_base64(s).ok_or_else(|| {
            msg!(
                "err.crypto.notBase64",
                "{field}不是有效的 Base64",
                field = field()
            )
        }),
    }
}

fn write(data: Vec<u8>, encoding: Encoding) -> Result<String, Msg> {
    match encoding {
        Encoding::Text => String::from_utf8(data).map_err(|_| {
            msg!(
                "err.crypto.notText",
                "结果不是 UTF-8 文本：密钥或参数可能不对；原文是二进制时，把明文格式改为 Hex 或 Base64"
            )
        }),
        Encoding::Hex => Ok(to_hex(&data)),
        Encoding::Base64 => Ok(STANDARD.encode(data)),
    }
}

// ---------- AES ----------

pub fn aes(req: &AesReq) -> Result<String, Msg> {
    let key = read(&req.key, req.key_encoding, key_name)?;
    match key.len() {
        16 => aes_with::<Aes128>(req, &key),
        24 => aes_with::<Aes192>(req, &key),
        32 => aes_with::<Aes256>(req, &key),
        len => Err(msg!(
            "err.crypto.keyLength",
            "密钥要 16、24 或 32 字节，现在是 {len} 字节",
            len
        )),
    }
}

fn aes_with<C>(req: &AesReq, key: &[u8]) -> Result<String, Msg>
where
    C: BlockCipherEncrypt + BlockCipherDecrypt + BlockSizeUser<BlockSize = U16> + KeyInit,
{
    let cipher = C::new_from_slice(key).expect("长度已经检查过");
    let iv = match req.mode {
        AesMode::Ecb => Vec::new(),
        _ => read(&req.iv, req.iv_encoding, iv_name)?,
    };
    let (from, to) = if req.decrypt {
        (req.cipher_encoding, req.plain_encoding)
    } else {
        (req.plain_encoding, req.cipher_encoding)
    };
    let data = read(&req.input, from, input_name)?;
    let out = match req.mode {
        AesMode::Ecb => blocks(&cipher, None, req.decrypt, req.padding, data)?,
        AesMode::Cbc => blocks(
            &cipher,
            Some(block_iv(&iv)?),
            req.decrypt,
            req.padding,
            data,
        )?,
        AesMode::Ctr => ctr(&cipher, block_iv(&iv)?, data),
        AesMode::Gcm => match iv.len() {
            12 => gcm::<C, U12>(cipher, &iv, req, &data)?,
            16 => gcm::<C, U16>(cipher, &iv, req, &data)?,
            len => {
                return Err(msg!(
                    "err.crypto.gcmIvLength",
                    "GCM 的 IV 要 12 或 16 字节，现在是 {len} 字节",
                    len
                ));
            }
        },
    };
    write(out, to)
}

fn block_iv(iv: &[u8]) -> Result<[u8; BLOCK], Msg> {
    iv.try_into().map_err(|_| {
        msg!(
            "err.crypto.ivLength",
            "IV 要 16 字节，现在是 {len} 字节",
            len = iv.len()
        )
    })
}

fn xor(a: &mut [u8], b: &[u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

/// ECB（没有 iv）和 CBC。
fn blocks<C>(
    cipher: &C,
    iv: Option<[u8; BLOCK]>,
    decrypt: bool,
    padding: AesPadding,
    mut data: Vec<u8>,
) -> Result<Vec<u8>, Msg>
where
    C: BlockCipherEncrypt + BlockCipherDecrypt + BlockSizeUser<BlockSize = U16>,
{
    if decrypt {
        if !data.len().is_multiple_of(BLOCK) {
            return Err(msg!(
                "err.crypto.cipherLength",
                "密文长度要是 16 字节的倍数，现在是 {len} 字节",
                len = data.len()
            ));
        }
    } else {
        pad(&mut data, padding)?;
    }
    let mut prev = iv;
    for chunk in data.chunks_mut(BLOCK) {
        let mut b = Array::<u8, U16>::default();
        b.copy_from_slice(chunk);
        if decrypt {
            cipher.decrypt_block(&mut b);
            if let Some(p) = &mut prev {
                xor(&mut b, p);
                p.copy_from_slice(chunk);
            }
        } else {
            if let Some(p) = &prev {
                xor(&mut b, p);
            }
            cipher.encrypt_block(&mut b);
            if let Some(p) = &mut prev {
                p.copy_from_slice(&b);
            }
        }
        chunk.copy_from_slice(&b);
    }
    if decrypt {
        unpad(&mut data, padding)?;
    }
    Ok(data)
}

fn pad(data: &mut Vec<u8>, padding: AesPadding) -> Result<(), Msg> {
    let rest = data.len() % BLOCK;
    match padding {
        AesPadding::Pkcs7 => {
            let n = BLOCK - rest;
            data.resize(data.len() + n, n as u8);
        }
        AesPadding::Zero => data.resize(data.len().next_multiple_of(BLOCK), 0),
        AesPadding::None if rest != 0 => {
            return Err(msg!(
                "err.crypto.plainLength",
                "不填充时内容长度要是 16 字节的倍数，现在是 {len} 字节",
                len = data.len()
            ));
        }
        AesPadding::None => {}
    }
    Ok(())
}

fn unpad(data: &mut Vec<u8>, padding: AesPadding) -> Result<(), Msg> {
    let keep = match padding {
        AesPadding::None => data.len(),
        AesPadding::Zero => data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1),
        AesPadding::Pkcs7 => data
            .last()
            .map(|&n| n as usize)
            .filter(|&n| (1..=BLOCK).contains(&n) && n <= data.len())
            .map(|n| data.len() - n)
            .filter(|&keep| {
                data[keep..]
                    .iter()
                    .all(|&b| b as usize == data.len() - keep)
            })
            .ok_or_else(|| {
                msg!(
                    "err.crypto.badPadding",
                    "解密失败：填充不正确，请检查密钥、IV、模式和填充方式"
                )
            })?,
    };
    data.truncate(keep);
    Ok(())
}

/// 整个 16 字节的 IV 作为大端计数器，加密和解密相同。
fn ctr<C>(cipher: &C, iv: [u8; BLOCK], mut data: Vec<u8>) -> Vec<u8>
where
    C: BlockCipherEncrypt + BlockSizeUser<BlockSize = U16>,
{
    let mut counter = u128::from_be_bytes(iv);
    for chunk in data.chunks_mut(BLOCK) {
        let mut b = Array::<u8, U16>::default();
        b.copy_from_slice(&counter.to_be_bytes());
        cipher.encrypt_block(&mut b);
        xor(chunk, &b);
        counter = counter.wrapping_add(1);
    }
    data
}

/// 16 字节的认证标签接在密文末尾。
fn gcm<C, N>(cipher: C, iv: &[u8], req: &AesReq, data: &[u8]) -> Result<Vec<u8>, Msg>
where
    C: BlockCipherEncrypt + BlockSizeUser<BlockSize = U16>,
    N: ArraySize,
{
    let aead: AesGcm<C, N> = cipher.into();
    let mut nonce = Nonce::<N>::default();
    nonce.copy_from_slice(iv);
    let payload = Payload {
        msg: data,
        aad: req.aad.as_bytes(),
    };
    if req.decrypt {
        aead.decrypt(&nonce, payload).map_err(|_| {
            msg!(
                "err.crypto.gcmAuth",
                "解密失败：认证不通过，请检查密钥、IV、附加数据和密文（末尾要带 16 字节的认证标签）"
            )
        })
    } else {
        aead.encrypt(&nonce, payload)
            .map_err(|e| msg!("err.crypto.encryptFailed", "加密失败").with_cause(e))
    }
}

// ---------- RSA ----------

/// 按选择的哈希算法代入类型。
macro_rules! with_hash {
    ($hash:expr, $d:ident => $body:expr) => {
        match $hash {
            Hash::Sha1 => {
                type $d = Sha1;
                $body
            }
            Hash::Sha256 => {
                type $d = Sha256;
                $body
            }
            Hash::Sha384 => {
                type $d = Sha384;
                $body
            }
            Hash::Sha512 => {
                type $d = Sha512;
                $body
            }
        }
    };
}

pub fn rsa(req: &RsaReq) -> Result<RsaResult, Msg> {
    let output = |data, encoding| {
        Ok(RsaResult {
            output: write(data, encoding)?,
            valid: None,
        })
    };
    match req.op {
        RsaOp::Encrypt => {
            let key = public_key(&req.key)?;
            let data = read(&req.input, req.plain_encoding, input_name)?;
            output(rsa_encrypt(&key, req, &data)?, req.cipher_encoding)
        }
        RsaOp::Decrypt => {
            let key = private_key(&req.key)?;
            let data = read(&req.input, req.cipher_encoding, input_name)?;
            output(rsa_decrypt(&key, req, &data)?, req.plain_encoding)
        }
        RsaOp::Sign => {
            let key = private_key(&req.key)?;
            let data = read(&req.input, req.plain_encoding, input_name)?;
            let sig = with_hash!(req.hash, D => match req.padding {
                RsaPadding::Pss => key.pss_sign::<D>(&data),
                _ => key.pkcs1v15_sign::<D>(&data),
            })
            .map_err(|e| msg!("err.crypto.signFailed", "签名失败").with_cause(e))?;
            output(sig, req.cipher_encoding)
        }
        RsaOp::Verify => {
            let key = public_key(&req.key)?;
            let data = read(&req.input, req.plain_encoding, input_name)?;
            let sig = read(&req.signature, req.cipher_encoding, signature_name)?;
            let valid = with_hash!(req.hash, D => match req.padding {
                // 各语言默认的盐长度不一样，验签时从签名里识别。
                RsaPadding::Pss => key.verify(
                    Pss::<D> { blinded: true, digest: D::new(), salt_len: None },
                    &D::digest(&data),
                    &sig,
                ),
                _ => key.pkcs1v15_verify::<D>(&data, &sig),
            })
            .is_ok();
            Ok(RsaResult {
                output: String::new(),
                valid: Some(valid),
            })
        }
    }
}

fn rsa_encrypt(key: &PublicKey, req: &RsaReq, data: &[u8]) -> Result<Vec<u8>, Msg> {
    let overhead = match req.padding {
        RsaPadding::Oaep => 2 * with_hash!(req.hash, D => <D as Digest>::output_size()) + 2,
        _ => 11,
    };
    let max = key.size().saturating_sub(overhead);
    if data.len() > max {
        return Err(msg!(
            "err.crypto.rsaTooLong",
            "内容太长：这个密钥和填充方式最多加密 {max} 字节，现在是 {len} 字节",
            max,
            len = data.len()
        ));
    }
    let r = match req.padding {
        RsaPadding::Oaep => with_hash!(req.hash, D => with_hash!(req.mgf_hash, M => {
            let mut rng = russh::keys::key::safe_rng();
            key.encrypt(&mut rng, Oaep::<D, M>::new_with_mgf_hash(), data)
        })),
        _ => key.pkcs1v15_encrypt(data),
    };
    r.map_err(|e| msg!("err.crypto.encryptFailed", "加密失败").with_cause(e))
}

fn rsa_decrypt(key: &PrivateKey, req: &RsaReq, data: &[u8]) -> Result<Vec<u8>, Msg> {
    let size = key.size();
    if data.len() != size {
        return Err(msg!(
            "err.crypto.rsaCipherLength",
            "密文长度和私钥不符：要 {size} 字节，现在是 {len} 字节",
            size,
            len = data.len()
        ));
    }
    let r = match req.padding {
        RsaPadding::Oaep => with_hash!(req.hash, D => with_hash!(req.mgf_hash, M => {
            let mut rng = russh::keys::key::safe_rng();
            key.decrypt_blinded(&mut rng, Oaep::<D, M>::new_with_mgf_hash(), data)
        })),
        // 填充不对时不报错，返回一段无意义的内容（隐式拒绝），界面上有说明。
        _ => key.pkcs1v15_decrypt(data),
    };
    r.map_err(|_| {
        msg!(
            "err.crypto.rsaDecryptFailed",
            "解密失败，请检查私钥、填充方式、哈希算法和密文"
        )
    })
}

/// 取出 PEM 里的 DER；没有首尾两行时整段按 Base64 解码。不是密钥时返回 None。
fn key_der(text: &str) -> Result<Option<Vec<u8>>, Msg> {
    // 从 JSON、环境变量里复制的密钥，换行常常写成 \n。
    let text = text.replace("\\r", "").replace("\\n", "\n");
    let Some((_, rest)) = text.split_once("-----BEGIN ") else {
        return Ok(from_base64(&text));
    };
    let Some((label, rest)) = rest.split_once("-----") else {
        return Ok(None);
    };
    let body = rest.split("-----END").next().unwrap_or_default();
    if label.contains("ENCRYPTED") || body.contains("ENCRYPTED") {
        return Err(msg!(
            "err.crypto.keyEncrypted",
            "不支持带密码的私钥，请先去掉密码"
        ));
    }
    Ok(from_base64(body))
}

fn parse_private(der: &[u8]) -> Option<PrivateKey> {
    PrivateKey::from_pkcs8_der(der)
        .ok()
        .or_else(|| PrivateKey::from_pkcs1_der(der).ok())
}

fn private_key(text: &str) -> Result<PrivateKey, Msg> {
    key_der(text)?
        .and_then(|der| parse_private(&der))
        .ok_or_else(|| {
            msg!(
                "err.crypto.privateKeyInvalid",
                "不是有效的 RSA 私钥：支持 PKCS#8 和 PKCS#1 格式，1024 到 8192 位"
            )
        })
}

/// 填的是私钥时取出它的公钥。
fn public_key(text: &str) -> Result<PublicKey, Msg> {
    key_der(text)?
        .and_then(|der| {
            PublicKey::from_public_key_der(&der)
                .ok()
                .or_else(|| PublicKey::from_pkcs1_der(&der).ok())
                .or_else(|| parse_private(&der).map(|k| k.to_public_key()))
        })
        .ok_or_else(|| {
            msg!(
                "err.crypto.publicKeyInvalid",
                "不是有效的 RSA 公钥：支持 X.509（SPKI）和 PKCS#1 格式，1024 到 8192 位"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey};
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};

    fn aes_req(mode: AesMode, key: &str, iv: &str, input: &str) -> AesReq {
        AesReq {
            decrypt: false,
            mode,
            padding: AesPadding::None,
            key: key.into(),
            key_encoding: Encoding::Hex,
            iv: iv.into(),
            iv_encoding: Encoding::Hex,
            aad: String::new(),
            input: input.into(),
            plain_encoding: Encoding::Hex,
            cipher_encoding: Encoding::Hex,
        }
    }

    /// 加密得到 expected，再解密还原。
    fn check(req: AesReq, expected: &str) {
        assert_eq!(aes(&req).unwrap(), expected);
        let back = AesReq {
            decrypt: true,
            input: expected.into(),
            ..req.clone()
        };
        assert_eq!(aes(&back).unwrap(), req.input);
    }

    /// FIPS 197 附录 C。
    #[test]
    fn aes_ecb_vectors() {
        let plain = "00112233445566778899aabbccddeeff";
        let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        for (len, expected) in [
            (32, "69c4e0d86a7b0430d8cdb78070b4c55a"),
            (48, "dda97ca4864cdfe06eaf70a0ec0d7191"),
            (64, "8ea2b7ca516745bfeafc49904b496089"),
        ] {
            check(aes_req(AesMode::Ecb, &key[..len], "", plain), expected);
        }
    }

    /// NIST SP 800-38A。
    #[test]
    fn aes_cbc_ctr_vectors() {
        let key = "2b7e151628aed2a6abf7158809cf4f3c";
        let plain = "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51";
        check(
            aes_req(AesMode::Cbc, key, "000102030405060708090a0b0c0d0e0f", plain),
            "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2",
        );
        check(
            aes_req(AesMode::Ctr, key, "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff", plain),
            "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff",
        );
    }

    #[test]
    fn aes_gcm() {
        let zero = "00000000000000000000000000000000";
        let req = aes_req(AesMode::Gcm, zero, &zero[..24], zero);
        check(
            req.clone(),
            "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
        );
        // 附加数据不一致时不能解开。
        let with_aad = AesReq {
            aad: "order".into(),
            ..req.clone()
        };
        let sealed = aes(&with_aad).unwrap();
        let open = |aad: &str| {
            aes(&AesReq {
                decrypt: true,
                aad: aad.into(),
                input: sealed.clone(),
                ..req.clone()
            })
        };
        assert_eq!(open("order").unwrap(), zero);
        assert_eq!(open("other").unwrap_err().i18n, "err.crypto.gcmAuth");
        let long_iv = aes_req(AesMode::Gcm, zero, zero, zero);
        assert_eq!(aes(&long_iv).unwrap().len(), 64);
        assert_eq!(
            aes(&aes_req(AesMode::Gcm, zero, "00", zero))
                .unwrap_err()
                .i18n,
            "err.crypto.gcmIvLength"
        );
    }

    #[test]
    fn aes_padding() {
        for padding in [AesPadding::Pkcs7, AesPadding::Zero] {
            for text in ["你好", "0123456789abcdef", "0123456789abcdefg"] {
                let req = AesReq {
                    padding,
                    key: "0123456789abcdef".into(),
                    key_encoding: Encoding::Text,
                    iv: "fedcba9876543210".into(),
                    iv_encoding: Encoding::Text,
                    plain_encoding: Encoding::Text,
                    cipher_encoding: Encoding::Base64,
                    ..aes_req(AesMode::Cbc, "", "", text)
                };
                let sealed = aes(&req).unwrap();
                let back = AesReq {
                    decrypt: true,
                    input: sealed.clone(),
                    ..req.clone()
                };
                assert_eq!(aes(&back).unwrap(), text);
                let size = from_base64(&sealed).unwrap().len();
                let full = text.len().is_multiple_of(BLOCK) && padding == AesPadding::Pkcs7;
                assert_eq!(
                    size,
                    text.len().next_multiple_of(BLOCK) + if full { BLOCK } else { 0 }
                );
            }
        }
        let mut bad = vec![0u8; 16];
        for last in [0u8, 2, 17] {
            bad[15] = last;
            assert!(unpad(&mut bad.clone(), AesPadding::Pkcs7).is_err());
        }
        assert!(unpad(&mut Vec::new(), AesPadding::Pkcs7).is_err());
    }

    #[test]
    fn aes_errors() {
        let key = "2b7e151628aed2a6abf7158809cf4f3c";
        let code = |r: AesReq| aes(&r).unwrap_err().i18n;
        assert_eq!(
            code(aes_req(AesMode::Ecb, "0011", "", "00")),
            "err.crypto.keyLength"
        );
        assert_eq!(
            code(aes_req(AesMode::Ecb, "xyz", "", "00")),
            "err.crypto.notHex"
        );
        assert_eq!(
            code(aes_req(AesMode::Cbc, key, "00", "00")),
            "err.crypto.ivLength"
        );
        assert_eq!(
            code(aes_req(AesMode::Ecb, key, "", "00")),
            "err.crypto.plainLength"
        );
        assert_eq!(
            code(AesReq {
                decrypt: true,
                ..aes_req(AesMode::Ecb, key, "", "00")
            }),
            "err.crypto.cipherLength"
        );
    }

    fn rsa_req(op: RsaOp, key: &str, padding: RsaPadding, input: &str) -> RsaReq {
        RsaReq {
            op,
            key: key.into(),
            padding,
            hash: Hash::Sha256,
            mgf_hash: Hash::Sha256,
            input: input.into(),
            signature: String::new(),
            plain_encoding: Encoding::Text,
            cipher_encoding: Encoding::Base64,
        }
    }

    fn test_key() -> PrivateKey {
        PrivateKey::new(&mut russh::keys::key::safe_rng(), 1024).unwrap()
    }

    #[test]
    fn rsa_round_trip() {
        let key = test_key();
        let private = key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        let public = key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();

        for (padding, hash, mgf_hash) in [
            (RsaPadding::Pkcs1, Hash::Sha256, Hash::Sha256),
            (RsaPadding::Oaep, Hash::Sha256, Hash::Sha256),
            (RsaPadding::Oaep, Hash::Sha256, Hash::Sha1),
            (RsaPadding::Oaep, Hash::Sha1, Hash::Sha1),
        ] {
            let sealed = rsa(&RsaReq {
                hash,
                mgf_hash,
                ..rsa_req(RsaOp::Encrypt, &public, padding, "你好")
            })
            .unwrap()
            .output;
            let open = RsaReq {
                hash,
                mgf_hash,
                ..rsa_req(RsaOp::Decrypt, &private, padding, &sealed)
            };
            assert_eq!(rsa(&open).unwrap().output, "你好");
        }

        for padding in [RsaPadding::Pkcs1, RsaPadding::Pss] {
            for hash in [Hash::Sha1, Hash::Sha256, Hash::Sha384] {
                let sig = rsa(&RsaReq {
                    hash,
                    ..rsa_req(RsaOp::Sign, &private, padding, "你好")
                })
                .unwrap()
                .output;
                let verify = |text: &str, hash| {
                    rsa(&RsaReq {
                        hash,
                        signature: sig.clone(),
                        ..rsa_req(RsaOp::Verify, &public, padding, text)
                    })
                    .unwrap()
                    .valid
                };
                assert_eq!(verify("你好", hash), Some(true));
                assert_eq!(verify("你好!", hash), Some(false));
                assert_eq!(verify("你好", Hash::Sha512), Some(false));
            }
        }
    }

    /// 其他语言可能用不同的盐长度。
    #[test]
    fn rsa_pss_salt_length() {
        let key = test_key();
        let public = key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        for salt in [0, 20, 32] {
            let sig = key
                .sign_with_rng(
                    &mut russh::keys::key::safe_rng(),
                    Pss::<Sha256>::new_with_salt(salt),
                    &Sha256::digest(b"abc"),
                )
                .unwrap();
            let r = rsa(&RsaReq {
                signature: STANDARD.encode(sig),
                ..rsa_req(RsaOp::Verify, &public, RsaPadding::Pss, "abc")
            });
            assert_eq!(r.unwrap().valid, Some(true), "盐长度 {salt}");
        }
    }

    #[test]
    fn rsa_key_formats() {
        let key = test_key();
        let public = key.to_public_key();
        let pkcs8 = key.to_pkcs8_pem(LineEnding::CRLF).unwrap().to_string();
        let bare = STANDARD.encode(key.to_pkcs8_der().unwrap().as_bytes());
        for text in [
            pkcs8.clone(),
            pkcs8.replace("\r\n", "\\n"),
            key.to_pkcs1_pem(LineEnding::LF).unwrap().to_string(),
            bare,
        ] {
            assert_eq!(private_key(&text).unwrap(), key);
            assert_eq!(public_key(&text).unwrap(), public, "从私钥取出公钥");
        }
        for text in [
            public.to_public_key_pem(LineEnding::LF).unwrap(),
            public.to_pkcs1_pem(LineEnding::LF).unwrap(),
            STANDARD.encode(public.to_public_key_der().unwrap().as_bytes()),
        ] {
            assert_eq!(public_key(&text).unwrap(), public);
            assert_eq!(
                private_key(&text).unwrap_err().i18n,
                "err.crypto.privateKeyInvalid"
            );
        }
        assert_eq!(
            public_key("not a key").unwrap_err().i18n,
            "err.crypto.publicKeyInvalid"
        );
        let locked =
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----";
        assert_eq!(
            private_key(locked).unwrap_err().i18n,
            "err.crypto.keyEncrypted"
        );
    }

    #[test]
    fn rsa_length_limits() {
        let key = test_key();
        let private = key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        // 1024 位：PKCS#1 v1.5 最多 117 字节，OAEP SHA-256 最多 62 字节。
        for (padding, max) in [(RsaPadding::Pkcs1, 117), (RsaPadding::Oaep, 62)] {
            let run = |len: usize| {
                rsa(&rsa_req(
                    RsaOp::Encrypt,
                    &private,
                    padding,
                    &"a".repeat(len),
                ))
            };
            assert!(run(max).is_ok());
            assert_eq!(run(max + 1).unwrap_err().i18n, "err.crypto.rsaTooLong");
        }
        assert_eq!(
            rsa(&rsa_req(RsaOp::Decrypt, &private, RsaPadding::Oaep, "AAAA"))
                .unwrap_err()
                .i18n,
            "err.crypto.rsaCipherLength"
        );
    }
}
