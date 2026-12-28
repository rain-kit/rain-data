//! 底层读写：小端整数、包头、字符串编码（规格 §1）。

use bytes::{BufMut, Bytes, BytesMut};

use crate::error::{Error, Result, invalid};

pub const HEADER_LEN: usize = 64;
/// 单条消息的最大长度。
pub const MAX_MSG_LEN: usize = 536_870_912;

/// 服务器的字符集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Gb18030,
    EucKr,
}

impl Encoding {
    pub(crate) fn from_code(c: i32) -> Self {
        match c {
            1 => Encoding::Utf8,
            2 => Encoding::EucKr,
            _ => Encoding::Gb18030,
        }
    }

    fn rs(self) -> &'static encoding_rs::Encoding {
        match self {
            Encoding::Utf8 => encoding_rs::UTF_8,
            Encoding::Gb18030 => encoding_rs::GB18030,
            Encoding::EucKr => encoding_rs::EUC_KR,
        }
    }

    pub fn name(self) -> &'static str {
        self.rs().name()
    }

    /// 解不出来时返回 None，不替换字符。
    pub fn decode(self, b: &[u8]) -> Option<String> {
        self.rs()
            .decode_without_bom_handling_and_without_replacement(b)
            .map(|s| s.into_owned())
    }

    /// 名称、消息这类只用来显示的文本。
    pub(crate) fn decode_lossy(self, b: &[u8]) -> String {
        self.rs().decode_without_bom_handling(b).0.into_owned()
    }

    pub fn encode(self, s: &str) -> Result<Vec<u8>> {
        let (b, _, unmappable) = self.rs().encode(s);
        if unmappable {
            return Err(Error::Unmappable);
        }
        Ok(b.into_owned())
    }
}

/// 请求：前 64 字节是包头，固定字段用 `set`（绝对偏移），变长数据用 `push`。
pub struct Writer {
    buf: BytesMut,
}

impl Writer {
    pub fn new(cmd: i16, stmt_id: i32) -> Self {
        let mut buf = BytesMut::with_capacity(256);
        buf.resize(HEADER_LEN, 0);
        let mut w = Writer { buf };
        w.set(0, &stmt_id.to_le_bytes());
        w.set(4, &cmd.to_le_bytes());
        w
    }

    pub fn set(&mut self, off: usize, v: &[u8]) {
        self.buf[off..off + v.len()].copy_from_slice(v);
    }

    pub fn set_u8(&mut self, off: usize, v: u8) {
        self.buf[off] = v;
    }

    pub fn push(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub fn push_u8(&mut self, v: u8) {
        self.buf.put_u8(v);
    }

    pub fn push_i16(&mut self, v: i16) {
        self.buf.put_i16_le(v);
    }

    pub fn push_i32(&mut self, v: i32) {
        self.buf.put_i32_le(v);
    }

    pub fn push_i64(&mut self, v: i64) {
        self.buf.put_i64_le(v);
    }

    /// i32 长度加数据。
    pub fn push_sized(&mut self, b: &[u8]) {
        self.push_i32(b.len() as i32);
        self.push(b);
    }

    /// 写上 body 长度，返回完整的明文消息。
    pub fn finish(mut self) -> BytesMut {
        let len = (self.buf.len() - HEADER_LEN) as i32;
        self.set(6, &len.to_le_bytes());
        self.buf
    }
}

/// 按顺序读取，`bytes` 返回原缓冲的切片。
pub struct Reader {
    data: Bytes,
    pos: usize,
}

macro_rules! read_int {
    ($($name:ident: $t:ty),*) => {$(
        pub fn $name(&mut self) -> Result<$t> {
            let b = self.take(size_of::<$t>())?;
            Ok(<$t>::from_le_bytes(b.try_into().expect("size checked")))
        }
    )*};
}

impl Reader {
    pub fn new(data: Bytes, pos: usize) -> Self {
        Reader { data, pos }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn claim(&mut self, n: usize) -> Result<std::ops::Range<usize>> {
        if n > self.remaining() {
            return Err(invalid(format!(
                "need {n} bytes at offset {}, have {}",
                self.pos,
                self.remaining()
            )));
        }
        let start = self.pos;
        self.pos += n;
        Ok(start..start + n)
    }

    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let r = self.claim(n)?;
        Ok(&self.data[r])
    }

    read_int!(u8: u8, u16: u16, i16: i16, i32: i32, u32: u32, i64: i64);

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.claim(n).map(|_| ())
    }

    pub fn bytes(&mut self, n: usize) -> Result<Bytes> {
        let r = self.claim(n)?;
        Ok(self.data.slice(r))
    }

    /// i32 长度加数据，长度为负时是空的。
    pub fn sized(&mut self) -> Result<Bytes> {
        let n = self.i32()?;
        self.bytes(n.max(0) as usize)
    }

    pub fn text(&mut self, n: usize, enc: Encoding) -> Result<String> {
        Ok(enc.decode_lossy(&self.bytes(n)?))
    }

    pub fn sized_text(&mut self, enc: Encoding) -> Result<String> {
        Ok(enc.decode_lossy(&self.sized()?))
    }
}

/// 收完并还原（解密、解压、校验）的一条响应。
pub struct Frame {
    pub data: Bytes,
}

macro_rules! int_at {
    ($($name:ident: $t:ty),*) => {$(
        pub fn $name(&self, off: usize) -> Result<$t> {
            self.data
                .get(off..off + size_of::<$t>())
                .map(|b| <$t>::from_le_bytes(b.try_into().expect("size checked")))
                .ok_or_else(|| invalid(format!("no field at offset {off}")))
        }
    )*};
}

impl Frame {
    pub fn new(data: Bytes) -> Result<Self> {
        if data.len() < HEADER_LEN {
            return Err(invalid("message shorter than the header"));
        }
        Ok(Frame { data })
    }

    int_at!(u8_at: u8, u16_at: u16, i16_at: i16, i32_at: i32, u32_at: u32, i64_at: i64);

    pub fn stmt_id(&self) -> Result<i32> {
        self.i32_at(0)
    }

    pub fn ret_code(&self) -> Result<i32> {
        self.i32_at(10)
    }

    pub fn body(&self) -> Reader {
        Reader::new(self.data.clone(), HEADER_LEN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        for enc in [Encoding::Utf8, Encoding::Gb18030] {
            for s in ["", "abc", "达梦", "𠀀😀"] {
                assert_eq!(enc.decode(&enc.encode(s).unwrap()).as_deref(), Some(s));
            }
            assert_eq!(enc.decode(&[b'a', 0xff]), None);
        }
        // 开头像 BOM 的数据不能改用别的编码解。
        assert_eq!(
            Encoding::Utf8.decode(b"\xef\xbb\xbfa").as_deref(),
            Some("\u{feff}a")
        );
        assert!(matches!(
            Encoding::EucKr.encode("a😀"),
            Err(Error::Unmappable)
        ));
    }

    #[test]
    fn reader_never_panics() {
        let mut r = Reader::new(Bytes::from_static(&[0xff, 0xff, 0xff, 0x7f, 1]), 0);
        assert!(r.sized().is_err());
        let mut r = Reader::new(Bytes::from_static(&[1]), 9);
        assert_eq!(r.remaining(), 0);
        assert!(r.u8().is_err());
        assert!(Frame::new(Bytes::from_static(&[0; 10])).is_err());
    }
}
