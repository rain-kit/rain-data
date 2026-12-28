//! 跨数据库类型映射：把源列的类型映射到目标数据库最接近的类型。
//! 规则按“不丢数据优先”：放不下的取更大的类型，丢精度、丢时区、丢约束的标为不精确，界面上标出让用户确认。
//! 同类型数据库之间不做映射，原样使用。

use serde::Serialize;

use crate::core::db::{Cell, DbKind, hex_upper};

/// 写入目标前对值做的转换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Conv {
    #[default]
    None,
    /// PostgreSQL 的 t / f 写成 1 / 0。
    BoolToInt,
    /// MySQL BIT 读出的是二进制，按大端整数写成数字。
    BinToInt,
    /// PostgreSQL 的 bytea 以 \x 开头的文本读出，转成二进制。
    PgBytea,
    /// 去掉 PostgreSQL 带时区的时间末尾的时区（读取时会话时区设为 UTC）。
    StripTz,
    /// Oracle、达梦带时区的时间换算成 UTC，去掉时区。
    ToUtc,
    /// PostgreSQL 的时区 `+00` 写成 Oracle、达梦认识的 ` +00:00`。
    OracleTz,
    /// 达梦的间隔（`INTERVAL '1 2:3' DAY(9) TO MINUTE`）写成 PostgreSQL 认识的 `1 day 2 hour 3 minute`。
    DmInterval,
}

impl Conv {
    pub fn apply(self, c: Cell) -> Cell {
        match (self, c) {
            (Conv::BoolToInt, Cell::Text(t)) => Cell::Text(
                match t.as_str() {
                    "t" | "true" | "TRUE" => "1",
                    "f" | "false" | "FALSE" => "0",
                    _ => return Cell::Text(t),
                }
                .into(),
            ),
            (Conv::BinToInt, Cell::Bin { hex, len }) if len <= 8 => Cell::Text(
                u64::from_str_radix(if hex.is_empty() { "0" } else { &hex }, 16)
                    .unwrap_or(0)
                    .to_string(),
            ),
            (Conv::PgBytea, Cell::Text(t)) => {
                match t.strip_prefix("\\x").and_then(crate::core::db::parse_hex) {
                    Some(b) => Cell::Bin {
                        hex: hex_upper(&b),
                        len: b.len(),
                    },
                    None => Cell::Text(t),
                }
            }
            (Conv::StripTz, Cell::Text(t)) => Cell::Text(strip_tz(&t).to_string()),
            (Conv::ToUtc, Cell::Text(t)) => Cell::Text(to_utc(&t)),
            (Conv::DmInterval, Cell::Text(t)) => Cell::Text(dm_interval(&t).unwrap_or(t)),
            (Conv::OracleTz, Cell::Text(t)) => {
                let time = strip_tz(&t);
                let zone = &t[time.len()..];
                Cell::Text(match zone.len() {
                    0 => t,
                    3 => format!("{time} {zone}:00"),
                    _ => format!("{time} {zone}"),
                })
            }
            (_, c) => c,
        }
    }
}

/// `2024-01-02 03:04:05.6+00`、`03:04:05+05:30` 去掉末尾的时区。
fn strip_tz(s: &str) -> &str {
    let b = s.as_bytes();
    // 时区在最后一个 + 或 -（日期里的 - 在前 10 个字符内）之后，只有数字和冒号。
    match s.rfind(['+', '-']) {
        Some(i)
            if i >= 8
                && b[i + 1..].iter().all(|c| c.is_ascii_digit() || *c == b':')
                && i + 1 < b.len() =>
        {
            &s[..i]
        }
        _ => s,
    }
}

