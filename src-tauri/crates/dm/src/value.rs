//! 把一格数据转成文本或字节（规格 §11）。

use std::fmt::Write;

use bytes::Bytes;
use chrono::{Datelike, NaiveDate, TimeDelta, Timelike};

use crate::error::{Error, Result, invalid};
use crate::msg::Column;
use crate::types::*;
use crate::wire::{Encoding, Reader};

/// 一格的值。数字、日期、间隔都转成服务器显示的写法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Text(String),
    /// 二进制值，以及按服务器字符集解不出来的文本。只读了开头时 `len` 大于 `data` 的长度。
    Bytes {
        data: Bytes,
        len: usize,
    },
}

impl Value {
    pub(crate) fn bytes(data: Bytes) -> Value {
        let len = data.len();
        Value::Bytes { data, len }
    }

    pub(crate) fn text(data: Bytes, enc: Encoding) -> Value {
        match enc.decode(&data) {
            Some(s) => Value::Text(s),
            None => Value::bytes(data),
        }
    }
}

/// 大字段在服务器上的位置（规格 §11.3）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LobHead {
    pub is_clob: bool,
    pub blob_id: i64,
    pub group_id: i16,
    pub file_id: i16,
    pub page_no: i32,
    pub table_id: i32,
    pub col_id: i16,
    pub row_id: i64,
    pub ex_group_id: i16,
    pub ex_file_id: i16,
    pub ex_page_no: i32,
}

/// 解码的结果：大字段不在行里时，还要另外读取。
#[derive(Debug, PartialEq, Eq)]
pub enum Decoded {
    Value(Value),
    Lob(LobHead),
}

/// 解码要用到的会话状态。
#[derive(Debug, Clone, Copy)]
pub struct Context {
    pub enc: Encoding,
    /// 大字段用 43 字节的头。
    pub new_lob: bool,
    /// 会话时区减去数据库时区，单位分钟。
    pub tz_shift: i16,
}

impl Context {
    pub fn decode(&self, col: &Column, data: Bytes) -> Result<Decoded> {
        let text = match col.col_type {
            CHAR | VARCHAR | VARCHAR2 => return Ok(Decoded::Value(Value::text(data, self.enc))),
            BLOB | CLOB => return self.lob(col, data),
            BIT | BOOLEAN => u8::from(fixed::<1>(&data, 0)?[0] != 0).to_string(),
            TINYINT => i8::from_le_bytes(fixed(&data, 0)?).to_string(),
            SMALLINT => i16::from_le_bytes(fixed(&data, 0)?).to_string(),
            INT => i32::from_le_bytes(fixed(&data, 0)?).to_string(),
            BIGINT => i64::from_le_bytes(fixed(&data, 0)?).to_string(),
            REAL => f32::from_le_bytes(fixed(&data, 0)?).to_string(),
            DOUBLE => f64::from_le_bytes(fixed(&data, 0)?).to_string(),
            DECIMAL => decimal(&data, col.scale)?,
            DATE => date(fixed(&data, 0)?).to_string(),
            TIME | TIME_TZ => {
                let mut s = time(&fixed::<5>(&data, 0)?, false).text(col.scale);
                if data.len() >= 7 {
                    push_zone(&mut s, i16::from_le_bytes(fixed(&data, 5)?));
                }
                s
            }
            DATETIME | DATETIME_TZ | DATETIME2 | DATETIME2_TZ => self.datetime(col, &data)?,
            INTERVAL_YM | INTERVAL_DT => interval(&data, col.col_type == INTERVAL_YM)?,
            _ => return Ok(Decoded::Value(Value::bytes(data))),
        };
        Ok(Decoded::Value(Value::Text(text)))
    }

    fn datetime(&self, col: &Column, b: &[u8]) -> Result<String> {
        // 长度说明了有没有纳秒和时区。
        let (nano, zone) = match b.len() {
            8 => (false, false),
            9 => (true, false),
            10 => (false, true),
            11 => (true, true),
            n => return Err(invalid(format!("datetime of {n} bytes"))),
        };
        let (mut d, mut t) = (date(fixed(b, 0)?), time(&b[3..], nano));
        if col.local_tz && self.tz_shift != 0 {
            (d, t) = shift(d, t, self.tz_shift);
        }
        let mut s = format!("{d} {}", t.text(col.scale));
        if zone {
            push_zone(&mut s, i16::from_le_bytes(fixed(b, b.len() - 2)?));
        }
        Ok(s)
    }

