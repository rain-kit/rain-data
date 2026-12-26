//! 值的解码：gzip / zlib 解压，MessagePack 和没有 schema 的 Protobuf 转成可读的文本。

use std::fmt::{self, Write as _};
use std::io::Read;

use flate2::read::{MultiGzDecoder, ZlibDecoder};
use serde::{Deserialize, Serialize};

/// 解压后最多的字节数，防止压缩炸弹。
pub const MAX_INFLATED: usize = 64 << 20;
/// 返回的文本最多的字节数，超过时截断。
const MAX_TEXT: usize = 4 << 20;
/// 解压后不是文本时，十六进制显示开头的字节数（与字符串值只读取开头 64KB 一致）。
const MAX_HEX: usize = 64 << 10;
/// MessagePack 和 Protobuf 嵌套的最大层数。
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    /// 先按文件头识别压缩格式，再依次尝试 MessagePack 和 Protobuf。
    Auto,
    Gzip,
    Zlib,
    Msgpack,
    Protobuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decoded {
    /// 依次用到的解码方式：gzip、zlib、msgpack、protobuf，最后一步可能是 json、text 或 hex。
    pub steps: Vec<&'static str>,
    /// 解码后的文本，最后一步是 hex 时是十六进制。
    pub text: String,
    /// 解码后的字节数。
    pub len: usize,
    /// 文本超过上限，只返回了开头。
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// 解压失败：格式名和原因。
    Inflate(&'static str, String),
    TooLarge,
    /// 不是有效的 MessagePack，出错的字节偏移。
    Msgpack(usize),
    /// 不是有效的 Protobuf，出错的字节偏移。
    Protobuf(usize),
    /// 自动识别时没有识别出格式。
    Unknown,
}

pub fn decode(data: &[u8], codec: Codec) -> Result<Decoded, DecodeError> {
    match codec {
        Codec::Gzip => Ok(render(
            vec!["gzip"],
            &inflate(MultiGzDecoder::new(data), "gzip")?,
        )),
        Codec::Zlib => Ok(render(
            vec!["zlib"],
            &inflate(ZlibDecoder::new(data), "zlib")?,
        )),
        Codec::Msgpack => msgpack(data)
            .map(|o| o.finish(vec!["msgpack"], data.len()))
            .map_err(DecodeError::Msgpack),
        Codec::Protobuf => protobuf(data)
            .map(|o| o.finish(vec!["protobuf"], data.len()))
            .map_err(DecodeError::Protobuf),
        Codec::Auto => {
            if is_gzip(data) {
                return decode(data, Codec::Gzip);
            }
            if is_zlib(data) {
                match inflate(ZlibDecoder::new(data), "zlib") {
                    Ok(b) => return Ok(render(vec!["zlib"], &b)),
                    Err(DecodeError::TooLarge) => return Err(DecodeError::TooLarge),
                    Err(_) => {}
                }
            }
            if looks_text(data) {
                return Err(DecodeError::Unknown);
            }
            if let Ok(o) = msgpack(data) {
                return Ok(o.finish(vec!["msgpack"], data.len()));
            }
            protobuf(data)
                .map(|o| o.finish(vec!["protobuf"], data.len()))
                .map_err(|_| DecodeError::Unknown)
        }
    }
}

fn is_gzip(data: &[u8]) -> bool {
    data.len() >= 10 && data[0] == 0x1f && data[1] == 0x8b
}

/// zlib 头：压缩方法是 deflate，前两个字节按大端是 31 的倍数。
fn is_zlib(data: &[u8]) -> bool {
    data.len() >= 2
        && data[0] & 0x0f == 8
        && (u16::from(data[0]) << 8 | u16::from(data[1])) % 31 == 0
}

fn inflate(r: impl Read, name: &'static str) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    r.take(MAX_INFLATED as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| DecodeError::Inflate(name, e.to_string()))?;
    if out.len() > MAX_INFLATED {
        return Err(DecodeError::TooLarge);
    }
    Ok(out)
}

/// 解压后的内容：文本（是 JSON 时标出来），否则依次尝试 MessagePack、Protobuf，都不是时显示十六进制。
fn render(mut steps: Vec<&'static str>, data: &[u8]) -> Decoded {
    if looks_text(data) {
        let json = serde_json::from_slice::<serde::de::IgnoredAny>(data).is_ok();
        steps.push(if json { "json" } else { "text" });
        let mut o = Out::default();
        o.push(std::str::from_utf8(data).unwrap_or_default());
        return o.finish(steps, data.len());
    }
    if let Ok(o) = msgpack(data) {
        steps.push("msgpack");
        return o.finish(steps, data.len());
    }
    if let Ok(o) = protobuf(data) {
        steps.push("protobuf");
        return o.finish(steps, data.len());
    }
    steps.push("hex");
    let shown = &data[..data.len().min(MAX_HEX)];
    let mut text = String::with_capacity(shown.len() * 2);
    for b in shown {
        let _ = write!(text, "{b:02x}");
    }
    Decoded {
        steps,
        text,
        len: data.len(),
        truncated: shown.len() < data.len(),
    }
}

/// UTF-8 文本，除了换行和制表符外没有控制字符。
fn looks_text(data: &[u8]) -> bool {
    std::str::from_utf8(data).is_ok_and(|s| {
        !s.chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    })
}

/// 有长度上限的输出，超过时丢掉后面的内容。
#[derive(Default)]
struct Out {
    s: String,
    truncated: bool,
}

impl fmt::Write for Out {
    fn write_str(&mut self, t: &str) -> fmt::Result {
        if self.truncated {
            return Ok(());
        }
        if self.s.len() + t.len() > MAX_TEXT {
            let mut i = MAX_TEXT - self.s.len();
            while !t.is_char_boundary(i) {
                i -= 1;
            }
            self.s.push_str(&t[..i]);
            self.truncated = true;
        } else {
            self.s.push_str(t);
        }
        Ok(())
    }
}

impl Out {
    fn push(&mut self, t: &str) {
        let _ = self.write_str(t);
    }

    fn put(&mut self, args: fmt::Arguments<'_>) {
        let _ = self.write_fmt(args);
    }

    fn append(&mut self, o: Out) {
        self.push(&o.s);
        self.truncated |= o.truncated;
    }

    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.push("  ");
        }
    }

    /// UTF-8 时按 JSON 字符串写，否则不可打印的字节写成 \xHH。
    fn quote(&mut self, b: &[u8]) {
        match std::str::from_utf8(b) {
            Ok(s) => self.push(&serde_json::to_string(s).unwrap_or_default()),
            Err(_) => self.escaped(b),
        }
    }

    fn escaped(&mut self, b: &[u8]) {
        let mut s = String::with_capacity(b.len() + 2);
        s.push('"');
        for &c in b {
            match c {
                b'"' => s.push_str("\\\""),
                b'\\' => s.push_str("\\\\"),
                b'\n' => s.push_str("\\n"),
                b'\r' => s.push_str("\\r"),
                b'\t' => s.push_str("\\t"),
                0x20..=0x7e => s.push(c as char),
                _ => {
                    let _ = write!(s, "\\x{c:02x}");
                }
            }
        }
        s.push('"');
        self.push(&s);
    }

    fn finish(self, steps: Vec<&'static str>, len: usize) -> Decoded {
        Decoded {
            steps,
            text: self.s,
            len,
            truncated: self.truncated,
        }
    }
}

