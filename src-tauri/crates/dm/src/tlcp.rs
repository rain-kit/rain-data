//! 国密 SSL（TLCP，GB/T 38636）的客户端，只有服务器支持的 ECC_SM4_CBC_SM3 这一个套件。
//!
//! 和 TLS 1.2 接近：双证书，签名证书证明身份，加密证书用来加密预主密钥；摘要都是 SM3。
//! 不支持会话恢复和重新协商。

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use ring::rand::{SecureRandom, SystemRandom};
use sm2::elliptic_curve::rand_core::{TryCryptoRng, TryRng};
use sm2::pke::EncryptingKey;
use sm3::{Digest, Sm3};
use sm4::Sm4;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::error::{Error, Result, invalid};
use crate::gmcert::{Cert, CertError, Identity, Verify, certificates, check_server};

const VERSION: [u8; 2] = [1, 1];
const ECC_SM4_CBC_SM3: [u8; 2] = [0xe0, 0x13];
/// 实际使用的加密套件，显示在连接信息里。
pub const SUITE: &str = "ECC_SM4_CBC_SM3";

const CHANGE_CIPHER_SPEC: u8 = 20;
const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const DATA: u8 = 23;

const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const CERTIFICATE: u8 = 11;
const SERVER_KEY_EXCHANGE: u8 = 12;
const CERTIFICATE_REQUEST: u8 = 13;
const SERVER_HELLO_DONE: u8 = 14;
const CERTIFICATE_VERIFY: u8 = 15;
const CLIENT_KEY_EXCHANGE: u8 = 16;
const FINISHED: u8 = 20;

/// 一条记录的明文最多多长，密文还可以再长 2048。
const MAX_PLAIN: usize = 1 << 14;
const MAX_RECORD: usize = MAX_PLAIN + 2048;
/// 发送时一条记录放多少。服务器用的 GmSSL 3.1 解密时把摘要和填充（最多 48 字节）也写进
/// 16384 字节的缓冲区，记录放满会越界，接着的记录就校验失败，连接被断开。
const MAX_SEND: usize = MAX_PLAIN - 1024;
/// 一条握手消息最多多长，证书链也够用。
const MAX_HANDSHAKE: usize = 1 << 17;

/// 国密 SSL 的设置，内容都是 PEM 文件的文本。服务器用国密 SSL 时才解析。
#[derive(Clone)]
pub struct GmOptions {
    pub host: String,
    pub verify: Verify,
    pub ca: Option<String>,
    /// 客户端证书、私钥和私钥的密码。
    pub client: Option<(String, String, String)>,
}

struct Random;

impl TryRng for Random {
    type Error = io::Error;

    fn try_next_u32(&mut self) -> io::Result<u32> {
        let mut b = [0; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_ne_bytes(b))
    }