/// 达梦的间隔写成“数字 单位”，认不出的返回 None。
fn dm_interval(s: &str) -> Option<String> {
    const UNITS: [&str; 6] = ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"];
    let rest = s.trim().strip_prefix("INTERVAL")?.trim_start();
    let (outer, rest) = rest.split_once('\'')?;
    let (value, unit) = rest.split_once('\'')?;
    let (inner, value) = match value.trim().strip_prefix('-') {
        Some(v) => ("-", v),
        None => ("", value.trim()),
    };
    let sign = if (outer.trim() == "-") != (inner == "-") {
        "-"
    } else {
        ""
    };
    let first: String = unit
        .trim_start()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    let at = UNITS.iter().position(|u| *u == first)?;
    let parts: Vec<String> = value
        .split([' ', '-', ':'])
        .filter(|p| !p.is_empty())
        .enumerate()
        .map(|(i, p)| {
            let unit = UNITS.get(at + i)?.to_ascii_lowercase();
            p.parse::<f64>().ok()?;
            Some(format!("{sign}{p} {unit}"))
        })
        .collect::<Option<_>>()?;
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// `2024-01-02 03:04:05.6 +08:00`、`03:04:05.6 +08:00` 换算成 UTC，不带时区；认不出的原样返回。
fn to_utc(s: &str) -> String {
    // 只有时间时借一天来换算，日期再去掉。
    if s.trim().as_bytes().get(2) == Some(&b':') {
        let full = format!("2000-01-02 {}", s.trim());
        let t = to_utc(&full);
        return if t == full {
            s.to_string()
        } else {
            t[11..].to_string()
        };
    }
    let digits = s
        .split_once('.')
        .map_or(0, |(_, f)| f.bytes().take_while(u8::is_ascii_digit).count());
    match chrono::DateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S%.f %:z") {
        Ok(t) => {
            let t = t.naive_utc();
            let mut out = t.format("%Y-%m-%d %H:%M:%S").to_string();
            if digits > 0 {
                let nanos = format!("{:09}", chrono::Timelike::nanosecond(&t));
                out.push('.');
                out.push_str(&nanos[..digits.min(9)]);
            }
            out
        }
        Err(_) => s.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mapped {
    pub data_type: String,
    /// 能精确对应：值和约束都不会丢。
    pub exact: bool,
    #[serde(skip)]
    pub conv: Conv,
}

/// 类型的通用分类，各数据库先读成它，再按目标数据库写出。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cat {
    Bool,
    /// 字节数（1、2、3、4、8）和是否无符号。
    Int(u8, bool),
    Decimal(Option<(u32, u32)>),
    Float4,
    Float8,
    Char(u32),
    Varchar(Option<u32>),
    Text,
    Binary(u32, bool),
    Blob,
    Date,
    /// 是否带时区、小数秒位数。
    Time(bool, Option<u32>),
    /// 是否带时区、小数秒位数。
    Timestamp(bool, Option<u32>),
    Year,
    Json,
    Uuid,
    Enum(Vec<String>),
    Set(Vec<String>),
    Interval,
    /// 无法分类，按文本保存，原样带上源类型。
    Other,
}

/// 解析后的类型名：base 是去掉参数和修饰的小写名称。
struct Ty {
    base: String,
    args: Vec<String>,
    unsigned: bool,
    tz: bool,
    array: bool,
}

fn parse(ty: &str) -> Ty {
    let lower = ty.trim().to_lowercase();
    let mut array = false;
    let mut s = lower.as_str();
    while let Some(r) = s.strip_suffix("[]") {
        array = true;
        s = r.trim_end();
    }
    let (head, args, tail) = match s.find('(') {
        Some(i) => {
            let close = matching_paren(s, i).unwrap_or(s.len());
            let inner = &s[i + 1..close.min(s.len())];
            (&s[..i], split_args(inner), s.get(close + 1..).unwrap_or(""))
        }
        None => (s, Vec::new(), ""),
    };
    let words = format!("{head} {tail}");
    let tz = words.contains("with time zone") && !words.contains("without time zone");
    let words = words
        .replace("without time zone", " ")
        .replace("with time zone", " ")
        .replace("zerofill", " ");
    let unsigned = words.split_whitespace().any(|w| w == "unsigned");
    let base = words
        .split_whitespace()
        .filter(|w| *w != "unsigned" && *w != "signed")
        .collect::<Vec<_>>()
        .join(" ");
    Ty {
        base: base.trim_matches('"').to_string(),
        args,
        unsigned,
        tz,
        array,
    }
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut quote = false;
    for (i, c) in s[open..].char_indices() {
        match c {
            '\'' => quote = !quote,
            '(' if !quote => depth += 1,
            ')' if !quote => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 按顶层逗号拆分括号里的参数，引号里的逗号不算。
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = false;
    for c in s.chars() {
        match c {
            '\'' => {
                quote = !quote;
                cur.push(c);
            }
            ',' if !quote => out.push(std::mem::take(&mut cur).trim().to_string()),
            c => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

impl Ty {
    fn n(&self, i: usize) -> Option<u32> {
        // Oracle 的长度可以带单位：`20 CHAR`。
        self.args
            .get(i)
            .and_then(|a| a.split_whitespace().next()?.parse().ok())
    }

    fn decimal(&self) -> Option<(u32, u32)> {
        self.n(0).map(|p| (p, self.n(1).unwrap_or(0)))
    }

    /// ENUM / SET 的取值（去掉引号）。
    fn labels(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|a| a.trim().trim_matches('\'').replace("''", "'"))
            .collect()
    }
}

fn classify(kind: DbKind, ty: &str) -> (Cat, Conv) {
    let t = parse(ty);
    let b = t.base.as_str();
    if t.array {
        return (Cat::Other, Conv::None);
    }
    let cat = match kind {
        DbKind::Mysql => match b {
            "tinyint" if t.n(0) == Some(1) && !t.unsigned => Cat::Bool,
            "tinyint" => Cat::Int(1, t.unsigned),
            "smallint" => Cat::Int(2, t.unsigned),
            "mediumint" => Cat::Int(3, t.unsigned),
            "int" | "integer" => Cat::Int(4, t.unsigned),
            "bigint" => Cat::Int(8, t.unsigned),
            "decimal" | "numeric" | "dec" | "fixed" => {
                Cat::Decimal(Some(t.decimal().unwrap_or((10, 0))))
            }
            "float" if t.n(0).is_some_and(|p| p > 24) => Cat::Float8,
            "float" => Cat::Float4,
            "double" | "double precision" | "real" => Cat::Float8,
            "bit" if t.n(0).unwrap_or(1) == 1 => return (Cat::Bool, Conv::BinToInt),
            "bit" => return (Cat::Int(8, true), Conv::BinToInt),
            "char" => Cat::Char(t.n(0).unwrap_or(1)),
            "varchar" => Cat::Varchar(t.n(0)),
            "tinytext" | "text" | "mediumtext" | "longtext" => Cat::Text,
            "binary" => Cat::Binary(t.n(0).unwrap_or(1), true),
            "varbinary" => Cat::Binary(t.n(0).unwrap_or(255), false),
            "tinyblob" | "blob" | "mediumblob" | "longblob" => Cat::Blob,
            "date" => Cat::Date,
            "time" => Cat::Time(false, t.n(0)),
            "datetime" => Cat::Timestamp(false, t.n(0)),
            // TIMESTAMP 按 UTC 保存，读写时会话时区都是 UTC。
            "timestamp" => Cat::Timestamp(true, t.n(0)),
            "year" => Cat::Year,
            "json" => Cat::Json,
            "enum" => Cat::Enum(t.labels()),
            "set" => Cat::Set(t.labels()),
            _ => Cat::Other,
        },
        DbKind::Postgres => match b {
            "boolean" | "bool" => return (Cat::Bool, Conv::BoolToInt),
            "smallint" | "int2" | "smallserial" => Cat::Int(2, false),
            "integer" | "int" | "int4" | "serial" => Cat::Int(4, false),
            "bigint" | "int8" | "bigserial" => Cat::Int(8, false),
            "numeric" | "decimal" => Cat::Decimal(t.decimal()),
            "real" | "float4" => Cat::Float4,
            "double precision" | "float8" => Cat::Float8,
            "character" | "char" | "bpchar" => Cat::Char(t.n(0).unwrap_or(1)),
            "character varying" | "varchar" => Cat::Varchar(t.n(0)),
            "text" | "xml" | "citext" => Cat::Text,
            "bytea" => return (Cat::Blob, Conv::PgBytea),
            "date" => Cat::Date,
            // 不写位数时保留 6 位小数秒。
            "time" | "timetz" => Cat::Time(t.tz || b == "timetz", t.n(0).or(Some(6))),
            "timestamp" | "timestamptz" => {
                Cat::Timestamp(t.tz || b == "timestamptz", t.n(0).or(Some(6)))
            }
            "interval" => Cat::Interval,
            "json" | "jsonb" => Cat::Json,
            "uuid" => Cat::Uuid,
            "inet" | "cidr" => Cat::Varchar(Some(43)),
            "macaddr" => Cat::Varchar(Some(17)),
            "macaddr8" => Cat::Varchar(Some(23)),
            _ => Cat::Other,
        },
        DbKind::Oracle => match b {
            "number" | "decimal" | "numeric" | "dec" => match (t.n(0), t.args.get(1)) {
                (Some(p), scale) => match scale.map_or(Ok(0), |s| s.trim().parse::<i32>()) {
                    // 负的小数位数是整数末尾的零。
                    Ok(s) if s < 0 => Cat::Decimal(Some((p + s.unsigned_abs(), 0))),
                    Ok(0) if p == 1 => Cat::Int(1, false),
                    Ok(0) if p <= 4 => Cat::Int(2, false),
                    Ok(0) if p <= 9 => Cat::Int(4, false),
                    Ok(0) if p <= 18 => Cat::Int(8, false),
                    // 小数位数可以比总位数多。
                    Ok(s) => Cat::Decimal(Some((p.max(s.unsigned_abs()), s.unsigned_abs()))),
                    Err(_) => Cat::Decimal(None),
                },
                // `NUMBER(*,0)` 是 38 位整数。
                (None, Some(s)) if s.trim() == "0" => Cat::Decimal(Some((38, 0))),
                _ => Cat::Decimal(None),
            },
            "integer" | "int" | "smallint" => Cat::Decimal(Some((38, 0))),
            "float" | "real" | "double precision" => Cat::Decimal(None),
            "binary_float" => Cat::Float4,
            "binary_double" => Cat::Float8,
            "char" | "nchar" => Cat::Char(t.n(0).unwrap_or(1)),
            "varchar2" | "nvarchar2" | "varchar" => Cat::Varchar(t.n(0)),
            "clob" | "nclob" | "long" | "xmltype" => Cat::Text,
            "raw" => Cat::Binary(t.n(0).unwrap_or(2000), false),
            "blob" | "long raw" | "bfile" => Cat::Blob,
            // Oracle 的 DATE 带时间，精确到秒。
            "date" => Cat::Timestamp(false, Some(0)),
            "timestamp" => Cat::Timestamp(t.tz, t.n(0).or(Some(6))),
            "timestamp with local time zone" => Cat::Timestamp(false, t.n(0).or(Some(6))),
            "boolean" => return (Cat::Bool, Conv::BoolToInt),
            "json" => Cat::Json,
            "rowid" | "urowid" => Cat::Varchar(Some(4000)),
            b if b.starts_with("interval") => Cat::Interval,
            _ => Cat::Other,
        },
        DbKind::Dameng => match b {
            // 只有 0 和 1。
            "bit" => Cat::Bool,
            "tinyint" | "byte" => Cat::Int(1, false),
            "smallint" => Cat::Int(2, false),
            "int" | "integer" | "pls_integer" => Cat::Int(4, false),
            "bigint" => Cat::Int(8, false),
            "number" | "decimal" | "numeric" | "dec" => Cat::Decimal(t.decimal()),
            "real" => Cat::Float4,
            "float" | "double" | "double precision" => Cat::Float8,
            "char" | "character" | "nchar" => Cat::Char(t.n(0).unwrap_or(1)),
            "varchar" | "varchar2" | "nvarchar" | "nvarchar2" => Cat::Varchar(t.n(0)),
            "text" | "clob" | "longvarchar" | "long" | "xmltype" => Cat::Text,
            "binary" => Cat::Binary(t.n(0).unwrap_or(1), true),
            "varbinary" | "raw" => Cat::Binary(t.n(0).unwrap_or(8188), false),
            "blob" | "image" | "longvarbinary" | "bfile" => Cat::Blob,
            "date" => Cat::Date,
            "time" => Cat::Time(t.tz, t.n(0).or(Some(0))),
            "timestamp" | "datetime" => Cat::Timestamp(t.tz, t.n(0).or(Some(6))),
            "timestamp with local time zone" => Cat::Timestamp(false, t.n(0).or(Some(6))),
            "json" | "jsonb" => Cat::Json,
            b if b.starts_with("interval") => Cat::Interval,
            _ => Cat::Other,
        },
        DbKind::Mssql => {
            let max = t
                .args
                .first()
                .is_some_and(|a| a.eq_ignore_ascii_case("max"));
            match b {
                "bit" => Cat::Bool,
                // 0 到 255。
                "tinyint" => Cat::Int(1, true),
                "smallint" => Cat::Int(2, false),
                "int" | "integer" => Cat::Int(4, false),
                "bigint" => Cat::Int(8, false),
                "decimal" | "numeric" | "dec" => Cat::Decimal(Some(t.decimal().unwrap_or((18, 0)))),
                "money" => Cat::Decimal(Some((19, 4))),
                "smallmoney" => Cat::Decimal(Some((10, 4))),
                "real" => Cat::Float4,
                "float" if t.n(0).is_some_and(|p| p <= 24) => Cat::Float4,
                "float" | "double precision" => Cat::Float8,
                "char" | "nchar" | "character" => Cat::Char(t.n(0).unwrap_or(1)),
                "varchar" | "nvarchar" if max => Cat::Text,
                "varchar" | "nvarchar" => Cat::Varchar(Some(t.n(0).unwrap_or(1))),
                "sysname" => Cat::Varchar(Some(128)),
                "text" | "ntext" | "xml" => Cat::Text,
                "varbinary" if max => Cat::Blob,
                "binary" => Cat::Binary(t.n(0).unwrap_or(1), true),
                "varbinary" => Cat::Binary(t.n(0).unwrap_or(1), false),
                "rowversion" | "timestamp" => Cat::Binary(8, true),
                "image" => Cat::Blob,
                "date" => Cat::Date,
                "time" => Cat::Time(false, t.n(0).or(Some(7))),
                "smalldatetime" => Cat::Timestamp(false, Some(0)),
                "datetime" => Cat::Timestamp(false, Some(3)),
                "datetime2" => Cat::Timestamp(false, t.n(0).or(Some(7))),
                "datetimeoffset" => Cat::Timestamp(true, t.n(0).or(Some(7))),
                "uniqueidentifier" => Cat::Uuid,
                "json" => Cat::Json,
                _ => Cat::Other,
            }
        }
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => match b {
            "" => Cat::Other,
            "bool" | "boolean" => Cat::Bool,
            "tinyint" => Cat::Int(1, false),
            "smallint" | "int2" => Cat::Int(2, false),
            "mediumint" => Cat::Int(3, false),
            "int" => Cat::Int(4, false),
            "integer" | "bigint" | "int8" | "big int" | "unsigned big int" => Cat::Int(8, false),
            "char" | "character" | "nchar" | "native character" => Cat::Char(t.n(0).unwrap_or(1)),
            "varchar" | "nvarchar" | "varying character" | "character varying" => {
                Cat::Varchar(t.n(0))
            }
            "text" | "clob" => Cat::Text,
            "blob" => Cat::Blob,
            "real" | "double" | "double precision" | "float" => Cat::Float8,
            "numeric" | "decimal" => Cat::Decimal(t.decimal()),
            "date" => Cat::Date,
            "datetime" | "timestamp" => Cat::Timestamp(false, None),
            "time" => Cat::Time(false, None),
            "json" => Cat::Json,
            "uuid" => Cat::Uuid,
            // 其他写法按 SQLite 的类型亲和性规则。
            b if b.contains("int") => Cat::Int(8, false),
            b if b.contains("char") || b.contains("clob") || b.contains("text") => Cat::Text,
            b if b.contains("blob") => Cat::Blob,
            b if b.contains("real") || b.contains("floa") || b.contains("doub") => Cat::Float8,
            _ => Cat::Other,
        },
    };
    (cat, Conv::None)
}

/// 二进制类型（BINARY、VARBINARY、BLOB、BYTEA 等）。
pub fn is_bit(kind: DbKind, ty: &str) -> bool {
    kind == DbKind::Mysql
        && ty
            .trim_start()
            .get(..3)
            .is_some_and(|t| t.eq_ignore_ascii_case("bit"))
}

pub fn is_binary(kind: DbKind, ty: &str) -> bool {
    matches!(classify(kind, ty).0, Cat::Binary(..) | Cat::Blob)
}

fn render(to: DbKind, cat: &Cat) -> (String, bool) {
    let exact = |s: String| (s, true);
    let lossy = |s: String| (s, false);
    match to {
        DbKind::Mysql => match cat {
            Cat::Bool => exact("tinyint(1)".into()),
            Cat::Int(n, u) => {
                let base = match n {
                    1 => "tinyint",
                    2 => "smallint",
                    3 => "mediumint",
                    4 => "int",
                    _ => "bigint",
                };
                exact(if *u {
                    format!("{base} unsigned")
                } else {
                    base.into()
                })
            }
            Cat::Decimal(Some((p, s))) if *p <= 65 && *s <= 30 => {
                exact(format!("decimal({p},{s})"))
            }
            Cat::Decimal(_) => lossy("decimal(65,30)".into()),
            Cat::Float4 => exact("float".into()),
            Cat::Float8 => exact("double".into()),
            Cat::Char(n) if *n <= 255 => exact(format!("char({n})")),
            Cat::Char(n) | Cat::Varchar(Some(n)) if *n <= 16383 => exact(format!("varchar({n})")),
            Cat::Char(_) | Cat::Varchar(_) | Cat::Text => exact("longtext".into()),
            Cat::Binary(n, true) if *n <= 255 => exact(format!("binary({n})")),
            Cat::Binary(n, _) if *n <= 65535 => exact(format!("varbinary({n})")),
            Cat::Binary(..) | Cat::Blob => exact("longblob".into()),
            Cat::Date => exact("date".into()),
            Cat::Time(tz, p) => (with_precision("time", p.map(|p| p.min(6))), !tz),
            Cat::Timestamp(false, p) => exact(with_precision("datetime", p.map(|p| p.min(6)))),
            Cat::Timestamp(true, p) => lossy(with_precision("datetime", p.map(|p| p.min(6)))),
            Cat::Year => exact("year".into()),
            Cat::Json => exact("json".into()),
            Cat::Uuid => exact("char(36)".into()),
            Cat::Enum(l) => exact(format!("enum({})", quoted(l))),
            Cat::Set(l) => exact(format!("set({})", quoted(l))),
            Cat::Interval => lossy("varchar(64)".into()),
            Cat::Other => lossy("longtext".into()),
        },
        DbKind::Postgres => match cat {
            Cat::Bool => exact("boolean".into()),
            Cat::Int(n, u) => exact(
                match (n, u) {
                    (1 | 2, false) | (1, true) => "smallint",
                    (2 | 3, true) | (3 | 4, false) => "integer",
                    (4, true) | (8, false) => "bigint",
                    _ => "numeric(20)",
                }
                .into(),
            ),
            Cat::Decimal(Some((p, s))) if *p <= 1000 => exact(format!("numeric({p},{s})")),
            Cat::Decimal(_) => exact("numeric".into()),
            Cat::Float4 => exact("real".into()),
            Cat::Float8 => exact("double precision".into()),
            Cat::Char(n) => exact(format!("character({n})")),
            Cat::Varchar(Some(n)) => exact(format!("character varying({n})")),
            Cat::Varchar(None) | Cat::Text => exact("text".into()),
            Cat::Binary(..) | Cat::Blob => exact("bytea".into()),
            Cat::Date => exact("date".into()),
            Cat::Time(tz, p) => {
                let base = with_precision("time", *p);
                exact(if *tz {
                    format!("{base} with time zone")
                } else {
                    base
                })
            }
            Cat::Timestamp(tz, p) => {
                let base = with_precision("timestamp", *p);
                exact(if *tz {
                    format!("{base} with time zone")
                } else {
                    base
                })
            }
            Cat::Year => exact("smallint".into()),
            Cat::Json => exact("jsonb".into()),
            Cat::Uuid => exact("uuid".into()),
            Cat::Enum(l) => lossy(format!(
                "character varying({})",
                l.iter()
                    .map(|s| s.chars().count())
                    .max()
                    .unwrap_or(1)
                    .max(1)
            )),
            Cat::Set(_) => lossy("text".into()),
            Cat::Interval => exact("interval".into()),
            Cat::Other => lossy("text".into()),
        },
        DbKind::Oracle => match cat {
            // BOOLEAN 到 23ai 才有。
            Cat::Bool => exact("NUMBER(1)".into()),
            Cat::Int(n, u) => exact(
                match (n, u) {
                    (1, _) => "NUMBER(3)",
                    (2, _) => "NUMBER(5)",
                    (3, false) => "NUMBER(7)",
                    (3, true) => "NUMBER(8)",
                    (4, _) => "NUMBER(10)",
                    (_, false) => "NUMBER(19)",
                    (_, true) => "NUMBER(20)",
                }
                .into(),
            ),
            Cat::Decimal(Some((p, s))) if *p <= 38 => exact(format!("NUMBER({p},{s})")),
            // 最多 38 位有效数字。
            Cat::Decimal(_) => lossy("NUMBER".into()),
            Cat::Float4 => exact("BINARY_FLOAT".into()),
            Cat::Float8 => exact("BINARY_DOUBLE".into()),
            // 按字符计长度，最多 4000 字节：UTF-8 的一个字符最多 4 字节。
            Cat::Char(n) if *n <= 500 => exact(format!("CHAR({n} CHAR)")),
            Cat::Char(n) | Cat::Varchar(Some(n)) if *n <= 1000 => {
                exact(format!("VARCHAR2({n} CHAR)"))
            }
            Cat::Char(n) | Cat::Varchar(Some(n)) if *n <= 4000 => {
                lossy(format!("VARCHAR2({n} CHAR)"))
            }
            Cat::Char(_) | Cat::Varchar(_) | Cat::Text => exact("CLOB".into()),
            Cat::Binary(n, _) if (1..=2000).contains(n) => exact(format!("RAW({n})")),
            Cat::Binary(..) | Cat::Blob => exact("BLOB".into()),
            Cat::Date => exact("DATE".into()),
            Cat::Time(..) => lossy("VARCHAR2(32)".into()),
            Cat::Timestamp(tz, p) => {
                let base = format!("TIMESTAMP({})", p.unwrap_or(0));
                exact(if *tz {
                    format!("{base} WITH TIME ZONE")
                } else {
                    base
                })
            }
            Cat::Year => exact("NUMBER(4)".into()),
            // JSON 类型到 21c 才有。
            Cat::Json => exact("CLOB".into()),
            Cat::Uuid => exact("VARCHAR2(36)".into()),
            Cat::Enum(l) => lossy(format!(
                "VARCHAR2({} CHAR)",
                l.iter()
                    .map(|s| s.chars().count())
                    .max()
                    .unwrap_or(1)
                    .max(1)
            )),
            Cat::Set(_) => lossy("VARCHAR2(4000)".into()),
            Cat::Interval => lossy("VARCHAR2(64)".into()),
            Cat::Other => lossy("CLOB".into()),
        },
        DbKind::Dameng => match cat {
            Cat::Bool => exact("BIT".into()),
            Cat::Int(n, u) => exact(
                match (n, u) {
                    (1, false) => "TINYINT",
                    (1, true) | (2, false) => "SMALLINT",
                    (2, true) | (3, _) | (4, false) => "INT",
                    (4, true) | (8, false) => "BIGINT",
                    _ => "DECIMAL(20,0)",
                }
                .into(),
            ),
            Cat::Decimal(Some((p, s))) if *p <= 38 => exact(format!("DECIMAL({p},{s})")),
            // 最多 38 位有效数字。
            Cat::Decimal(_) => lossy("NUMBER".into()),
            Cat::Float4 => exact("REAL".into()),
            Cat::Float8 => exact("DOUBLE".into()),
            Cat::Char(n) if *n <= 255 => exact(format!("CHAR({n} CHAR)")),
            Cat::Char(n) | Cat::Varchar(Some(n)) if *n <= 2000 => {
                exact(format!("VARCHAR({n} CHAR)"))
            }
            Cat::Char(_) | Cat::Varchar(_) | Cat::Text => exact("CLOB".into()),
            Cat::Binary(n, true) if (1..=255).contains(n) => exact(format!("BINARY({n})")),
            Cat::Binary(n, _) if (1..=2000).contains(n) => exact(format!("VARBINARY({n})")),
            Cat::Binary(..) | Cat::Blob => exact("BLOB".into()),
            Cat::Date => exact("DATE".into()),
            Cat::Time(tz, p) => {
                let base = format!("TIME({})", p.unwrap_or(0).min(6));
                exact(if *tz {
                    format!("{base} WITH TIME ZONE")
                } else {
                    base
                })
            }
            Cat::Timestamp(tz, p) => {
                let base = format!("TIMESTAMP({})", p.unwrap_or(0).min(9));
                exact(if *tz {
                    format!("{base} WITH TIME ZONE")
                } else {
                    base
                })
            }
            Cat::Year => exact("SMALLINT".into()),
            Cat::Json => exact("JSON".into()),
            Cat::Uuid => exact("VARCHAR(36)".into()),
            Cat::Enum(l) => lossy(format!(
                "VARCHAR({} CHAR)",
                l.iter()
                    .map(|s| s.chars().count())
                    .max()
                    .unwrap_or(1)
                    .max(1)
            )),
            Cat::Set(_) => lossy("VARCHAR(1000 CHAR)".into()),
            Cat::Interval => lossy("VARCHAR(64)".into()),
            Cat::Other => lossy("CLOB".into()),
        },
        DbKind::Mssql => match cat {
            Cat::Bool => exact("bit".into()),
            Cat::Int(n, u) => exact(
                match (n, u) {
                    (1, true) => "tinyint",
                    (1 | 2, false) => "smallint",
                    (2, true) | (3, _) | (4, false) => "int",
                    (4, true) | (8, false) => "bigint",
                    _ => "decimal(20,0)",
                }
                .into(),
            ),
            Cat::Decimal(Some((p, s))) if *p <= 38 => exact(format!("decimal({p},{s})")),
            // 最多 38 位有效数字。
            Cat::Decimal(_) => lossy("decimal(38,10)".into()),
            Cat::Float4 => exact("real".into()),
            Cat::Float8 => exact("float".into()),
            Cat::Char(n) if (1..=4000).contains(n) => exact(format!("nchar({n})")),
            Cat::Varchar(Some(n)) if (1..=4000).contains(n) => exact(format!("nvarchar({n})")),
            Cat::Char(_) | Cat::Varchar(_) | Cat::Text => exact("nvarchar(max)".into()),
            Cat::Binary(n, true) if (1..=8000).contains(n) => exact(format!("binary({n})")),
            Cat::Binary(n, _) if (1..=8000).contains(n) => exact(format!("varbinary({n})")),
            Cat::Binary(..) | Cat::Blob => exact("varbinary(max)".into()),
            Cat::Date => exact("date".into()),
            Cat::Time(tz, p) => (format!("time({})", p.unwrap_or(7).min(7)), !tz),
            Cat::Timestamp(tz, p) => {
                let base = if *tz { "datetimeoffset" } else { "datetime2" };
                let p = p.unwrap_or(7);
                (format!("{base}({})", p.min(7)), p <= 7)
            }
            Cat::Year => exact("smallint".into()),
            Cat::Json => exact("nvarchar(max)".into()),
            Cat::Uuid => exact("uniqueidentifier".into()),
            Cat::Enum(l) => lossy(format!(
                "nvarchar({})",
                l.iter()
                    .map(|s| s.encode_utf16().count())
                    .max()
                    .unwrap_or(1)
                    .max(1)
            )),
            Cat::Set(_) => lossy("nvarchar(4000)".into()),
            Cat::Interval => lossy("nvarchar(64)".into()),
            Cat::Other => lossy("nvarchar(max)".into()),
        },
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => match cat {
            Cat::Bool => exact("BOOLEAN".into()),
            Cat::Int(8, true) => lossy("INTEGER".into()),
            Cat::Int(..) | Cat::Year => exact("INTEGER".into()),
            // REAL 只有 15 位有效数字。
            Cat::Decimal(Some((p, s))) => (format!("NUMERIC({p},{s})"), *p <= 15),
            Cat::Decimal(None) => lossy("NUMERIC".into()),
            Cat::Float4 | Cat::Float8 => exact("REAL".into()),
            Cat::Char(n) => exact(format!("CHAR({n})")),
            Cat::Varchar(Some(n)) => exact(format!("VARCHAR({n})")),
            Cat::Varchar(None) | Cat::Text | Cat::Json | Cat::Uuid | Cat::Interval => {
                exact("TEXT".into())
            }
            Cat::Binary(..) | Cat::Blob => exact("BLOB".into()),
            Cat::Date => exact("DATE".into()),
            Cat::Time(tz, _) => ("TIME".into(), !tz),
            Cat::Timestamp(..) => exact("DATETIME".into()),
            Cat::Enum(_) | Cat::Set(_) | Cat::Other => lossy("TEXT".into()),
        },
    }
}

fn with_precision(base: &str, p: Option<u32>) -> String {
    match p {
        Some(p) => format!("{base}({p})"),
        None => base.into(),
    }
}

fn quoted(labels: &[String]) -> String {
    labels
        .iter()
        .map(|l| format!("'{}'", l.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",")
}

/// 源列类型在目标数据库里的类型。同类型数据库原样返回。
pub fn map_type(from: DbKind, to: DbKind, ty: &str) -> Mapped {
    if from == to {
        return Mapped {
            data_type: ty.to_string(),
            exact: true,
            conv: Conv::None,
        };
    }
    let (cat, conv) = classify(from, ty);
    let (data_type, exact) = match (&cat, to) {
        // MySQL、SQLite 的布尔列可能存着 0 和 1 以外的整数，达梦和 SQL Server 的 BIT 会悄悄改成 1。
        (Cat::Bool, DbKind::Mssql) if matches!(from, DbKind::Mysql | DbKind::Sqlite) => {
            ("smallint".into(), true)
        }
        (Cat::Bool, DbKind::Dameng) if matches!(from, DbKind::Mysql | DbKind::Sqlite) => {
            ("TINYINT".into(), true)
        }
        _ => render(to, &cat),
    };
    // 有转换的值只在目标不是同样的表示时才需要转换。
    let conv = match (conv, &cat, to) {
        (Conv::BoolToInt, _, DbKind::Postgres) => Conv::None,
        (
            Conv::None,
            Cat::Time(true, _) | Cat::Timestamp(true, _),
            DbKind::Oracle | DbKind::Dameng,
        ) if from == DbKind::Postgres => Conv::OracleTz,
        // SQL Server 的 time 没有时区，datetimeoffset 要写成 +00:00。
        (Conv::None, Cat::Time(true, _), DbKind::Mssql) if from == DbKind::Postgres => {
            Conv::StripTz
        }
        (Conv::None, Cat::Time(true, _), DbKind::Mssql) => Conv::ToUtc,
        (Conv::None, Cat::Timestamp(true, _), DbKind::Mssql) if from == DbKind::Postgres => {
            Conv::OracleTz
        }
        (Conv::None, Cat::Timestamp(true, _), DbKind::Mysql | DbKind::Sqlite)
            if from == DbKind::Mssql =>
        {
            Conv::ToUtc
        }
        (Conv::None, Cat::Interval, DbKind::Postgres) if from == DbKind::Dameng => Conv::DmInterval,
        (
            Conv::None,
            Cat::Time(true, _) | Cat::Timestamp(true, _),
            DbKind::Mysql | DbKind::Sqlite,
        ) if from == DbKind::Dameng => Conv::ToUtc,
        (Conv::None, Cat::Timestamp(true, _), DbKind::Mysql | DbKind::Sqlite)
            if from == DbKind::Oracle =>
        {
            Conv::ToUtc
        }
        (Conv::None, Cat::Time(true, _) | Cat::Timestamp(true, _), DbKind::Mysql)
            if from == DbKind::Postgres =>
        {
            Conv::StripTz
        }
        (c, ..) => c,
    };
    Mapped {
        data_type,
        exact,
        conv,
    }
}

/// 写入目标时值需要的转换：用户手工指定了目标类型时也要按源类型转换。
pub fn value_conv(from: DbKind, to: DbKind, source_type: &str) -> Conv {
    map_type(from, to, source_type).conv
}

/// 类型属于哪一类，供默认值转换和自增列判断使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Bool,
    Integer,
    Numeric,
    Text,
    Binary,
    DateTime,
    Other,
}

/// 目标数据库里一个类型的大类。
pub fn family(kind: DbKind, ty: &str) -> Family {
    match classify(kind, ty).0 {
        Cat::Bool => Family::Bool,
        Cat::Int(..) | Cat::Year => Family::Integer,
        Cat::Decimal(_) | Cat::Float4 | Cat::Float8 => Family::Numeric,
        Cat::Char(_)
        | Cat::Varchar(_)
        | Cat::Text
        | Cat::Enum(_)
        | Cat::Set(_)
        | Cat::Uuid
        | Cat::Json => Family::Text,
        Cat::Binary(..) | Cat::Blob => Family::Binary,
        Cat::Date | Cat::Time(..) | Cat::Timestamp(..) => Family::DateTime,
        Cat::Interval | Cat::Other => Family::Other,
    }
}

/// MySQL 里不能整列建索引的类型（TEXT、BLOB 及其变体、JSON）。
pub fn mysql_unindexable(ty: &str) -> bool {
    let b = parse(ty).base;
    matches!(
        b.as_str(),
        "tinytext"
            | "text"
            | "mediumtext"
            | "longtext"
            | "tinyblob"
            | "blob"
            | "mediumblob"
            | "longblob"
            | "json"
    )
}

/// 类型名的小数秒位数，例如 `datetime(3)` 是 3。
pub fn precision(ty: &str) -> Option<u32> {
    parse(ty).n(0)
}

/// 去掉参数和修饰的小写类型名，例如 `decimal(10,2) unsigned` 是 `decimal`。
pub fn base_name(ty: &str) -> String {
    parse(ty).base
}

#[cfg(test)]
mod tests {
    use super::*;
    use DbKind::*;

    fn m(from: DbKind, to: DbKind, ty: &str) -> (String, bool) {
        let r = map_type(from, to, ty);
        (r.data_type, r.exact)
    }

    #[test]
    fn mssql() {
        let to = |from, ty: &str| m(from, Mssql, ty);
        assert_eq!(to(Mysql, "tinyint(1)"), ("smallint".into(), true));
        assert_eq!(to(Mysql, "int unsigned"), ("bigint".into(), true));
        assert_eq!(to(Mysql, "longtext"), ("nvarchar(max)".into(), true));
        assert_eq!(to(Postgres, "boolean"), ("bit".into(), true));
        assert_eq!(to(Postgres, "numeric"), ("decimal(38,10)".into(), false));
        assert_eq!(
            value_conv(Postgres, Mssql, "timestamp with time zone"),
            Conv::OracleTz
        );
        let from = |ty: &str| m(Mssql, Postgres, ty);
        assert_eq!(from("tinyint"), ("smallint".into(), true));
        assert_eq!(from("nvarchar(max)"), ("text".into(), true));
        assert_eq!(from("money"), ("numeric(19,4)".into(), true));
        assert_eq!(from("uniqueidentifier"), ("uuid".into(), true));
        assert_eq!(from("rowversion"), ("bytea".into(), true));
        assert_eq!(value_conv(Mssql, Mysql, "datetimeoffset(7)"), Conv::ToUtc);
    }

    #[test]
    fn oracle() {
        let to = |ty: &str| m(Mysql, Oracle, ty);
        assert_eq!(to("tinyint(1)"), ("NUMBER(1)".into(), true));
        assert_eq!(to("bigint unsigned"), ("NUMBER(20)".into(), true));
        assert_eq!(to("decimal(40,2)"), ("NUMBER".into(), false));
        assert_eq!(to("varchar(255)"), ("VARCHAR2(255 CHAR)".into(), true));
        assert_eq!(to("varchar(2000)"), ("VARCHAR2(2000 CHAR)".into(), false));
        assert_eq!(to("longtext"), ("CLOB".into(), true));
        assert_eq!(to("datetime"), ("TIMESTAMP(0)".into(), true));
        assert_eq!(
            m(Postgres, Oracle, "timestamp with time zone"),
            ("TIMESTAMP(6) WITH TIME ZONE".into(), true)
        );
        let from = |ty: &str| m(Oracle, Postgres, ty);
        assert_eq!(from("NUMBER(9)"), ("integer".into(), true));
        assert_eq!(from("NUMBER(10)"), ("bigint".into(), true));
        assert_eq!(from("NUMBER(10,2)"), ("numeric(10,2)".into(), true));
        assert_eq!(from("NUMBER(5,-2)"), ("numeric(7,0)".into(), true));
        assert_eq!(from("NUMBER"), ("numeric".into(), true));
        assert_eq!(
            from("VARCHAR2(20 CHAR)"),
            ("character varying(20)".into(), true)
        );
        assert_eq!(from("DATE"), ("timestamp(0)".into(), true));
        assert_eq!(
            from("TIMESTAMP(6) WITH TIME ZONE"),
            ("timestamp(6) with time zone".into(), true)
        );
        assert_eq!(
            from("TIMESTAMP(6) WITH LOCAL TIME ZONE"),
            ("timestamp(6)".into(), true)
        );
        assert_eq!(
            from("INTERVAL DAY(2) TO SECOND(6)"),
            ("interval".into(), true)
        );
        let text = |c: Conv, s: &str| match c.apply(Cell::Text(s.into())) {
            Cell::Text(t) => t,
            c => format!("{c:?}"),
        };
        assert_eq!(
            text(Conv::OracleTz, "2024-01-02 03:04:05.6+00"),
            "2024-01-02 03:04:05.6 +00:00"
        );
        assert_eq!(
            text(Conv::ToUtc, "2024-01-02 03:04:05.600000 +08:00"),
            "2024-01-01 19:04:05.600000"
        );
        assert_eq!(text(Conv::BoolToInt, "TRUE"), "1");
    }

    #[test]
    fn dameng() {
        let text = |c: Conv, s: &str| match c.apply(Cell::Text(s.into())) {
            Cell::Text(t) => t,
            c => format!("{c:?}"),
        };
        assert_eq!(m(Mysql, Dameng, "tinyint(1)"), ("TINYINT".into(), true));
        assert_eq!(m(Postgres, Dameng, "boolean"), ("BIT".into(), true));
        assert_eq!(m(Dameng, Mysql, "BIT"), ("tinyint(1)".into(), true));
        let r = map_type(Postgres, Dameng, "timestamp with time zone");
        assert_eq!(r.conv, Conv::OracleTz);
        let r = map_type(Dameng, Mysql, "TIME(6) WITH TIME ZONE");
        assert_eq!(text(r.conv, "03:04:05.600000 +08:00"), "19:04:05.600000");
        let r = map_type(Dameng, Postgres, "INTERVAL DAY(9) TO SECOND(6)");
        assert_eq!(
            text(r.conv, "INTERVAL -'1 2:3:4.500000' DAY(9) TO SECOND(6)"),
            "-1 day -2 hour -3 minute -4.500000 second"
        );
        assert_eq!(
            text(Conv::DmInterval, "INTERVAL '1-2' YEAR(9) TO MONTH"),
            "1 year 2 month"
        );
        assert_eq!(text(Conv::DmInterval, "INTERVAL '5' DAY(9)"), "5 day");
    }

    #[test]
    fn mysql_to_others() {
        assert_eq!(m(Mysql, Postgres, "tinyint(1)"), ("boolean".into(), true));
        assert_eq!(m(Mysql, Postgres, "int unsigned"), ("bigint".into(), true));
        assert_eq!(
            m(Mysql, Postgres, "bigint(20) unsigned zerofill"),
            ("numeric(20)".into(), true)
        );
        assert_eq!(
            m(Mysql, Postgres, "decimal(10,2)"),
            ("numeric(10,2)".into(), true)
        );
        assert_eq!(
            m(Mysql, Postgres, "varchar(50)"),
            ("character varying(50)".into(), true)
        );
        assert_eq!(m(Mysql, Postgres, "longblob"), ("bytea".into(), true));
        assert_eq!(
            m(Mysql, Postgres, "datetime(3)"),
            ("timestamp(3)".into(), true)
        );
        assert_eq!(
            m(Mysql, Postgres, "timestamp"),
            ("timestamp with time zone".into(), true)
        );
        assert_eq!(m(Mysql, Postgres, "json"), ("jsonb".into(), true));
        assert_eq!(
            m(Mysql, Postgres, "enum('a','bc','x,y')"),
            ("character varying(3)".into(), false)
        );
        assert_eq!(m(Mysql, Postgres, "geometry"), ("text".into(), false));
        assert_eq!(map_type(Mysql, Postgres, "bit(1)").conv, Conv::BinToInt);
        assert_eq!(m(Mysql, Sqlite, "int"), ("INTEGER".into(), true));
        assert_eq!(
            m(Mysql, Sqlite, "decimal(30,10)"),
            ("NUMERIC(30,10)".into(), false)
        );
        assert_eq!(
            m(Mysql, Sqlite, "varchar(20)"),
            ("VARCHAR(20)".into(), true)
        );
        assert_eq!(m(Mysql, Mysql, "weird type"), ("weird type".into(), true));
    }

    #[test]
    fn binary_types() {
        for (kind, ty) in [
            (Mysql, "varbinary(16)"),
            (Mysql, "LONGBLOB"),
            (Postgres, "bytea"),
            (Sqlite, "BLOB"),
            (Sqlite, "my_blob"),
        ] {
            assert!(is_binary(kind, ty), "{ty}");
        }
        for (kind, ty) in [
            (Mysql, "bit(8)"),
            (Mysql, "text"),
            (Postgres, "bytea[]"),
            (Sqlite, ""),
            (Sqlite, "TEXT"),
        ] {
            assert!(!is_binary(kind, ty), "{ty}");
        }
    }

    #[test]
    fn postgres_to_others() {
        assert_eq!(m(Postgres, Mysql, "boolean"), ("tinyint(1)".into(), true));
        assert_eq!(map_type(Postgres, Mysql, "boolean").conv, Conv::BoolToInt);
        assert_eq!(map_type(Postgres, Sqlite, "boolean").conv, Conv::BoolToInt);
        assert_eq!(
            m(Postgres, Mysql, "character varying(20)"),
            ("varchar(20)".into(), true)
        );
        assert_eq!(
            m(Postgres, Mysql, "character varying"),
            ("longtext".into(), true)
        );
        assert_eq!(m(Postgres, Mysql, "text"), ("longtext".into(), true));
        assert_eq!(
            m(Postgres, Mysql, "numeric"),
            ("decimal(65,30)".into(), false)
        );
        assert_eq!(
            m(Postgres, Mysql, "timestamp(3) without time zone"),
            ("datetime(3)".into(), true)
        );
        let tz = map_type(Postgres, Mysql, "timestamp with time zone");
        assert_eq!(
            (tz.data_type.as_str(), tz.exact, tz.conv),
            ("datetime(6)", false, Conv::StripTz)
        );
        assert_eq!(
            m(Postgres, Mysql, "time without time zone"),
            ("time(6)".into(), true)
        );
        assert_eq!(m(Mysql, Postgres, "time(3)"), ("time(3)".into(), true));
        assert_eq!(m(Postgres, Mysql, "uuid"), ("char(36)".into(), true));
        assert_eq!(m(Postgres, Mysql, "integer[]"), ("longtext".into(), false));
        assert_eq!(map_type(Postgres, Mysql, "bytea").conv, Conv::PgBytea);
        assert_eq!(
            m(Postgres, Sqlite, "double precision"),
            ("REAL".into(), true)
        );
        assert_eq!(m(Postgres, Sqlite, "jsonb"), ("TEXT".into(), true));
    }

    #[test]
    fn sqlite_to_others() {
        assert_eq!(m(Sqlite, Mysql, "INTEGER"), ("bigint".into(), true));
        assert_eq!(m(Sqlite, Postgres, "INT"), ("integer".into(), true));
        assert_eq!(
            m(Sqlite, Postgres, "NVARCHAR(100)"),
            ("character varying(100)".into(), true)
        );
        assert_eq!(m(Sqlite, Mysql, "TEXT"), ("longtext".into(), true));
        assert_eq!(m(Sqlite, Postgres, "BLOB"), ("bytea".into(), true));
        assert_eq!(m(Sqlite, Postgres, "DATETIME"), ("timestamp".into(), true));
        assert_eq!(m(Sqlite, Mysql, "BOOLEAN"), ("tinyint(1)".into(), true));
        assert_eq!(m(Sqlite, Postgres, "MONEY_ISH"), ("text".into(), false));
        assert_eq!(m(Sqlite, Postgres, ""), ("text".into(), false));
    }

    #[test]
    fn value_conversion() {
        assert_eq!(
            Conv::BoolToInt.apply(Cell::Text("t".into())),
            Cell::Text("1".into())
        );
        assert_eq!(
            Conv::BinToInt.apply(Cell::bin(&[1, 0])),
            Cell::Text("256".into())
        );
        assert_eq!(
            Conv::PgBytea.apply(Cell::Text("\\x00ff".into())),
            Cell::bin(&[0, 255])
        );
        assert_eq!(
            Conv::StripTz.apply(Cell::Text("2024-01-02 03:04:05.5+00".into())),
            Cell::Text("2024-01-02 03:04:05.5".into())
        );
        assert_eq!(
            Conv::StripTz.apply(Cell::Text("03:04:05+05:30".into())),
            Cell::Text("03:04:05".into())
        );
        assert_eq!(
            Conv::StripTz.apply(Cell::Text("2024-01-02".into())),
            Cell::Text("2024-01-02".into())
        );
        assert_eq!(Conv::StripTz.apply(Cell::Null), Cell::Null);
        assert!(mysql_unindexable("longtext"));
        assert!(!mysql_unindexable("varchar(10)"));
        assert_eq!(precision("datetime(3)"), Some(3));
    }
}