/// 字节读取，pos 和 end 是在整个值里的偏移，出错时用 pos 报告位置。
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader {
            data,
            pos: 0,
            end: data.len(),
        }
    }

    fn done(&self) -> bool {
        self.pos == self.end
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.end - self.pos < n {
            return None;
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }

    /// n 个字节的大端无符号整数（n 不超过 8）。
    fn be(&mut self, n: usize) -> Option<u64> {
        self.take(n)
            .map(|s| s.iter().fold(0, |a, &b| a << 8 | u64::from(b)))
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            if i == 9 && b > 1 {
                return None;
            }
            v |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
}

// ---------- MessagePack ----------

/// 整个值是一个 MessagePack 对象，写成缩进的类 JSON 文本：bin 写成 b"..."，扩展类型写成 ext(类型, b"...")，时间戳写成 timestamp("...")。
fn msgpack(data: &[u8]) -> Result<Out, usize> {
    let mut r = Reader::new(data);
    let mut o = Out::default();
    if mp_value(&mut r, &mut o, 0).is_none() || !r.done() {
        return Err(r.pos);
    }
    Ok(o)
}

fn mp_value(r: &mut Reader, o: &mut Out, depth: usize) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    let b = r.u8()?;
    match b {
        0x00..=0x7f => o.put(format_args!("{b}")),
        0x80..=0x8f => mp_map(r, o, u64::from(b & 0x0f), depth)?,
        0x90..=0x9f => mp_array(r, o, u64::from(b & 0x0f), depth)?,
        0xa0..=0xbf => o.quote(r.take(usize::from(b & 0x1f))?),
        0xc0 => o.push("null"),
        0xc1 => return None,
        0xc2 => o.push("false"),
        0xc3 => o.push("true"),
        0xc4..=0xc6 => {
            let n = r.be(1 << (b - 0xc4))? as usize;
            o.push("b");
            o.escaped(r.take(n)?);
        }
        0xc7..=0xc9 => {
            let n = r.be(1 << (b - 0xc7))? as usize;
            mp_ext(r, o, n)?;
        }
        0xca => o.put(format_args!("{:?}", f32::from_bits(r.be(4)? as u32))),
        0xcb => o.put(format_args!("{:?}", f64::from_bits(r.be(8)?))),
        0xcc..=0xcf => o.put(format_args!("{}", r.be(1 << (b - 0xcc))?)),
        0xd0 => o.put(format_args!("{}", r.be(1)? as u8 as i8)),
        0xd1 => o.put(format_args!("{}", r.be(2)? as u16 as i16)),
        0xd2 => o.put(format_args!("{}", r.be(4)? as u32 as i32)),
        0xd3 => o.put(format_args!("{}", r.be(8)? as i64)),
        0xd4..=0xd8 => mp_ext(r, o, 1 << (b - 0xd4))?,
        0xd9..=0xdb => {
            let n = r.be(1 << (b - 0xd9))? as usize;
            o.quote(r.take(n)?);
        }
        0xdc..=0xdf => {
            let n = r.be(if b & 1 == 0 { 2 } else { 4 })?;
            if b < 0xde {
                mp_array(r, o, n, depth)?;
            } else {
                mp_map(r, o, n, depth)?;
            }
        }
        0xe0..=0xff => o.put(format_args!("{}", b as i8)),
    }
    Some(())
}