    fn try_next_u64(&mut self) -> io::Result<u64> {
        let mut b = [0; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_ne_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> io::Result<()> {
        SystemRandom::new()
            .fill(dst)
            .map_err(|_| io::Error::other("no random source"))
    }
}

impl TryCryptoRng for Random {}

pub(crate) fn mac(key: &[u8]) -> Hmac<Sm3> {
    <Hmac<Sm3> as hmac::KeyInit>::new_from_slice(key).expect("any key length")
}

fn hmac_sm3(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = mac(key);
    parts.iter().for_each(|p| m.update(p));
    m.finalize().into_bytes().into()
}

/// TLS 1.2 的 PRF，摘要是 SM3。
fn prf(secret: &[u8], label: &str, seed: &[&[u8]], out: &mut [u8]) {
    let seed = [&[label.as_bytes()], seed].concat().concat();
    let mut a = hmac_sm3(secret, &[&seed]);
    for chunk in out.chunks_mut(32) {
        chunk.copy_from_slice(&hmac_sm3(secret, &[&a, &seed])[..chunk.len()]);
        a = hmac_sm3(secret, &[&a]);
    }
}

/// 一个方向的加密状态。
struct Half {
    cipher: Sm4,
    mac: Hmac<Sm3>,
    seq: u64,
}

impl Half {
    fn new(mac_key: &[u8], key: &[u8]) -> Self {
        Half {
            cipher: Sm4::new_from_slice(key).expect("16 bytes"),
            mac: mac(mac_key),
            seq: 0,
        }
    }

    fn mac(&mut self, kind: u8, data: &[u8]) -> Hmac<Sm3> {
        let mut m = self.mac.clone();
        m.update(&self.seq.to_be_bytes());
        m.update(&[kind, VERSION[0], VERSION[1]]);
        m.update(&(data.len() as u16).to_be_bytes());
        m.update(data);
        self.seq += 1;
        m
    }

    /// 加密成一条完整的记录。
    fn seal(&mut self, kind: u8, data: &[u8]) -> Result<Vec<u8>> {
        let mut iv = [0u8; 16];
        Random.try_fill_bytes(&mut iv)?;
        let tag = self.mac(kind, data).finalize().into_bytes();
        let mut body = Vec::with_capacity(5 + 16 + data.len() + 48);
        body.extend_from_slice(&[kind, VERSION[0], VERSION[1], 0, 0]);
        body.extend_from_slice(&iv);
        body.extend_from_slice(data);
        body.extend_from_slice(&tag);
        let pad = 16 - (data.len() + 32) % 16;
        body.resize(body.len() + pad, pad as u8 - 1);
        let mut prev = iv;
        for b in body[21..].chunks_mut(16) {
            b.iter_mut().zip(prev).for_each(|(a, k)| *a ^= k);
            self.cipher
                .encrypt_block((&mut *b).try_into().expect("one block"));
            prev.copy_from_slice(b);
        }
        let len = (body.len() - 5) as u16;
        body[3..5].copy_from_slice(&len.to_be_bytes());
        Ok(body)
    }

    /// 解密记录的内容，填充和摘要不对时报同样的错误。
    fn open(&mut self, kind: u8, data: &[u8]) -> Result<Vec<u8>> {
        let bad = || invalid("encrypted record is damaged");
        if data.len() < 16 + 48 || !data.len().is_multiple_of(16) {
            return Err(bad());
        }
        let mut out = data[16..].to_vec();
        for (b, sent) in out.chunks_mut(16).zip(data.chunks(16)) {
            self.cipher
                .decrypt_block((&mut *b).try_into().expect("one block"));
            b.iter_mut().zip(sent).for_each(|(a, k)| *a ^= k);
        }
        let pad = out[out.len() - 1] as usize + 1;
        let good = pad + 32 <= out.len()
            && out[out.len() - pad..]
                .iter()
                .fold(0, |a, &b| a | (b as usize + 1) ^ pad)
                == 0;
        // 填充不对时也算一遍摘要，不从时间上露出是哪里不对。
        let end = out.len() - 32 - if good { pad } else { 1 };
        let ok = self
            .mac(kind, &out[..end])
            .verify_slice(&out[end..end + 32])
            .is_ok();
        if !good || !ok || end > MAX_PLAIN {
            return Err(bad());
        }
        out.truncate(end);
        Ok(out)
    }
}

/// 按长度前缀读取的数据。
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| invalid("handshake message is too short"))?;
        self.0 = b;
        Ok(a)
    }

    /// 前面 n 个字节是长度。
    fn vec(&mut self, n: usize) -> Result<&'a [u8]> {
        let len = self.take(n)?.iter().fold(0, |a, &b| a << 8 | b as usize);
        self.take(len)
    }
}

