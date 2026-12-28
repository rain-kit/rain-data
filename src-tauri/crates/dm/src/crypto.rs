//! 密钥交换和对称加密（规格 §4）。
//!
//! 算法、密钥长度和固定的初始向量都由服务器规定，只能照做；要防窃听和篡改得用 TLS。

use aes::{Aes128, Aes192, Aes256};
use cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use des::{Des, TdesEde3};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use ring::rand::{SecureRandom, SystemRandom};
use sm4::Sm4;

use crate::error::{Error, Result, invalid};

const DH_P: &str = "C009D877BAF5FAF416B7F778E6115DCB90D65217DCC2F08A9DFCB5A192C593EBAB02929266B8DBFC2021039FDBD4B7FDE2B996E00008F57AE6EFB4ED3F17B6D3";
const DH_G: u32 = 5;

/// 固定的初始向量，取前一个分组的长度。
const IV: [u8; 16] = [
    0x20, 0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x2f, 0x30,
];

/// 只加密用户名和密码时用的算法。
pub const DES_CFB: i32 = 132;
/// 加密消息末尾的摘要算法，只有这一种。
pub const HASH_MD5: i32 = 4352;

fn prime() -> BigUint {
    BigUint::parse_bytes(DH_P.as_bytes(), 16).expect("constant")
}

/// 客户端的 DH 私钥。
pub struct DhKey(BigUint);

impl DhKey {
    pub fn generate() -> Result<Self> {
        let mut buf = [0u8; 64];
        loop {
            SystemRandom::new()
                .fill(&mut buf)
                .map_err(|_| std::io::Error::other("no random source"))?;
            let x = BigUint::from_bytes_be(&buf);
            if x > BigUint::from(1u32) && x < prime() {
                return Ok(DhKey(x));
            }
        }
    }

    /// 64 字节大端，左边补零。
    pub fn public(&self) -> [u8; 64] {
        let b = BigUint::from(DH_G).modpow(&self.0, &prime()).to_bytes_be();
        let mut out = [0u8; 64];
        out[64 - b.len()..].copy_from_slice(&b);
        out
    }

    /// 会话密钥：大端，没有前导零。
    pub fn session_key(&self, server: &[u8]) -> Vec<u8> {
        BigUint::from_bytes_be(server)
            .modpow(&self.0, &prime())
            .to_bytes_be()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ecb,
    Cbc,
    Cfb,
    Ofb,
}

enum Algo {
    Des(Des),
    Des3(TdesEde3),
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
    Sm4(Sm4),
}

macro_rules! each {
    ($algo:expr, $c:ident => $e:expr) => {
        match $algo {
            Algo::Des($c) => $e,
            Algo::Des3($c) => $e,
            Algo::Aes128($c) => $e,
            Algo::Aes192($c) => $e,
            Algo::Aes256($c) => $e,
            Algo::Sm4($c) => $e,
        }
    };
}

impl Algo {
    fn block(&self) -> usize {
        match self {
            Algo::Des(_) | Algo::Des3(_) => 8,
            _ => 16,
        }
    }

    /// b 的长度必须是一个分组。
    fn encrypt(&self, b: &mut [u8]) {
        each!(self, c => c.encrypt_block(b.try_into().expect("one block")))
    }