fn mp_array(r: &mut Reader, o: &mut Out, n: u64, depth: usize) -> Option<()> {
    if n == 0 {
        o.push("[]");
        return Some(());
    }
    o.push("[\n");
    for i in 0..n {
        o.indent(depth + 1);
        mp_value(r, o, depth + 1)?;
        o.push(if i + 1 < n { ",\n" } else { "\n" });
    }
    o.indent(depth);
    o.push("]");
    Some(())
}

fn mp_map(r: &mut Reader, o: &mut Out, n: u64, depth: usize) -> Option<()> {
    if n == 0 {
        o.push("{}");
        return Some(());
    }
    o.push("{\n");
    for i in 0..n {
        o.indent(depth + 1);
        mp_value(r, o, depth + 1)?;
        o.push(": ");
        mp_value(r, o, depth + 1)?;
        o.push(if i + 1 < n { ",\n" } else { "\n" });
    }
    o.indent(depth);
    o.push("}");
    Some(())
}

fn mp_ext(r: &mut Reader, o: &mut Out, n: usize) -> Option<()> {
    let ty = r.u8()? as i8;
    let d = r.take(n)?;
    match timestamp(ty, d) {
        Some(t) => o.put(format_args!("timestamp(\"{t}\")")),
        None => {
            o.put(format_args!("ext({ty}, b"));
            o.escaped(d);
            o.push(")");
        }
    }
    Some(())
}

