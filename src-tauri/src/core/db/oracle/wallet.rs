//! Oracle 钱包：客户端库只能打开自动登录的 `cwallet.sso`，路径也只认 ASCII。只有要密码的 `ewallet.p12`，
//! 或者路径里有客户端库不认的字符时，在临时目录里准备一份，连接结束后删除。

use std::io;
use std::path::{Path, PathBuf};

use aes::Aes128;
use aes::cipher::{Block, BlockCipherEncrypt, KeyInit};
use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
use ring::rand::{SecureRandom, SystemRandom};

use crate::i18n::Msg;
use crate::util::expand_home;

const SSO: &str = "cwallet.sso";
const P12: &str = "ewallet.p12";
/// `cwallet.sso` 的文件头，后面是随机密钥、加密后的 PKCS#12 密码和 PKCS#12 本身。
const SSO_MAGIC: [u8; 8] = [0xA1, 0xF8, 0x4E, 0x36, 0, 0, 0, 6];
const SSO_IV: [u8; 16] = [
    0xC0, 0x34, 0xD8, 0x31, 0x1C, 0x02, 0xCE, 0xF8, 0x51, 0xF0, 0x14, 0x4B, 0x81, 0xED, 0x4B, 0xF2,
];

/// 可以交给客户端库的钱包目录。丢弃时删除临时目录。
#[derive(Debug)]
pub struct Wallet {
    dir: PathBuf,
    temp: bool,
}

impl Wallet {
    pub fn dir(&self) -> String {
        self.dir.display().to_string()
    }
}

impl Drop for Wallet {
    fn drop(&mut self) {
        if self.temp
            && let Err(e) = std::fs::remove_dir_all(&self.dir)
        {
            tracing::warn!(err = %e, "删除临时钱包失败");
        }
    }
}

/// 准备钱包。path 是钱包所在的目录，也可以是里面的文件；password 只在没有 `cwallet.sso` 时使用。
pub fn open(path: &str, password: &str) -> Result<Wallet, Msg> {
    let mut dir = expand_home(path);
    if dir.is_file() {
        dir.pop();
    }
    let sso = dir.join(SSO);
    if sso.is_file() {
        if plain_path(&dir) {
            return Ok(Wallet { dir, temp: false });
        }
        return std::fs::read(&sso)
            .and_then(|d| temp(&d))
            .map_err(|e| failed(&e.to_string()));
    }
    let p12 = dir.join(P12);
    if !p12.is_file() {
        let path = dir.display();
        return Err(msg!(
            "err.oracle.walletMissing",
            "目录里没有 cwallet.sso 或 ewallet.p12：{path}",
            path
        ));
    }
    if password.is_empty() {
        return Err(msg!(
            "err.oracle.walletPassword",
            "钱包没有启用自动登录，请填写钱包密码"
        ));
    }
    let data = std::fs::read(&p12).map_err(|e| failed(&e.to_string()))?;
    let sso = auto_login(&data, password)?;
    temp(&sso).map_err(|e| failed(&e.to_string()))
}

fn failed(reason: &str) -> Msg {
    msg!("err.oracle.walletFailed", "打开钱包失败：{reason}", reason)
}

/// 客户端库能直接使用的路径。
fn plain_path(p: &Path) -> bool {
    p.to_str().is_some_and(|s| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " \\/:._-~".contains(c))
    })
}

fn temp(sso: &[u8]) -> io::Result<Wallet> {
    let name = format!("rain-data-{}", uuid::Uuid::new_v4().simple());
    // 用户名不是 ASCII 时，系统的临时目录也不能用。
    let bases = [
        Some(std::env::temp_dir()),
        std::env::var_os("ProgramData").map(PathBuf::from),
        cfg!(unix).then(|| PathBuf::from("/tmp")),
    ];
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for base in bases.into_iter().flatten().filter(|b| plain_path(b)) {
        let dir = base.join(&name);
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&dir);
        if let Err(e) = made {
            last = e;
            continue;
        }
        let w = Wallet { dir, temp: true };
        std::fs::write(w.dir.join(SSO), sso)?;
        return Ok(w);
    }
    Err(last)
}