    fn lob(&self, col: &Column, data: Bytes) -> Result<Decoded> {
        if col.object {
            return Ok(Decoded::Value(Value::Text(format!("[{}]", col.type_name))));
        }
        let mut r = Reader::new(data, 0);
        let in_row = r.u8()? == 1;
        let mut h = LobHead {
            is_clob: col.col_type == CLOB,
            table_id: col.lob_tab_id,
            col_id: col.lob_col_id,
            blob_id: r.i64()?,
            ..Default::default()
        };
        r.skip(4)?;
        if self.new_lob || !in_row {
            h.group_id = r.i16()?;
            h.file_id = r.i16()?;
            h.page_no = r.i32()?;
        }
        if self.new_lob {
            h.table_id = r.i32()?;
            h.col_id = r.i16()?;
            h.row_id = r.i64()?;
            h.ex_group_id = r.i16()?;
            h.ex_file_id = r.i16()?;
            h.ex_page_no = r.i32()?;
        }
        if !in_row {
            return Ok(Decoded::Lob(h));
        }
        let data = r.bytes(r.remaining())?;
        Ok(Decoded::Value(if h.is_clob {
            Value::text(data, self.enc)
        } else {
            Value::bytes(data)
        }))
    }
}

fn fixed<const N: usize>(b: &[u8], off: usize) -> Result<[u8; N]> {
    b.get(off..off + N)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| invalid(format!("value of {} bytes is too short", b.len())))
}