    fn decrypt(&self, b: &mut [u8]) {
        each!(self, c => c.decrypt_block(b.try_into().expect("one block")))
    }
}

enum Kind {
    Block(Box<Algo>, Mode),
    Rc4(Vec<u8>),
}

pub struct Cipher {
    kind: Kind,
    name: String,
}

impl Cipher {
    /// 算法编号见规格 §4.5 和 `V$CIPHERS`，密钥取会话密钥的开头。
    pub fn new(id: i32, key: &[u8]) -> Result<Self> {
        let take = |n: usize| {
            key.get(..n)
                .ok_or_else(|| invalid("session key is too short"))
        };
        let unsupported = || Error::Unsupported(format!("communication cipher {id}"));
        let size = |_| unsupported();
        if id == 0x1000 {
            return Ok(Cipher {
                kind: Kind::Rc4(take(16)?.to_vec()),
                name: "RC4".into(),
            });
        }
        // SM4 的编号从 64 开始，和其他算法不同。
        let (algo, mode) = if (65..=72).contains(&id) {
            (0x40, id - 0x40)
        } else {
            (id & !0x7f, id & 0x7f)
        };
        let (mode, suffix) = match mode {
            1 => (Mode::Ecb, "ECB"),
            2 => (Mode::Cbc, "CBC"),
            4 => (Mode::Cfb, "CFB"),
            8 => (Mode::Ofb, "OFB"),
            _ => return Err(unsupported()),
        };
        let (algo, name) = match algo {
            0x40 => (
                Algo::Sm4(Sm4::new_from_slice(take(16)?).map_err(size)?),
                "SM4",
            ),
            0x80 => (
                Algo::Des(Des::new_from_slice(take(8)?).map_err(size)?),
                "DES",
            ),
            0x100 => {
                let mut k = take(16)?.to_vec();
                k.extend_from_slice(&key[..8]);
                (
                    Algo::Des3(TdesEde3::new_from_slice(&k).map_err(size)?),
                    "DESEDE",
                )
            }
            0x200 => (
                Algo::Aes128(Aes128::new_from_slice(take(16)?).map_err(size)?),
                "AES128",
            ),
            0x400 => (
                Algo::Aes192(Aes192::new_from_slice(take(24)?).map_err(size)?),
                "AES192",
            ),
            0x800 => (
                Algo::Aes256(Aes256::new_from_slice(take(32)?).map_err(size)?),
                "AES256",
            ),
            _ => return Err(unsupported()),
        };
        Ok(Cipher {
            kind: Kind::Block(Box::new(algo), mode),
            name: format!("{name}_{suffix}"),
        })
    }

    /// 服务器上的名称，如 `SM4_CBC`。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 加密一条消息，末尾带明文的摘要。
    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let mut out = self.encrypt(plain);
        out.extend_from_slice(&Md5::digest(plain));
        out
    }

    /// 解密 [`Cipher::seal`] 的结果，摘要不对时报错。
    pub fn open(&self, data: &[u8]) -> Result<Vec<u8>> {
        let (body, digest) = data
            .split_last_chunk::<16>()
            .ok_or_else(|| invalid("encrypted message is too short"))?;
        let plain = self.decrypt(body)?;
        if Md5::digest(&plain).as_slice() != digest {
            return Err(invalid("encrypted message has a wrong digest"));
        }
        Ok(plain)
    }

    pub fn encrypt(&self, plain: &[u8]) -> Vec<u8> {
        let (c, mode) = match &self.kind {
            Kind::Rc4(key) => return rc4(key, plain),
            Kind::Block(c, mode) => (c, *mode),
        };
        let bs = c.block();
        let mut prev = IV[..bs].to_vec();
        let mut out = plain.to_vec();
        match mode {
            Mode::Ecb | Mode::Cbc => {
                let pad = bs - plain.len() % bs;
                out.resize(plain.len() + pad, pad as u8);
                for b in out.chunks_mut(bs) {
                    if mode == Mode::Cbc {
                        xor(b, &prev);
                    }
                    c.encrypt(b);
                    prev.copy_from_slice(b);
                }
            }
            Mode::Cfb => {
                for b in out.chunks_mut(bs) {
                    c.encrypt(&mut prev);
                    xor(b, &prev);
                    if b.len() == bs {
                        prev.copy_from_slice(b);
                    }
                }
            }
            Mode::Ofb => {
                for b in out.chunks_mut(bs) {
                    c.encrypt(&mut prev);
                    xor(b, &prev);
                }
            }
        }
        out
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        let (c, mode) = match &self.kind {
            Kind::Rc4(key) => return Ok(rc4(key, data)),
            Kind::Block(_, Mode::Ofb) => return Ok(self.encrypt(data)),
            Kind::Block(c, mode) => (c, *mode),
        };
        let bs = c.block();
        let mut prev = IV[..bs].to_vec();
        let mut out = data.to_vec();
        if mode == Mode::Cfb {
            for (b, sent) in out.chunks_mut(bs).zip(data.chunks(bs)) {
                c.encrypt(&mut prev);
                xor(b, &prev);
                if sent.len() == bs {
                    prev.copy_from_slice(sent);
                }
            }
            return Ok(out);
        }
        if data.is_empty() || !data.len().is_multiple_of(bs) {
            return Err(invalid("encrypted message is not block aligned"));
        }
        for (b, sent) in out.chunks_mut(bs).zip(data.chunks(bs)) {
            c.decrypt(b);
            if mode == Mode::Cbc {
                xor(b, &prev);
                prev.copy_from_slice(sent);
            }
        }
        let pad = out.last().map_or(0, |&n| n as usize);
        if pad == 0 || pad > bs {
            return Err(invalid("encrypted message has wrong padding"));
        }
        out.truncate(out.len() - pad);
        Ok(out)
    }
}