/// 由 PKCS#12 和它的密码生成自动登录的钱包。
fn auto_login(p12: &[u8], password: &str) -> Result<Vec<u8>, Msg> {
    // 先确认密码正确，错误的密码交给客户端库时看不出原因。
    let store = read_store(p12, password)?;
    // 文件里放密码的正好是一个 16 字节的块：更长的放不下，更短的补零后 19c 的客户端库不认，
    // 都换成 16 字节的随机密码重新写一份。
    if password.len() == 16 {
        return Ok(wrap(p12, password.as_bytes()));
    }
    let short = random::<8>()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let data = store
        .writer(&short)
        .write()
        .map_err(|e| failed(&e.to_string()))?;
    Ok(wrap(&data, short.as_bytes()))
}

fn read_store(data: &[u8], password: &str) -> Result<KeyStore, Msg> {
    let read = |policy| {
        KeyStore::from_pkcs12(data, password, policy).map_err(|e| {
            let reason = e.to_string();
            msg!(
                "err.oracle.walletInvalid",
                "打开钱包失败，请检查钱包密码：{reason}",
                reason
            )
        })
    };
    // 一种读法只给出带私钥的证书链，另一种只给出单独的证书，合在一起才完整。
    let chains = read(Pkcs12ImportPolicy::Relaxed)?;
    let raw = read(Pkcs12ImportPolicy::Raw)?;
    let mut store = KeyStore::new();
    let mut seen = Vec::new();
    for (name, e) in chains.entries() {
        if let KeyStoreEntry::PrivateKeyChain(c) = e {
            seen.extend(c.certs().first().map(|c| c.as_der().to_vec()));
            store.add_entry(name, e.clone());
        }
    }
    for (name, e) in raw.entries() {
        if let KeyStoreEntry::Certificate(c) = e
            && !seen.iter().any(|l| l == c.as_der())
        {
            seen.push(c.as_der().to_vec());
            store.add_entry(name, e.clone());
        }
    }
    Ok(store)
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    SystemRandom::new()
        .fill(&mut out)
        .expect("system random source");
    out
}

/// password 必须是 16 字节。
fn wrap(p12: &[u8], password: &[u8]) -> Vec<u8> {
    let key = random::<16>().map(|b| b & 0x7F);
    let mut block = Block::<Aes128>::default();
    for (i, b) in block.iter_mut().enumerate() {
        *b = password[i] ^ SSO_IV[i];
    }
    Aes128::new(&key.into()).encrypt_block(&mut block);
    let mut out = SSO_MAGIC.to_vec();
    out.extend_from_slice(&((1 + key.len() + block.len()) as u32).to_be_bytes());
    out.push(6);
    out.extend_from_slice(&key);
    out.extend_from_slice(&block);
    out.extend_from_slice(p12);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/docker/oracle-tls")
            .join(name)
    }

    #[test]
    fn password_wallet() {
        let data = std::fs::read(fixture("client").join(P12)).unwrap();
        let e = auto_login(&data, "wrong").unwrap_err();
        assert_eq!(e.i18n, "err.oracle.walletInvalid");
        let s = auto_login(&data, "Rain_wallet1").unwrap();
        assert_eq!(&s[..13], b"\xA1\xF8\x4E\x36\0\0\0\x06\0\0\0\x21\x06");
        assert!(!s.ends_with(&data));

        // 换过密码以后，证书和私钥都还在。
        let store = read_store(&data, "Rain_wallet1").unwrap();
        assert_eq!(store.entries().count(), 2);
        for (password, kept) in [
            ("0123456789abcdef", true),
            ("a much longer wallet password", false),
        ] {
            let p12 = store.writer(password).write().unwrap();
            assert_eq!(auto_login(&p12, password).unwrap().ends_with(&p12), kept);
            assert_eq!(read_store(&p12, password).unwrap().entries().count(), 2);
        }
    }

    #[test]
    fn locations() {
        let base = std::env::temp_dir().join(format!("rain-钱包({})", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.display().to_string();
        assert_eq!(
            open(&path, "").unwrap_err().i18n,
            "err.oracle.walletMissing"
        );
        std::fs::copy(fixture("client").join(P12), base.join(P12)).unwrap();
        assert_eq!(
            open(&path, "").unwrap_err().i18n,
            "err.oracle.walletPassword"
        );
        let w = open(&path, "Rain_wallet1").unwrap();
        let dir = w.dir.clone();
        assert!(w.temp && plain_path(&dir) && dir.join(SSO).is_file());
        drop(w);
        assert!(!dir.exists());
        std::fs::copy(fixture("trust").join(SSO), base.join(SSO)).unwrap();
        // 路径里有中文和括号，复制到临时目录；选的是里面的文件也可以。
        let w = open(&base.join(SSO).display().to_string(), "").unwrap();
        assert!(w.temp);
        drop(w);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