/// 类型 -1 是时间戳扩展：4、8、12 字节三种写法。
fn timestamp(ty: i8, d: &[u8]) -> Option<String> {
    if ty != -1 {
        return None;
    }
    let be = |s: &[u8]| s.iter().fold(0u64, |a, &b| a << 8 | u64::from(b));
    let (secs, nanos) = match d.len() {
        4 => (be(d) as i64, 0),
        8 => {
            let v = be(d);
            ((v & 0x3_ffff_ffff) as i64, (v >> 34) as u32)
        }
        12 => (be(&d[4..]) as i64, be(&d[..4]) as u32),
        _ => return None,
    };
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}

// ---------- Protobuf ----------

/// 没有 schema 的 Protobuf，写法与 `protoc --decode_raw` 相同：varint 写十进制，fixed32 / fixed64 写十六进制，
/// 长度前缀的字段是可读文本时写成字符串，能解析成消息时展开，否则写成转义的字节。
fn protobuf(data: &[u8]) -> Result<Out, usize> {
    if data.is_empty() {
        return Err(0);
    }
    let mut r = Reader::new(data);
    let mut o = Out::default();
    if pb_fields(&mut r, &mut o, 0, None).is_none() {
        return Err(r.pos);
    }
    if o.s.ends_with('\n') {
        o.s.pop();
    }
    Ok(o)
}

/// 读到结束；group 是所在的组的字段号，遇到对应的结束标记时返回。
fn pb_fields(r: &mut Reader, o: &mut Out, depth: usize, group: Option<u64>) -> Option<()> {
    loop {
        if r.done() {
            return group.is_none().then_some(());
        }
        let key = r.varint()?;
        let field = key >> 3;
        if field == 0 || field >= 1 << 29 {
            return None;
        }
        match key & 7 {
            0 => {
                let v = r.varint()?;
                o.indent(depth);
                o.put(format_args!("{field}: {v}\n"));
            }
            1 => {
                let v = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
                o.indent(depth);
                o.put(format_args!("{field}: 0x{v:016x}\n"));
            }
            5 => {
                let v = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
                o.indent(depth);
                o.put(format_args!("{field}: 0x{v:08x}\n"));
            }
            2 => {
                let len = usize::try_from(r.varint()?).ok()?;
                let start = r.pos;
                let b = r.take(len)?;
                o.indent(depth);
                if b.is_empty() || looks_text(b) {
                    o.put(format_args!("{field}: "));
                    o.quote(b);
                    o.push("\n");
                } else if let Some(nested) = pb_nested(r.data, start, len, depth + 1) {
                    o.put(format_args!("{field} {{\n"));
                    o.append(nested);
                    o.indent(depth);
                    o.push("}\n");
                } else {
                    o.put(format_args!("{field}: "));
                    o.escaped(b);
                    o.push("\n");
                }
            }
            3 => {
                if depth >= MAX_DEPTH {
                    return None;
                }
                o.indent(depth);
                o.put(format_args!("{field} {{\n"));
                pb_fields(r, o, depth + 1, Some(field))?;
                o.indent(depth);
                o.push("}\n");
            }
            4 => return (group == Some(field)).then_some(()),
            _ => return None,
        }
    }
}