/// 定点数（规格 §11.2.1）：指数加百进制的数字。小数位不足列的标度时补零。
fn decimal(b: &[u8], scale: i32) -> Result<String> {
    let (&head, rest) = b
        .split_first()
        .ok_or_else(|| invalid("decimal without data"))?;
    let positive = head & 0x80 != 0;
    let exp = if positive {
        head as i32 - 193
    } else {
        62 - head as i32
    };
    let mut digits = String::new();
    for &x in rest {
        let d = if positive {
            x as i32 - 1
        } else {
            101 - x as i32
        };
        if !(0..=99).contains(&d) {
            break;
        }
        let _ = write!(digits, "{d:02}");
    }
    // 小数点在第几位数字之后。
    let point = (exp + 1) * 2;
    let (mut int, mut frac) = if head == 0x80 || digits.is_empty() {
        (String::new(), String::new())
    } else if point <= 0 {
        (
            String::new(),
            "0".repeat(point.unsigned_abs() as usize) + &digits,
        )
    } else if point as usize >= digits.len() {
        let zeros = "0".repeat(point as usize - digits.len());
        (digits + &zeros, String::new())
    } else {
        let frac = digits.split_off(point as usize);
        (digits, frac)
    };
    int = int.trim_start_matches('0').to_string();
    frac.truncate(frac.trim_end_matches('0').len());
    let zero = int.is_empty() && frac.is_empty();
    if int.is_empty() {
        int.push('0');
    }
    if (0..=38).contains(&scale) {
        while frac.len() < scale as usize {
            frac.push('0');
        }
    }
    let sign = if positive || zero { "" } else { "-" };
    Ok(if frac.is_empty() {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac}")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Date {
    year: i32,
    month: u8,
    day: u8,
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.year < 0 { "-" } else { "" };
        let year = self.year.unsigned_abs();
        write!(f, "{sign}{year:04}-{:02}-{:02}", self.month, self.day)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Time {
    hour: u8,
    minute: u8,
    second: u8,
    nanos: u32,
}

impl Time {
    /// 小数秒按列的精度显示；值比列的精度更细时全部显示。
    fn text(&self, scale: i32) -> String {
        let mut s = format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second);
        let frac = format!("{:09}", self.nanos);
        let used = frac.trim_end_matches('0').len();
        let n = used.max(scale.clamp(0, 9) as usize);
        if n > 0 {
            s.push('.');
            s.push_str(&frac[..n]);
        }
        s
    }
}

fn date(b: [u8; 3]) -> Date {
    let raw = u16::from_le_bytes([b[0], b[1] & 0x7f]) as i32;
    Date {
        year: if raw > 9999 { raw - 0x8000 } else { raw },
        month: (b[1] >> 7) | ((b[2] & 7) << 1),
        day: b[2] >> 3,
    }
}

/// b 至少 5 个字节，nano 时至少 6 个。
fn time(b: &[u8], nano: bool) -> Time {
    let low = (b[2] >> 1) as u32 | (b[3] as u32) << 7;
    Time {
        hour: b[0] & 0x1f,
        minute: (b[0] >> 5) | ((b[1] & 7) << 3),
        second: (b[1] >> 3) | ((b[2] & 1) << 5),
        nanos: if nano {
            low | (b[4] as u32) << 15 | ((b[5] & 0x7f) as u32) << 23
        } else {
            (low | ((b[4] & 0x1f) as u32) << 15) * 1000
        },
    }
}

/// 超出能表示的范围时保持原值。
fn shift(d: Date, t: Time, minutes: i16) -> (Date, Time) {
    NaiveDate::from_ymd_opt(d.year, d.month as u32, d.day as u32)
        .and_then(|x| x.and_hms_nano_opt(t.hour as u32, t.minute as u32, t.second as u32, t.nanos))
        .and_then(|x| x.checked_add_signed(TimeDelta::minutes(minutes as i64)))
        .map_or((d, t), |x| {
            (
                Date {
                    year: x.year(),
                    month: x.month() as u8,
                    day: x.day() as u8,
                },
                Time {
                    hour: x.hour() as u8,
                    minute: x.minute() as u8,
                    second: x.second() as u8,
                    nanos: x.nanosecond(),
                },
            )
        })
}

fn push_zone(s: &mut String, minutes: i16) {
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.unsigned_abs();
    let _ = write!(s, " {sign}{:02}:{:02}", m / 60, m % 60);
}

const UNITS: [&str; 6] = ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"];
/// 每种限定符的首尾字段（规格 §11.2.3）。
const QUALIFIERS: [(usize, usize); 13] = [
    (0, 0),
    (0, 1),
    (1, 1),
    (2, 2),
    (2, 3),
    (2, 4),
    (2, 5),
    (3, 3),
    (3, 4),
    (3, 5),
    (4, 4),
    (4, 5),
    (5, 5),
];

/// 写成可以直接用在语句里的字面量。
fn interval(b: &[u8], year_month: bool) -> Result<String> {
    let n = if year_month { 2 } else { 5 };
    let mut v = [0i32; 6];
    for (i, x) in v.iter_mut().enumerate().take(n + 1) {
        *x = i32::from_le_bytes(fixed(b, i * 4)?);
    }
    let scale = v[n] as u32;
    let (lead, digits) = ((scale >> 4) & 15, (scale & 15).min(6) as usize);
    let base = if year_month { 0 } else { 2 };
    let &(first, last) = QUALIFIERS
        .get(((scale >> 8) & 0xff) as usize)
        .filter(|q| (q.0 >= 2) != year_month)
        .ok_or_else(|| Error::Protocol(format!("interval qualifier {scale:#x}")))?;
    let negative = v[..n].iter().any(|x| *x < 0);
    let mut body = String::new();
    for unit in first..=last {
        if unit > first {
            body.push(match unit {
                1 => '-',
                3 => ' ',
                _ => ':',
            });
        }
        let _ = write!(body, "{}", v[unit - base].unsigned_abs());
        if unit == 5 && digits > 0 {
            let micros = format!("{:06}", v[4].unsigned_abs());
            let _ = write!(body, ".{}", &micros[..digits]);
        }
    }
    let sign = if negative { "-" } else { "" };
    let mut s = format!("INTERVAL {sign}'{body}' {}({lead}", UNITS[first]);
    if first == 5 {
        let _ = write!(s, ", {digits}");
    }
    s.push(')');
    if last > first {
        let _ = write!(s, " TO {}", UNITS[last]);
        if last == 5 {
            let _ = write!(s, "({digits})");
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTX: Context = Context {
        enc: Encoding::Utf8,
        new_lob: true,
        tz_shift: 0,
    };

    fn col(col_type: i32, scale: i32) -> Column {
        Column {
            col_type,
            scale,
            ..Default::default()
        }
    }

    fn show(ctx: Context, c: &Column, b: &[u8]) -> String {
        match ctx.decode(c, Bytes::copy_from_slice(b)).unwrap() {
            Decoded::Value(Value::Text(s)) => s,
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn numbers() {
        for (b, scale, s) in [
            (&[0x80][..], 0, "0"),
            (&[0x80], 2, "0.00"),
            (&[193, 2], 0, "1"),
            (&[194, 2], 0, "100"),
            (&[192, 51], -1, "0.5"),
            (&[192, 51], 2, "0.50"),
            (&[191, 2], 0, "0.0001"),
            (&[62, 100, 0x66], 0, "-1"),
            (&[194, 2, 24, 46], 0, "123.45"),
            (&[193, 13, 51], 129, "12.5"),
        ] {
            assert_eq!(show(CTX, &col(DECIMAL, scale), b), s, "{b:?}");
        }
        assert_eq!(show(CTX, &col(TINYINT, 0), &[0xff]), "-1");
        assert_eq!(show(CTX, &col(BIT, 0), &[1]), "1");
        assert_eq!(show(CTX, &col(REAL, 0), &0.1f32.to_le_bytes()), "0.1");
        assert_eq!(show(CTX, &col(DOUBLE, 0), &0.1f64.to_le_bytes()), "0.1");
    }

    #[test]
    fn dates() {
        // 2000-01-01
        assert_eq!(show(CTX, &col(DATE, 0), &[0xd0, 0x87, 0x08]), "2000-01-01");
        let year = (-4712i32 & 0x7fff) as u16;
        let b = [year as u8, (year >> 8) as u8 | 0x80, 0x08];
        assert_eq!(show(CTX, &col(DATE, 0), &b), "-4712-01-01");
        // 23:59:58.123456
        let frac = 123_456u32;
        let t = [
            23 | (59 & 7) << 5,
            (59 >> 3) | (58 & 0x1f) << 3,
            (58 >> 5) | ((frac & 0x7f) as u8) << 1,
            (frac >> 7) as u8,
            (frac >> 15) as u8,
        ];
        assert_eq!(show(CTX, &col(TIME, 6), &t), "23:59:58.123456");
        assert_eq!(show(CTX, &col(TIME, 0), &t), "23:59:58.123456");
        let mut b = vec![0xd0, 0x87, 0x08];
        b.extend_from_slice(&t);
        assert_eq!(
            show(CTX, &col(DATETIME, 6), &b),
            "2000-01-01 23:59:58.123456"
        );
        let local = Column {
            local_tz: true,
            ..col(DATETIME, 6)
        };
        let ctx = Context { tz_shift: 1, ..CTX };
        assert_eq!(show(ctx, &local, &b), "2000-01-02 00:00:58.123456");
        assert_eq!(
            show(ctx, &col(DATETIME, 6), &b),
            "2000-01-01 23:59:58.123456"
        );
        b.extend_from_slice(&(-210i16).to_le_bytes());
        assert_eq!(
            show(CTX, &col(DATETIME_TZ, 6), &b),
            "2000-01-01 23:59:58.123456 -03:30"
        );
        assert_eq!(show(CTX, &col(TIME, 3), &[1, 0, 0, 0, 0]), "01:00:00.000");
    }

    #[test]
    fn intervals() {
        let enc = |v: &[i32]| v.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
        for (v, s) in [
            (&[1, 2, 406][..], "INTERVAL '1-2' YEAR(9) TO MONTH"),
            (&[-100, -11, 0x136], "INTERVAL -'100-11' YEAR(3) TO MONTH"),
            (&[1, 0, 0x26], "INTERVAL '1' YEAR(2)"),
        ] {
            assert_eq!(show(CTX, &col(INTERVAL_YM, 0), &enc(v)), s);
        }
        for (v, s) in [
            (
                &[3, 4, 5, 6, 789_000, 1686][..],
                "INTERVAL '3 4:5:6.789000' DAY(9) TO SECOND(6)",
            ),
            (
                &[0, 0, 0, 0, -1, 0xc96],
                "INTERVAL -'0.000001' SECOND(9, 6)",
            ),
            (&[0, 5, 6, 0, 0, 0x826], "INTERVAL '5:6' HOUR(2) TO MINUTE"),
            (&[0, 0, 0, 6, 0, 0xc50], "INTERVAL '6' SECOND(5, 0)"),
        ] {
            assert_eq!(show(CTX, &col(INTERVAL_DT, 0), &enc(v)), s);
        }
        let bad = Bytes::from(enc(&[1, 2, 1686]));
        assert!(CTX.decode(&col(INTERVAL_YM, 0), bad).is_err());
    }

    #[test]
    fn text_and_lobs() {
        assert_eq!(show(CTX, &col(VARCHAR, 0), "héllo".as_bytes()), "héllo");
        let raw = Bytes::from_static(&[b'a', 0xff]);
        assert_eq!(
            CTX.decode(&col(VARCHAR, 0), raw.clone()).unwrap(),
            Decoded::Value(Value::bytes(raw))
        );
        let mut h = vec![1u8];
        h.extend_from_slice(&42i64.to_le_bytes());
        h.extend_from_slice(&[0; 34]);
        h.extend_from_slice(b"abc");
        assert_eq!(show(CTX, &col(CLOB, 0), &h), "abc");
        h[0] = 2;
        match CTX.decode(&col(BLOB, 0), h.into()).unwrap() {
            Decoded::Lob(l) => assert_eq!((l.blob_id, l.is_clob), (42, false)),
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn damaged_values_never_panic() {
        for t in 0..30 {
            for n in 0..50 {
                for fill in [0u8, 0x7f, 0xff] {
                    let _ = CTX.decode(&col(t, 6), vec![fill; n].into());
                }
            }
        }
    }
}
