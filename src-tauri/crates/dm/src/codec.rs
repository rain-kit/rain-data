//! 整条消息的压缩、加密和校验（规格 §1.3、§1.4、§5），不做 IO。

use std::io::{Read, Write};

use bytes::{Bytes, BytesMut};

use crate::crypto::Cipher;
use crate::error::{Error, Result, invalid};
use crate::wire::{Frame, HEADER_LEN, MAX_MSG_LEN};

/// 连接建立过程中逐步确定的收发方式；默认值用于 STARTUP。
#[derive(Default)]
pub struct Codec {
    /// 末尾带 CRC32，代替包头的异或校验。
    pub crc: bool,
    /// 0 不压缩，1 总是压缩，2 较长的才压缩。
    pub compress: u8,
    /// 整条消息加密。
    pub cipher: Option<Cipher>,
}

/// 自动压缩时，超过这个长度才压缩。
const COMPRESS_MIN: usize = 8192;

fn xor(head: &[u8]) -> u8 {
    head[..19].iter().fold(0, |a, b| a ^ b)
}

impl Codec {
    pub fn encode(&self, mut msg: BytesMut) -> Result<Bytes> {
        let len = msg.len() - HEADER_LEN;
        if len > 0 {
            let compress = self.compress == 1 || (self.compress == 2 && len > COMPRESS_MIN);
            if compress {
                let body = deflate(&msg[HEADER_LEN..])?;
                msg[18] = 1;
                msg.truncate(HEADER_LEN);
                msg.extend_from_slice(&body);
            }
            if let Some(c) = &self.cipher {
                let body = c.seal(&msg[HEADER_LEN..]);
                msg.truncate(HEADER_LEN);
                msg.extend_from_slice(&body);
            }
        }
        if msg.len() + 4 > MAX_MSG_LEN {
            return Err(Error::Unsupported("statement longer than 512 MB".into()));
        }
        let len = msg.len() - HEADER_LEN;
        if self.crc {
            msg[6..10].copy_from_slice(&((len + 4) as i32).to_le_bytes());
            let crc = crc32fast::hash(&msg);
            msg.extend_from_slice(&crc.to_le_bytes());
        } else {
            msg[6..10].copy_from_slice(&(len as i32).to_le_bytes());
            msg[19] = xor(&msg);
        }
        Ok(msg.freeze())
    }

    /// 包头之后还要读多少字节。
    pub fn body_len(head: &[u8; HEADER_LEN]) -> Result<usize> {
        let n = i32::from_le_bytes([head[6], head[7], head[8], head[9]]);
        match usize::try_from(n) {
            Ok(n) if n <= MAX_MSG_LEN => Ok(n),
            _ => Err(invalid(format!("message length {n}"))),
        }
    }

    /// `raw` 是收到的包头和 body。
    pub fn decode(&self, mut raw: Vec<u8>) -> Result<Frame> {
        if raw.len() < HEADER_LEN {
            return Err(invalid("message shorter than the header"));
        }
        if self.crc {
            let end = raw.len() - 4;
            if end < HEADER_LEN || crc32fast::hash(&raw[..end]).to_le_bytes() != raw[end..] {
                return Err(invalid("checksum mismatch"));
            }
            raw.truncate(end);
        } else if xor(&raw) != raw[19] {
            return Err(invalid("checksum mismatch"));
        }
        if raw.len() > HEADER_LEN {
            if let Some(c) = &self.cipher {
                let body = c.open(&raw[HEADER_LEN..])?;
                raw.truncate(HEADER_LEN);
                raw.extend_from_slice(&body);
            }
            if raw[18] == 1 {
                let body = inflate(&raw[HEADER_LEN..])?;
                raw.truncate(HEADER_LEN);
                raw.extend_from_slice(&body);
            }
        }
        Frame::new(raw.into())
    }
}

/// `u32 原长度 ‖ zlib 数据`。
fn deflate(body: &[u8]) -> Result<Vec<u8>> {
    let mut e = flate2::write::ZlibEncoder::new(
        (body.len() as u32).to_le_bytes().to_vec(),
        flate2::Compression::default(),
    );
    e.write_all(body)?;
    Ok(e.finish()?)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let (head, data) = data
        .split_first_chunk::<4>()
        .ok_or_else(|| invalid("compressed body too short"))?;
    let len = u32::from_le_bytes(*head) as usize;
    if len > MAX_MSG_LEN {
        return Err(invalid(format!("message length {len}")));
    }
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .take(len as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| invalid(format!("compressed body: {e}")))?;
    if out.len() != len {
        return Err(invalid("compressed body has a wrong length"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    fn sample(n: usize) -> BytesMut {
        let mut w = Writer::new(5, 7);
        for i in 0..n {
            w.push_u8((i % 13) as u8);
        }
        w.finish()
    }

    #[test]
    fn round_trips() {
        let key: Vec<u8> = (1..=32).collect();
        for crc in [false, true] {
            for compress in 0..3 {
                for cipher in [None, Some(132), Some(66)] {
                    let c = Codec {
                        crc,
                        compress,
                        cipher: cipher.map(|id| Cipher::new(id, &key).unwrap()),
                    };
                    for n in [0, 1, 5, 9000] {
                        let sent = c.encode(sample(n)).unwrap();
                        let f = c.decode(sent.to_vec()).unwrap();
                        assert_eq!(f.stmt_id().unwrap(), 7);
                        assert_eq!(f.data[HEADER_LEN..], sample(n)[HEADER_LEN..]);
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_damaged_messages() {
        for crc in [false, true] {
            let c = Codec {
                crc,
                ..Default::default()
            };
            let mut bad = c.encode(sample(10)).unwrap().to_vec();
            bad[0] ^= 1;
            assert!(c.decode(bad).is_err());
            assert!(c.decode(vec![0; 3]).is_err());
        }
        let c = Codec {
            crc: true,
            ..Default::default()
        };
        assert!(c.decode(vec![0; HEADER_LEN]).is_err());
        let mut head = [0u8; HEADER_LEN];
        head[6..10].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(Codec::body_len(&head).is_err());
        head[6..10].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(Codec::body_len(&head).is_err());
    }

    #[test]
    fn inflate_checks_the_length() {
        let good = deflate(&[7; 1000]).unwrap();
        assert_eq!(inflate(&good).unwrap(), [7; 1000]);
        for len in [0u32, 999, 1001, u32::MAX] {
            let mut bad = good.clone();
            bad[..4].copy_from_slice(&len.to_le_bytes());
            assert!(inflate(&bad).is_err());
        }
        assert!(inflate(&[1, 2]).is_err());
    }
}