/// 把一段字节试着解析成嵌套的消息，不是时返回 None。
fn pb_nested(data: &[u8], start: usize, len: usize, depth: usize) -> Option<Out> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut r = Reader {
        data,
        pos: start,
        end: start + len,
    };
    let mut o = Out::default();
    pb_fields(&mut r, &mut o, depth, None)?;
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::{GzEncoder, ZlibEncoder};
    use std::io::Write;

    fn gzip(b: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn inflate_text() {
        let d = decode(&gzip(br#"{"a":1}"#), Codec::Auto).unwrap();
        assert_eq!(d.steps, ["gzip", "json"]);
        assert_eq!(d.text, r#"{"a":1}"#);
        assert_eq!(d.len, 7);
        let d = decode(&zlib(b"hello"), Codec::Auto).unwrap();
        assert_eq!(d.steps, ["zlib", "text"]);
        assert_eq!(d.text, "hello");
        let d = decode(&zlib(&[0xff, 0x00, 0xfe]), Codec::Zlib).unwrap();
        assert_eq!(d.steps, ["zlib", "hex"]);
        assert_eq!(d.text, "ff00fe");
        assert!(matches!(
            decode(b"not gzip", Codec::Gzip),
            Err(DecodeError::Inflate("gzip", _))
        ));
    }

    #[test]
    fn inflate_nested() {
        // gzip 里面是 MessagePack 的 {"a": [1, -1]}
        let d = decode(&gzip(&[0x81, 0xa1, b'a', 0x92, 0x01, 0xff]), Codec::Auto).unwrap();
        assert_eq!(d.steps, ["gzip", "msgpack"]);
        assert_eq!(d.text, "{\n  \"a\": [\n    1,\n    -1\n  ]\n}");
    }

    #[test]
    fn msgpack_values() {
        let d = decode(
            &[0x93, 0xc0, 0xc3, 0xcb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0],
            Codec::Msgpack,
        )
        .unwrap();
        assert_eq!(d.text, "[\n  null,\n  true,\n  1.5\n]");
        assert_eq!(
            decode(&[0xc4, 0x02, b'a', 0x00], Codec::Msgpack)
                .unwrap()
                .text,
            r#"b"a\x00""#
        );
        assert_eq!(
            decode(
                &[0xd3, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe],
                Codec::Msgpack
            )
            .unwrap()
            .text,
            "-2"
        );
        assert_eq!(
            decode(&[0xd6, 0xff, 0, 0, 0, 0], Codec::Msgpack)
                .unwrap()
                .text,
            "timestamp(\"1970-01-01T00:00:00Z\")"
        );
        assert_eq!(
            decode(&[0xd4, 0x05, 0x41], Codec::Msgpack).unwrap().text,
            "ext(5, b\"A\")"
        );
        assert_eq!(decode(&[0x80], Codec::Msgpack).unwrap().text, "{}");
        // 数组声明了两个元素只有一个；后面多出字节
        assert_eq!(
            decode(&[0x92, 0x01], Codec::Msgpack),
            Err(DecodeError::Msgpack(2))
        );
        assert_eq!(
            decode(&[0x01, 0x02], Codec::Msgpack),
            Err(DecodeError::Msgpack(1))
        );
    }

    #[test]
    fn protobuf_fields() {
        // 1: 150, 2: "testing", 3 { 1: 1 }, 4: 0x3ff8000000000000
        let mut b = vec![0x08, 0x96, 0x01, 0x12, 0x07];
        b.extend_from_slice(b"testing");
        b.extend_from_slice(&[0x1a, 0x02, 0x08, 0x01, 0x21]);
        b.extend_from_slice(&1.5f64.to_le_bytes());
        let d = decode(&b, Codec::Protobuf).unwrap();
        assert_eq!(
            d.text,
            "1: 150\n2: \"testing\"\n3 {\n  1: 1\n}\n4: 0x3ff8000000000000"
        );
        let d = decode(&b, Codec::Auto).unwrap();
        assert_eq!(d.steps, ["protobuf"]);
        // 组
        assert_eq!(
            decode(&[0x0b, 0x10, 0x05, 0x0c], Codec::Protobuf)
                .unwrap()
                .text,
            "1 {\n  2: 5\n}"
        );
        // 不能解析成消息的二进制
        assert_eq!(
            decode(&[0x0a, 0x02, 0xff, 0xff], Codec::Protobuf)
                .unwrap()
                .text,
            r#"1: "\xff\xff""#
        );
        assert_eq!(
            decode(&[0x08], Codec::Protobuf),
            Err(DecodeError::Protobuf(1))
        );
        assert_eq!(
            decode(&[0x07], Codec::Protobuf),
            Err(DecodeError::Protobuf(1))
        );
    }

    #[test]
    fn auto_unknown() {
        assert_eq!(
            decode(b"plain text", Codec::Auto),
            Err(DecodeError::Unknown)
        );
        assert_eq!(
            decode(&[0xc1, 0xc1], Codec::Auto),
            Err(DecodeError::Unknown)
        );
    }

    #[test]
    fn too_large() {
        let big = vec![0u8; MAX_INFLATED + 1];
        assert_eq!(decode(&gzip(&big), Codec::Gzip), Err(DecodeError::TooLarge));
    }
}