/// 握手阶段的收发。
struct Handshake<S> {
    io: S,
    /// 全部握手消息的摘要。
    hash: Sm3,
    /// 收到、还没有处理的握手数据。
    buf: Vec<u8>,
    read: Option<Half>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Handshake<S> {
    async fn record(&mut self) -> Result<(u8, Vec<u8>)> {
        let mut head = [0u8; 5];
        self.io.read_exact(&mut head).await?;
        let len = u16::from_be_bytes([head[3], head[4]]) as usize;
        if head[1..3] != VERSION || len > MAX_RECORD {
            return Err(invalid("not a TLCP record"));
        }
        let mut body = vec![0; len];
        self.io.read_exact(&mut body).await?;
        if let Some(r) = &mut self.read {
            body = r.open(head[0], &body)?;
        }
        if head[0] == ALERT {
            return Err(alert(&body));
        }
        Ok((head[0], body))
    }

    /// 下一条握手消息的类型和内容，不计入摘要的由调用方处理。
    async fn message(&mut self) -> Result<(u8, Vec<u8>)> {
        loop {
            if let [_, a, b, c, ..] = self.buf[..] {
                let len = 4 + u32::from_be_bytes([0, a, b, c]) as usize;
                if len > MAX_HANDSHAKE {
                    return Err(invalid("handshake message is too long"));
                }
                if self.buf.len() >= len {
                    let rest = self.buf.split_off(len);
                    let msg = std::mem::replace(&mut self.buf, rest);
                    return Ok((msg[0], msg));
                }
            }
            match self.record().await? {
                (HANDSHAKE, b) if !b.is_empty() => self.buf.extend_from_slice(&b),
                _ => return Err(invalid("unexpected record in the handshake")),
            }
        }
    }

    /// 类型必须是 kind。返回不含消息头的内容。
    async fn expect(&mut self, kind: u8) -> Result<Vec<u8>> {
        let (got, msg) = self.message().await?;
        if got != kind {
            return Err(invalid(format!("unexpected handshake message {got}")));
        }
        self.hash.update(&msg);
        Ok(msg[4..].to_vec())
    }

    fn encode(&mut self, kind: u8, body: &[u8]) -> Vec<u8> {
        let mut msg = vec![kind];
        msg.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        msg.extend_from_slice(body);
        self.hash.update(&msg);
        msg
    }

    /// 服务器要求一条记录只放一条消息。
    async fn send(&mut self, kind: u8, body: &[u8]) -> Result<()> {
        let msg = self.encode(kind, body);
        for part in msg.chunks(MAX_PLAIN) {
            self.io.write_all(&plain_record(HANDSHAKE, part)).await?;
        }
        Ok(())
    }

    fn digest(&self) -> [u8; 32] {
        self.hash.clone().finalize().into()
    }
}

fn plain_record(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![kind, VERSION[0], VERSION[1]];
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// 长度占 n 个字节，后面是内容。
fn prefixed(n: usize, data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes()[4 - n..].to_vec();
    out.extend_from_slice(data);
    out
}

fn alert(body: &[u8]) -> Error {
    let name = match body.get(1) {
        Some(0) => "close notify",
        Some(10) => "unexpected message",
        Some(20) => "bad record MAC",
        Some(40) => "handshake failure",
        Some(42) => "bad certificate",
        Some(43) => "unsupported certificate",
        Some(44) => "certificate revoked",
        Some(45) => "certificate expired",
        Some(46) => "certificate unknown",
        Some(47) => "illegal parameter",
        Some(48) => "unknown CA",
        Some(49) => "access denied",
        Some(51) => "decrypt error",
        Some(70) => "protocol version",
        Some(80) => "internal error",
        Some(n) => return Error::Alert(format!("alert {n}")),
        None => "empty alert",
    };
    Error::Alert(name.into())
}

/// 建立加密连接。
pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
    io: S,
    opts: &GmOptions,
) -> Result<TlcpStream<S>> {
    let roots = match &opts.ca {
        Some(text) => certificates(text)?,
        None => Vec::new(),
    };
    let client = opts
        .client
        .as_ref()
        .map(|(cert, key, pw)| Identity::new(cert, key, pw))
        .transpose()?;
    let mut h = Handshake {
        io,
        hash: Sm3::new(),
        buf: Vec::new(),
        read: None,
    };

    let mut client_random = [0u8; 32];
    Random.try_fill_bytes(&mut client_random)?;
    let mut hello = VERSION.to_vec();
    hello.extend_from_slice(&client_random);
    hello.push(0);
    hello.extend(prefixed(2, &ECC_SM4_CBC_SM3));
    hello.extend_from_slice(&[1, 0]);
    h.send(CLIENT_HELLO, &hello).await?;
    h.io.flush().await?;

    let m = h.expect(SERVER_HELLO).await?;
    let mut r = Reader(&m);
    let version = r.take(2)?;
    let server_random = r.take(32)?.to_vec();
    r.vec(1)?;
    let suite = r.take(2)?;
    if version != VERSION || suite != ECC_SM4_CBC_SM3 || r.take(1)? != [0] {
        return Err(invalid("the server chose an unsupported cipher suite"));
    }

    let m = h.expect(CERTIFICATE).await?;
    let mut list = Reader(Reader(&m).vec(3)?);
    let mut certs = Vec::new();
    while !list.0.is_empty() {
        certs.push(Cert::parse(list.vec(3)?)?);
    }
    let [sign, enc, ..] = &certs[..] else {
        return Err(invalid("the server did not send two certificates"));
    };
    check_server(&certs, &roots, opts.verify, &opts.host)?;

    // 签名证明服务器有签名证书的私钥，也确认加密证书没有被换掉。
    let m = h.expect(SERVER_KEY_EXCHANGE).await?;
    let sig = Reader(&m).vec(2)?;
    let signed = [&client_random[..], &server_random, &prefixed(3, enc.der())].concat();
    if !sign.verify(&signed, sig) {
        return Err(CertError::Untrusted.into());
    }

    let (mut kind, mut msg) = h.message().await?;
    let mut asked = false;
    if kind == CERTIFICATE_REQUEST {
        asked = true;
        h.hash.update(&msg);
        (kind, msg) = h.message().await?;
    }
    if kind != SERVER_HELLO_DONE || msg.len() != 4 {
        return Err(invalid(format!("unexpected handshake message {kind}")));
    }
    h.hash.update(&msg);
    let identity = match (asked, &client) {
        (true, None) => return Err(CertError::ClientRequired.into()),
        (true, Some(id)) => Some(id),
        (false, _) => None,
    };
    if let Some(id) = identity {
        let list: Vec<u8> = id.certs.iter().flat_map(|c| prefixed(3, c.der())).collect();
        h.send(CERTIFICATE, &prefixed(3, &list)).await?;
    }

    let mut pre_master = [0u8; 48];
    Random.try_fill_bytes(&mut pre_master)?;
    pre_master[..2].copy_from_slice(&VERSION);
    let sealed = EncryptingKey::new(enc.public_key()?)
        .encrypt_der(&mut Random, &pre_master)
        .map_err(|_| invalid("cannot encrypt with the server certificate"))?;
    h.send(CLIENT_KEY_EXCHANGE, &prefixed(2, &sealed)).await?;

    let mut master = [0u8; 48];
    prf(
        &pre_master,
        "master secret",
        &[&client_random, &server_random],
        &mut master,
    );
    pre_master.fill(0);
    let mut keys = [0u8; 96];
    prf(
        &master,
        "key expansion",
        &[&server_random, &client_random],
        &mut keys,
    );
    let mut write = Half::new(&keys[..32], &keys[64..80]);
    let read = Half::new(&keys[32..64], &keys[80..]);
    keys.fill(0);

    if let Some(id) = identity {
        // 签的是到这里为止全部消息的摘要。
        let sig = id.sign(&h.digest())?;
        h.send(CERTIFICATE_VERIFY, &prefixed(2, &sig)).await?;
    }
    h.io.write_all(&plain_record(CHANGE_CIPHER_SPEC, &[1]))
        .await?;
    let mut verify = [0u8; 12];
    prf(&master, "client finished", &[&h.digest()], &mut verify);
    let finished = h.encode(FINISHED, &verify);
    let sealed = write.seal(HANDSHAKE, &finished)?;
    h.io.write_all(&sealed).await?;
    h.io.flush().await?;

    if h.record().await? != (CHANGE_CIPHER_SPEC, vec![1]) || !h.buf.is_empty() {
        return Err(invalid("unexpected record in the handshake"));
    }
    h.read = Some(read);
    prf(&master, "server finished", &[&h.digest()], &mut verify);
    master.fill(0);
    let got = h.expect(FINISHED).await?;
    if got != verify || !h.buf.is_empty() {
        return Err(invalid("the handshake was tampered with"));
    }
    Ok(TlcpStream {
        io: h.io,
        read: h.read.expect("set above"),
        write,
        raw: Vec::new(),
        plain: Vec::new(),
        plain_at: 0,
        out: Vec::new(),
        out_at: 0,
        eof: false,
        closing: false,
    })
}

/// 握手之后的加密连接。
pub struct TlcpStream<S> {
    io: S,
    read: Half,
    write: Half,
    /// 收到的密文，可能不够一条记录。
    raw: Vec<u8>,
    plain: Vec<u8>,
    plain_at: usize,
    /// 等待发出的密文。
    out: Vec<u8>,
    out_at: usize,
    eof: bool,
    closing: bool,
}

fn broken(e: Error) -> io::Error {
    match e {
        Error::Io(e) => e,
        e => io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlcpStream<S> {
    /// 从 raw 里取出一条完整的记录并解密，不够时返回 false。
    fn next_record(&mut self) -> Result<bool> {
        let Some(&[kind, a, b, hi, lo]) = self.raw.first_chunk::<5>() else {
            return Ok(false);
        };
        let len = u16::from_be_bytes([hi, lo]) as usize;
        if [a, b] != VERSION || len > MAX_RECORD {
            return Err(invalid("not a TLCP record"));
        }
        let Some(body) = self.raw.get(5..5 + len) else {
            return Ok(false);
        };
        let data = self.read.open(kind, body)?;
        self.raw.drain(..5 + len);
        match kind {
            DATA => (self.plain, self.plain_at) = (data, 0),
            ALERT if data.get(1) == Some(&0) => self.eof = true,
            ALERT => return Err(alert(&data)),
            k => return Err(invalid(format!("unexpected record type {k}"))),
        }
        Ok(true)
    }

    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.out_at < self.out.len() {
            let n = ready!(Pin::new(&mut self.io).poll_write(cx, &self.out[self.out_at..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.out_at += n;
        }
        self.out.clear();
        self.out_at = 0;
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for TlcpStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        loop {
            let rest = &me.plain[me.plain_at..];
            if !rest.is_empty() {
                let n = rest.len().min(buf.remaining());
                buf.put_slice(&rest[..n]);
                me.plain_at += n;
                return Poll::Ready(Ok(()));
            }
            if me.eof || buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            if me.next_record().map_err(broken)? {
                continue;
            }
            let mut chunk = [0u8; 8192];
            let mut part = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut me.io).poll_read(cx, &mut part))?;
            if part.filled().is_empty() {
                // 没有收到关闭通知就断开，可能被截断了；上层按长度收消息，会报数据不完整。
                me.eof = true;
            }
            me.raw.extend_from_slice(part.filled());
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for TlcpStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let me = self.get_mut();
        ready!(me.poll_drain(cx))?;
        let n = buf.len().min(MAX_SEND);
        if n > 0 {
            me.out = me.write.seal(DATA, &buf[..n]).map_err(broken)?;
            // 已经收下了这些数据，发不完的下次再发。
            if let Poll::Ready(Err(e)) = me.poll_drain(cx) {
                return Poll::Ready(Err(e));
            }
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        ready!(me.poll_drain(cx))?;
        Pin::new(&mut me.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        ready!(me.poll_drain(cx))?;
        if !me.closing {
            me.closing = true;
            me.out = me.write.seal(ALERT, &[1, 0]).map_err(broken)?;
            ready!(me.poll_drain(cx))?;
        }
        Pin::new(&mut me.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Half, Half) {
        (Half::new(&[1; 32], &[2; 16]), Half::new(&[1; 32], &[2; 16]))
    }

    #[test]
    fn records() {
        let (mut a, mut b) = pair();
        for n in [0, 1, 15, 16, 17, 4096, MAX_PLAIN] {
            let data = vec![7u8; n];
            let r = a.seal(DATA, &data).unwrap();
            assert_eq!(r.len(), 5 + u16::from_be_bytes([r[3], r[4]]) as usize);
            assert_eq!(b.open(DATA, &r[5..]).unwrap(), data, "{n}");
        }
        // 改动、换类型、重放、长度不对都不接受。
        let r = a.seal(DATA, b"hello").unwrap();
        for i in 5..r.len() {
            let mut bad = r.clone();
            bad[i] ^= 1;
            let (_, mut c) = pair();
            c.seq = b.seq;
            assert!(c.open(DATA, &bad[5..]).is_err(), "{i}");
        }
        let (_, mut c) = pair();
        assert!(c.open(DATA, &r[5..]).is_err());
        c.seq = b.seq;
        assert!(c.open(ALERT, &r[5..]).is_err());
        assert!(b.open(DATA, &r[5..]).is_ok());
        assert!(b.open(DATA, &r[5..]).is_err());
        for n in [0, 15, 16, 32, 48, 65] {
            assert!(b.open(DATA, &vec![0; n]).is_err());
        }
    }

    #[test]
    fn hmac_and_prf() {
        // GB/T 32905 附录里的例子。
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(
            hex(&Sm3::digest(b"abc")),
            "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0"
        );
        let (mut short, mut long) = ([0u8; 12], [0u8; 96]);
        prf(b"secret", "label", &[b"a", b"b"], &mut short);
        prf(b"secret", "label", &[b"ab"], &mut long);
        assert_eq!(short, long[..12]);
        assert_ne!(long[..32], long[32..64]);
    }

    fn options() -> GmOptions {
        GmOptions {
            host: "localhost".into(),
            verify: Verify::None,
            ca: None,
            client: None,
        }
    }

    /// 和 GmSSL 互通，服务器要求客户端证书（DM8 不会要求）。`DM_TEST_TLCP` 是它的地址，没有设置时跳过：
    /// `gmssl tlcp_server -cert server.pem -key signkey.pem … -cacert root.pem`，证书和 `tests/gm` 里的同一套。
    #[tokio::test]
    async fn client_certificate() {
        use crate::gmcert::tests::{CLIENT, CLIENT_KEY, ROOT};
        let Ok(addr) = std::env::var("DM_TEST_TLCP") else {
            eprintln!("DM_TEST_TLCP is not set, skipped");
            return;
        };
        let mut opts = GmOptions {
            verify: Verify::Full,
            ca: Some(ROOT.into()),
            client: Some((CLIENT.into(), CLIENT_KEY.into(), "1234".into())),
            ..options()
        };
        let tcp = tokio::net::TcpStream::connect(&addr).await.unwrap();
        let mut c = connect(tcp, &opts).await.unwrap();
        for n in [1, 5, 1500] {
            let data = vec![b'a'; n];
            c.write_all(&data).await.unwrap();
            c.flush().await.unwrap();
            let mut back = vec![0; n];
            c.read_exact(&mut back).await.unwrap();
            assert_eq!(back, data);
        }
        c.shutdown().await.unwrap();
        opts.client = None;
        let tcp = tokio::net::TcpStream::connect(&addr).await.unwrap();
        let r = connect(tcp, &opts).await;
        assert!(matches!(r, Err(Error::Cert(CertError::ClientRequired))));
    }

    /// 服务器中途断开、返回警报或乱回数据时报错，不会一直等。
    #[tokio::test]
    async fn bad_servers() {
        let mut hello = VERSION.to_vec();
        hello.extend_from_slice(&[0; 33]);
        hello.extend_from_slice(&[0, 0x2f, 0]);
        let mut wrong_suite = vec![SERVER_HELLO, 0, 0, hello.len() as u8];
        wrong_suite.extend_from_slice(&hello);
        for reply in [
            vec![],
            plain_record(ALERT, &[2, 40]),
            plain_record(ALERT, &[]),
            plain_record(HANDSHAKE, &[]),
            plain_record(DATA, b"x"),
            plain_record(HANDSHAKE, &[SERVER_HELLO, 0xff, 0xff, 0xff]),
            plain_record(HANDSHAKE, &[SERVER_HELLO, 0, 0, 1, 0]),
            plain_record(HANDSHAKE, &[SERVER_HELLO_DONE, 0, 0, 0]),
            plain_record(HANDSHAKE, &wrong_suite),
            vec![HANDSHAKE, 3, 3, 0, 1, 0],
            vec![HANDSHAKE, 1, 1, 0xff, 0xff, 0],
            vec![0x15; 100],
        ] {
            let (client, mut server) = tokio::io::duplex(1 << 16);
            server.write_all(&reply).await.unwrap();
            server.shutdown().await.unwrap();
            assert!(connect(client, &options()).await.is_err(), "{reply:?}");
        }
    }
}