fn xor(b: &mut [u8], with: &[u8]) {
    b.iter_mut().zip(with).for_each(|(a, k)| *a ^= k);
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_agreement() {
        let (a, b) = (DhKey::generate().unwrap(), DhKey::generate().unwrap());
        assert_eq!(a.session_key(&b.public()), b.session_key(&a.public()));
    }

    #[test]
    fn round_trips() {
        let key: Vec<u8> = (1..=40).collect();
        let algos = [0x40, 0x80, 0x100, 0x200, 0x400, 0x800];
        let ids = algos.iter().flat_map(|a| [1, 2, 4, 8].map(|m| a | m));
        for id in ids.chain([0x1000]) {
            let c = Cipher::new(id, &key).unwrap();
            for n in [0u8, 1, 7, 8, 15, 16, 17, 100] {
                let p: Vec<u8> = (0..n).collect();
                assert_eq!(c.decrypt(&c.encrypt(&p)).unwrap(), p, "{} {n}", c.name());
                let sealed = c.seal(&p);
                assert_eq!(c.open(&sealed).unwrap(), p, "{} {n}", c.name());
                let mut bad = sealed;
                *bad.last_mut().unwrap() ^= 1;
                assert!(c.open(&bad).is_err());
            }
        }
    }

    #[test]
    fn names_and_unknown_ids() {
        let key = [7u8; 32];
        for (id, name) in [
            (65, "SM4_ECB"),
            (66, "SM4_CBC"),
            (68, "SM4_CFB"),
            (72, "SM4_OFB"),
            (132, "DES_CFB"),
            (514, "AES128_CBC"),
            (2052, "AES256_CFB"),
        ] {
            assert_eq!(Cipher::new(id, &key).unwrap().name(), name);
        }
        for id in [0, 64, 67, 80, 96, 144, 4352, 5001, -1] {
            assert!(Cipher::new(id, &key).is_err(), "{id}");
        }
        assert!(Cipher::new(2050, &key[..31]).is_err());
    }

    #[test]
    fn known_vectors() {
        assert_eq!(
            rc4(b"Key", b"Plaintext"),
            [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]
        );
        // GB/T 32907 附录 A。
        let key = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ];
        let c = Cipher::new(65, &key).unwrap();
        assert_eq!(
            c.encrypt(&key)[..16],
            [
                0x68, 0x1e, 0xdf, 0x34, 0xd2, 0x06, 0x96, 0x5e, 0x86, 0xb3, 0xe9, 0x4f, 0x53, 0x6e,
                0x42, 0x46
            ]
        );
    }

    #[test]
    fn damaged_ciphertext() {
        let c = Cipher::new(66, &[7; 16]).unwrap();
        assert!(c.decrypt(&[]).is_err());
        assert!(c.decrypt(&[1; 15]).is_err());
        assert!(c.open(&[1; 15]).is_err());
    }
}
