//! 导入向导读取的源文件：CSV（可选编码和分隔符）、JSON（数组或每行一个对象）、Excel（xlsx、xls、ods）。
//! 所有值都转成文本，交给数据库按列类型转换；空单元格、JSON 的 null 为 NULL。

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use calamine::{Data, DataType, Reader as _};
use encoding_rs_io::DecodeReaderBytesBuilder;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;

use super::db::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    #[default]
    Csv,
    Json,
    Excel,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SourceOptions {
    pub format: Format,
    /// CSV 的编码，为空时按 UTF-8（有 BOM 时以 BOM 为准）。
    pub encoding: String,
    /// CSV 的分隔符，为空时用逗号。
    pub delimiter: String,
    /// CSV、Excel 的第一行是列名。
    pub header: bool,
    /// CSV 里 NULL 的写法，和它完全相同的值读成 NULL；为空时不处理。
    pub null_text: String,
    /// Excel 的工作表，为空时用第一个。
    pub sheet: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Csv(#[from] csv::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Excel(#[from] calamine::Error),
    #[error("{0}")]
    Other(String),
}

pub type Row = Vec<Option<String>>;

/// 接收读到的行。columns 是到目前为止的列名（JSON 遇到新的键时会增加）；
/// done/total 是进度（CSV、JSON 按字节，Excel 按行）。返回 false 停止读取。
pub trait RowSink {
    fn row(&mut self, columns: &[String], row: Row, done: u64, total: u64) -> bool;
}

/// 没有列名时的默认名称。
fn column_name(i: usize) -> String {
    format!("column_{}", i + 1)
}

fn fill_names(columns: &mut Vec<String>, n: usize) {
    while columns.len() < n {
        columns.push(column_name(columns.len()));
    }
}

/// 统计读过的字节数。
struct Counting<R> {
    inner: R,
    count: Arc<AtomicU64>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn open_counting(path: &Path) -> io::Result<(Counting<File>, Arc<AtomicU64>, u64)> {
    let f = File::open(path)?;
    let total = f.metadata()?.len();
    let count = Arc::new(AtomicU64::new(0));
    Ok((
        Counting {
            inner: f,
            count: count.clone(),
        },
        count,
        total,
    ))
}

/// 读取整个文件，每行交给 sink。
pub fn read(path: &Path, opts: &SourceOptions, sink: &mut dyn RowSink) -> Result<(), ReadError> {
    match opts.format {
        Format::Csv => read_csv(path, opts, sink),
        Format::Json => read_json(path, sink),
        Format::Excel => read_excel(path, opts, sink),
    }
}

fn read_csv(path: &Path, opts: &SourceOptions, sink: &mut dyn RowSink) -> Result<(), ReadError> {
    let (file, count, total) = open_counting(path)?;
    let encoding = encoding_rs::Encoding::for_label(opts.encoding.trim().as_bytes())
        .unwrap_or(encoding_rs::UTF_8);
    let decoded = DecodeReaderBytesBuilder::new()
        .encoding(Some(encoding))
        .build(file);
    let delimiter = match opts.delimiter.as_str() {
        "" => b',',
        "\\t" | "\t" => b'\t',
        d => *d.as_bytes().first().unwrap_or(&b','),
    };
    let mut r = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(BufReader::with_capacity(1 << 16, decoded));
    let mut columns: Vec<String> = Vec::new();
    let mut first = true;
    let mut rec = csv::StringRecord::new();
    while r.read_record(&mut rec)? {
        if first && opts.header {
            first = false;
            columns = rec
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let s = s.trim();
                    if s.is_empty() {
                        column_name(i)
                    } else {
                        s.to_string()
                    }
                })
                .collect();
            continue;
        }
        first = false;
        fill_names(&mut columns, rec.len());
        let null = |s: &str| !s.is_empty() && s == opts.null_text;
        let row: Row = rec
            .iter()
            .map(|s| (!null(s)).then(|| s.to_string()))
            .collect();
        if !sink.row(&columns, row, count.load(Ordering::Relaxed), total) {
            break;
        }
    }
    Ok(())
}

/// 保持键的顺序读取 JSON 对象，值保留原文（数字不经过浮点数转换）。
pub struct Ordered(pub Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, Box<RawValue>>()? {
                    out.push((k, v));
                }
                Ok(Ordered(out))
            }
        }
        d.deserialize_map(V)
    }
}

/// JSON 值转成文本：字符串去掉引号，true/false 为 1/0，对象和数组保留 JSON 原文。
fn json_text(v: &RawValue) -> Option<String> {
    let s = v.get().trim();
    match s.as_bytes().first() {
        Some(b'"') => serde_json::from_str::<String>(s).ok(),
        Some(b'n') if s == "null" => None,
        Some(b't') if s == "true" => Some("1".into()),
        Some(b'f') if s == "false" => Some("0".into()),
        _ => Some(s.to_string()),
    }
}

/// 一个 JSON 元素转成一行：对象按键对应列，数组按位置，其他值作为唯一的一列。
struct JsonRows<'a> {
    sink: &'a mut dyn RowSink,
    columns: Vec<String>,
}

impl JsonRows<'_> {
    fn push(&mut self, v: &RawValue, done: u64, total: u64) -> Result<bool, serde_json::Error> {
        let s = v.get().trim_start();
        let row: Row = match s.as_bytes().first() {
            Some(b'{') => {
                let obj: Ordered = serde_json::from_str(s)?;
                let mut row = vec![None; self.columns.len()];
                for (k, v) in obj.0 {
                    let i = match self.columns.iter().position(|c| *c == k) {
                        Some(i) => i,
                        None => {
                            self.columns.push(k);
                            row.push(None);
                            self.columns.len() - 1
                        }
                    };
                    row[i] = json_text(&v);
                }
                row
            }
            Some(b'[') => {
                let items: Vec<Box<RawValue>> = serde_json::from_str(s)?;
                fill_names(&mut self.columns, items.len());
                items.iter().map(|v| json_text(v)).collect()
            }
            _ => {
                fill_names(&mut self.columns, 1);
                vec![json_text(v)]
            }
        };
        Ok(self.sink.row(&self.columns, row, done, total))
    }
}

/// 读到一个 JSON 值时调用，参数是值和按字节的进度；返回 false 停止读取。
pub type JsonValueFn<'a> = dyn FnMut(&RawValue, u64, u64) -> Result<bool, serde_json::Error> + 'a;

struct Each<'a, 'b> {
    f: &'a mut JsonValueFn<'b>,
    count: Arc<AtomicU64>,
    total: u64,
    stopped: bool,
}

impl Each<'_, '_> {
    fn push(&mut self, v: &RawValue) -> Result<(), serde_json::Error> {
        let done = self.count.load(Ordering::Relaxed);
        if !(self.f)(v, done, self.total)? {
            self.stopped = true;
        }
        Ok(())
    }
}

/// 逐个读取顶层数组的元素，不把整个文件读进内存。
struct Elements<'a, 'b, 'c>(&'a mut Each<'b, 'c>);

impl<'de> DeserializeSeed<'de> for Elements<'_, '_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Elements<'_, '_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(v) = seq.next_element::<Box<RawValue>>()? {
            self.0.push(&v).map_err(de::Error::custom)?;
            if self.0.stopped {
                // 剩下的元素不再解析，直接结束。
                return Err(de::Error::custom(STOPPED));
            }
        }
        Ok(())
    }
}

const STOPPED: &str = "\u{0}stopped";

fn read_json(path: &Path, sink: &mut dyn RowSink) -> Result<(), ReadError> {
    let mut rows = JsonRows {
        sink,
        columns: Vec::new(),
    };
    read_json_values(path, &mut |v, done, total| rows.push(v, done, total))
}

/// 逐个读出 JSON 文件里的值：顶层数组的元素，或者每行一个值（NDJSON，也兼容整个文件只有一个对象）。
pub fn read_json_values(path: &Path, f: &mut JsonValueFn<'_>) -> Result<(), ReadError> {
    let (file, count, total) = open_counting(path)?;
    let mut r = BufReader::with_capacity(1 << 16, file);
    // 跳过 BOM 和开头的空白，看第一个字符是不是 [。
    let first = loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(());
        }
        let skip = if buf.starts_with(b"\xEF\xBB\xBF") {
            3
        } else {
            buf.iter().take_while(|b| b.is_ascii_whitespace()).count()
        };
        if skip == 0 {
            break buf[0];
        }
        r.consume(skip);
    };
    let mut rows = Each {
        f,
        count,
        total,
        stopped: false,
    };
    if first == b'[' {
        let mut de = serde_json::Deserializer::from_reader(r);
        match Elements(&mut rows).deserialize(&mut de) {
            Err(e) if rows.stopped && e.to_string().contains(STOPPED) => return Ok(()),
            r => r?,
        }
        de.end()?;
        return Ok(());
    }
    let stream = serde_json::Deserializer::from_reader(r).into_iter::<Box<RawValue>>();
    for v in stream {
        rows.push(&v?)?;
        if rows.stopped {
            break;
        }
    }
    Ok(())
}

/// Excel 单元格转成文本。整数形式的浮点数去掉小数部分；日期写成 YYYY-MM-DD[ HH:MM:SS]。
fn excel_text(c: &Data) -> Option<String> {
    match c {
        Data::Empty | Data::Error(_) => None,
        Data::String(s) => Some(s.clone()),
        Data::Int(i) => Some(i.to_string()),
        Data::Float(f) => Some(if f.fract() == 0.0 && f.abs() < 1e15 {
            format!("{}", *f as i64)
        } else {
            f.to_string()
        }),
        Data::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        Data::DateTime(_) => c.as_datetime().map(|dt| {
            if dt.time() == chrono::NaiveTime::MIN {
                dt.format("%Y-%m-%d").to_string()
            } else {
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            }
        }),
        Data::DateTimeIso(s) | Data::DurationIso(s) => Some(s.clone()),
    }
}

/// 工作簿里的工作表名称。
pub fn sheets(path: &Path) -> Result<Vec<String>, ReadError> {
    Ok(calamine::open_workbook_auto(path)?.sheet_names())
}

fn read_excel(path: &Path, opts: &SourceOptions, sink: &mut dyn RowSink) -> Result<(), ReadError> {
    let mut wb = calamine::open_workbook_auto(path)?;
    let name = if opts.sheet.is_empty() {
        wb.sheet_names()
            .into_iter()
            .next()
            .ok_or_else(|| ReadError::Other("no sheet".into()))?
    } else {
        opts.sheet.clone()
    };
    let range = wb.worksheet_range(&name)?;
    let total = range.height() as u64;
    let mut columns: Vec<String> = Vec::new();
    for (i, r) in range.rows().enumerate() {
        if i == 0 && opts.header {
            columns = r
                .iter()
                .enumerate()
                .map(|(i, c)| match excel_text(c) {
                    Some(s) if !s.trim().is_empty() => s.trim().to_string(),
                    _ => column_name(i),
                })
                .collect();
            continue;
        }
        // 去掉行尾的空单元格，整行为空时跳过。
        let mut row: Row = r.iter().map(excel_text).collect();
        while row.last().is_some_and(Option::is_none) {
            row.pop();
        }
        if row.is_empty() {
            continue;
        }
        fill_names(&mut columns, row.len());
        if !sink.row(&columns, row, i as u64 + 1, total) {
            break;
        }
    }
    Ok(())
}

/// 预览：开头 limit 行，各行补齐到列数。
pub struct Preview {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

pub fn preview(path: &Path, opts: &SourceOptions, limit: usize) -> Result<Preview, ReadError> {
    struct P {
        columns: Vec<String>,
        rows: Vec<Row>,
        limit: usize,
    }
    impl RowSink for P {
        fn row(&mut self, columns: &[String], row: Row, _done: u64, _total: u64) -> bool {
            self.columns = columns.to_vec();
            self.rows.push(row);
            self.rows.len() < self.limit
        }
    }
    let mut p = P {
        columns: Vec::new(),
        rows: Vec::new(),
        limit: limit.max(1),
    };
    read(path, opts, &mut p)?;
    let n = p.columns.len();
    for r in &mut p.rows {
        r.resize(n, None);
    }
    Ok(Preview {
        columns: p.columns,
        rows: p.rows,
    })
}

/// 根据样本推测新建表时的列类型：都是整数、都是数字，否则按最大长度选文本类型。
pub fn infer_type(kind: DbKind, values: &[Option<&str>]) -> String {
    let vals: Vec<&str> = values
        .iter()
        .flatten()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let int = |s: &str| {
        let d = s.strip_prefix('-').unwrap_or(s);
        !d.is_empty()
            && d.bytes().all(|b| b.is_ascii_digit())
            && !(d.len() > 1 && d.starts_with('0'))
    };
    let num = |s: &str| {
        super::export::is_number(s) && !(s.len() > 1 && s.starts_with('0') && !s.starts_with("0."))
    };
    let max = vals.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    let ty = if !vals.is_empty() && vals.iter().all(|s| int(s)) {
        // 超过 64 位的整数不能用浮点数保存，会丢掉末尾几位。
        if vals.iter().all(|s| s.parse::<i64>().is_ok()) {
            "int"
        } else if max <= 65 {
            "bigint"
        } else {
            "text"
        }
    } else if !vals.is_empty() && vals.iter().all(|s| num(s)) {
        "float"
    } else {
        "text"
    };
    match (kind, ty) {
        (DbKind::Mysql, "int") => "BIGINT".into(),
        (DbKind::Mysql, "bigint") => "DECIMAL(65,0)".into(),
        (DbKind::Mysql, "float") => "DOUBLE".into(),
        (DbKind::Mysql, _) if max <= 255 => "VARCHAR(255)".into(),
        (DbKind::Mysql, _) => "TEXT".into(),
        (DbKind::Postgres, "int") => "bigint".into(),
        (DbKind::Postgres, "bigint") => "numeric".into(),
        (DbKind::Postgres, "float") => "double precision".into(),
        (DbKind::Postgres, _) => "text".into(),
        (DbKind::Oracle, "int") => "NUMBER(19)".into(),
        (DbKind::Oracle, "bigint") if max <= 38 => "NUMBER".into(),
        (DbKind::Oracle, "float") => "NUMBER".into(),
        (DbKind::Oracle, _) if max <= 255 => "VARCHAR2(255 CHAR)".into(),
        (DbKind::Oracle, _) => "CLOB".into(),
        (DbKind::Dameng, "int") => "BIGINT".into(),
        (DbKind::Dameng, "bigint") if max <= 38 => "DECIMAL(38,0)".into(),
        (DbKind::Dameng, "float") => "DOUBLE".into(),
        (DbKind::Dameng, _) if max <= 255 => "VARCHAR(255 CHAR)".into(),
        (DbKind::Dameng, _) => "CLOB".into(),
        (DbKind::Mssql, "int") => "bigint".into(),
        (DbKind::Mssql, "bigint") if max <= 38 => "decimal(38,0)".into(),
        (DbKind::Mssql, "float") => "float".into(),
        (DbKind::Mssql, _) if max <= 255 => "nvarchar(255)".into(),
        (DbKind::Mssql, _) => "nvarchar(max)".into(),
        // ClickHouse 的列默认不能为空，写入 NULL 会悄悄变成空字符串或 0。
        // 这里只看了开头的行，后面也可能有 NULL，所以都建成可以为空的。
        (DbKind::Clickhouse, "int") => "Nullable(Int64)".into(),
        (DbKind::Clickhouse, "bigint") if max <= 76 => "Nullable(Decimal(76, 0))".into(),
        (DbKind::Clickhouse, "float") => "Nullable(Float64)".into(),
        (DbKind::Clickhouse, _) => "Nullable(String)".into(),
        (DbKind::Sqlite, "int") => "INTEGER".into(),
        (DbKind::Sqlite, "float") => "REAL".into(),
        (DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch, _) => {
            "TEXT".into()
        }
    }
}

/// 写入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// 追加新行。
    #[default]
    Append,
    /// 按主键更新已有的行，没有对应的行时忽略。
    Update,
    /// 已有的行更新，没有的插入。
    Upsert,
    /// 先清空表再追加。
    Replace,
}

/// 生成导入语句用的目标表信息。
pub struct Target<'a> {
    pub kind: DbKind,
    /// 已经加好引号的完整表名。
    pub table: &'a str,
    /// 写入的列，顺序与每行的值一致。
    pub columns: &'a [String],
    /// 更新模式定位一行的列，必须都在 columns 里。
    pub key: &'a [String],
    pub mode: Mode,
    pub backslash_escapes: bool,
    /// 和 columns 对应的列类型。SQL Server 按它转换 hierarchyid 和空间类型的文本，为空时都按文本写。
    pub types: &'a [String],
    /// 和 columns 对应，是否为二进制列。为空时都按文本写。
    pub binary: &'a [bool],
    /// 和 columns 对应，是否为 MySQL 的 BIT 列。
    pub bits: &'a [bool],
}

impl Target<'_> {
    /// 二进制列里导出时写成的十六进制（`0x…`，PostgreSQL 还有 `\x…`）还原成二进制，其他值按文本写。
    fn value(&self, col: usize, v: &Option<String>) -> String {
        let Some(s) = v else {
            return "NULL".into();
        };
        if self.bits.get(col).copied().unwrap_or(false)
            && let Some(lit) = super::sql::dml::bit_literal(s)
        {
            return lit;
        }
        if self.binary.get(col).copied().unwrap_or(false) {
            let hex = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .or_else(|| {
                    s.strip_prefix("\\x")
                        .filter(|_| self.kind == DbKind::Postgres)
                });
            if let Some(hex) = hex.filter(|h| super::db::parse_hex(h).is_some()) {
                return super::sql::dml::bin_literal(self.kind, &hex.to_ascii_uppercase());
            }
        }
        let ty = self.types.get(col).map_or("", String::as_str);
        super::sql::dml::typed_literal(self.kind, ty, s, self.backslash_escapes)
    }

    fn q(&self, name: &str) -> String {
        self.kind.quote_ident(name)
    }

    /// 多行 INSERT；Upsert 模式加上冲突时更新的子句。
    pub fn insert(&self, rows: &[&Row]) -> String {
        let cols: Vec<String> = self.columns.iter().map(|c| self.q(c)).collect();
        let mssql = self.kind == DbKind::Mssql;
        let merge = (self.kind.plsql() || mssql) && self.mode == Mode::Upsert;
        // 达梦的 MERGE 不接受 VALUES，每行写成一个 SELECT。
        let select = merge && self.kind == DbKind::Dameng;
        let mut s = if merge {
            let values = if select { "" } else { "VALUES " };
            // 不加锁时，两个连接同时合并可能都判断为没有这一行。
            let hint = if mssql { "WITH (HOLDLOCK) AS " } else { "" };
            format!("MERGE INTO {} {hint}t USING ({values}", self.table)
        } else {
            format!("INSERT INTO {} ({}) VALUES ", self.table, cols.join(", "))
        };
        for (i, r) in rows.iter().enumerate() {
            if i > 0 {
                s.push_str(if select { " UNION ALL " } else { ", " });
            }
            s.push_str(if select { "SELECT " } else { "(" });
            for (j, v) in r.iter().enumerate() {
                if j > 0 {
                    s.push_str(", ");
                }
                s.push_str(&self.value(j, v));
                if select && i == 0 {
                    s.push_str(&format!(" AS {}", cols[j]));
                }
            }
            if !select {
                s.push(')');
            }
        }
        if self.mode == Mode::Upsert {
            let rest: Vec<&String> = self
                .columns
                .iter()
                .filter(|c| !self.key.contains(c))
                .collect();
            match self.kind {
                // 这种写法在 23ai 以前由驱动改成数组绑定。
                DbKind::Oracle | DbKind::Dameng | DbKind::Mssql => {
                    let on: Vec<String> = self
                        .key
                        .iter()
                        .map(|c| format!("t.{0} = s.{0}", self.q(c)))
                        .collect();
                    s.push_str(&format!(
                        ") s{} ON ({})",
                        if select {
                            String::new()
                        } else {
                            format!(" ({})", cols.join(", "))
                        },
                        on.join(" AND ")
                    ));
                    if !rest.is_empty() {
                        let set: Vec<String> = rest
                            .iter()
                            .map(|c| format!("t.{0} = s.{0}", self.q(c)))
                            .collect();
                        s.push_str(&format!(" WHEN MATCHED THEN UPDATE SET {}", set.join(", ")));
                    }
                    let values: Vec<String> = cols.iter().map(|c| format!("s.{c}")).collect();
                    s.push_str(&format!(
                        " WHEN NOT MATCHED THEN INSERT ({}) VALUES ({})",
                        cols.join(", "),
                        values.join(", ")
                    ));
                    // SQL Server 的 MERGE 必须以分号结尾。
                    if mssql {
                        s.push(';');
                    }
                }
                DbKind::Mysql => {
                    let set: Vec<String> = if rest.is_empty() {
                        vec![format!("{0} = {0}", self.q(&self.key[0]))]
                    } else {
                        rest.iter()
                            .map(|c| format!("{0} = VALUES({0})", self.q(c)))
                            .collect()
                    };
                    s.push_str(&format!(" ON DUPLICATE KEY UPDATE {}", set.join(", ")));
                }
                DbKind::Postgres
                | DbKind::Sqlite
                | DbKind::Redis
                | DbKind::Elasticsearch
                | DbKind::Opensearch
                | DbKind::Clickhouse => {
                    let keys: Vec<String> = self.key.iter().map(|c| self.q(c)).collect();
                    if rest.is_empty() {
                        s.push_str(&format!(" ON CONFLICT ({}) DO NOTHING", keys.join(", ")));
                    } else {
                        let set: Vec<String> = rest
                            .iter()
                            .map(|c| format!("{0} = EXCLUDED.{0}", self.q(c)))
                            .collect();
                        s.push_str(&format!(
                            " ON CONFLICT ({}) DO UPDATE SET {}",
                            keys.join(", "),
                            set.join(", ")
                        ));
                    }
                }
            }
        }
        s
    }

    /// 按主键更新一行，没有键以外的列时返回 None。
    pub fn update(&self, row: &Row) -> Option<String> {
        let mut set = Vec::new();
        let mut cond = Vec::new();
        for (i, (c, v)) in self.columns.iter().zip(row).enumerate() {
            let pair = format!("{} = {}", self.q(c), self.value(i, v));
            if self.key.contains(c) {
                cond.push(pair);
            } else {
                set.push(pair);
            }
        }
        if set.is_empty() || cond.is_empty() {
            return None;
        }
        Some(format!(
            "UPDATE {} SET {} WHERE {}",
            self.table,
            set.join(", "),
            cond.join(" AND ")
        ))
    }
}

/// 新建表：列都允许 NULL。type 只能包含字母、数字、空格和 _(),.，避免拼进别的语句。
pub fn create_table(kind: DbKind, table: &str, columns: &[(String, String)]) -> Option<String> {
    let ok = |t: &str| {
        t.starts_with(|c: char| c.is_ascii_alphabetic())
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || " _(),.".contains(c))
    };
    if columns.is_empty()
        || columns
            .iter()
            .any(|(n, t)| n.trim().is_empty() || !ok(t.trim()))
    {
        return None;
    }
    let cols: Vec<String> = columns
        .iter()
        .map(|(n, t)| format!("  {} {}", kind.quote_ident(n), t.trim()))
        .collect();
    Some(format!("CREATE TABLE {table} (\n{}\n)", cols.join(",\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements() {
        let cols = ["id".to_string(), "name".to_string()];
        let key = ["id".to_string()];
        let row: Row = vec![Some("1".into()), Some("a'b".into())];
        let row2: Row = vec![Some("2".into()), None];
        let mut t = Target {
            kind: DbKind::Postgres,
            table: "\"public\".\"t\"",
            columns: &cols,
            key: &key,
            mode: Mode::Append,
            backslash_escapes: false,
            types: &[],
            binary: &[],
            bits: &[],
        };
        assert_eq!(
            t.insert(&[&row, &row2]),
            "INSERT INTO \"public\".\"t\" (\"id\", \"name\") VALUES ('1', 'a''b'), ('2', NULL)"
        );
        // 二进制列：十六进制还原成二进制，不是十六进制的按文本写。
        let bin = [false, true];
        let hex: Row = vec![Some("0x00ff".into()), Some("0x00ff".into())];
        let plain: Row = vec![Some("1".into()), Some("0xZZ".into())];
        let pg_hex: Row = vec![Some("1".into()), Some("\\x0aFF".into())];
        t.binary = &bin;
        assert!(t.insert(&[&hex]).ends_with("VALUES ('0x00ff', '\\x00FF')"));
        assert!(t.insert(&[&plain]).ends_with("VALUES ('1', '0xZZ')"));
        assert!(t.insert(&[&pg_hex]).ends_with("VALUES ('1', '\\x0AFF')"));
        t.kind = DbKind::Mysql;
        assert!(t.insert(&[&pg_hex]).ends_with("VALUES ('1', '\\x0aFF')"));
        t.kind = DbKind::Postgres;
        t.binary = &[];
        t.mode = Mode::Upsert;
        assert!(
            t.insert(&[&row])
                .ends_with(" ON CONFLICT (\"id\") DO UPDATE SET \"name\" = EXCLUDED.\"name\"")
        );
        assert_eq!(
            t.update(&row).unwrap(),
            "UPDATE \"public\".\"t\" SET \"name\" = 'a''b' WHERE \"id\" = '1'"
        );
        t.kind = DbKind::Mysql;
        t.table = "`t`";
        assert!(
            t.insert(&[&row])
                .ends_with(" ON DUPLICATE KEY UPDATE `name` = VALUES(`name`)")
        );
        assert_eq!(
            create_table(DbKind::Mysql, "`t`", &[("a".into(), "VARCHAR(255)".into())]).unwrap(),
            "CREATE TABLE `t` (\n  `a` VARCHAR(255)\n)"
        );
        assert!(create_table(DbKind::Mysql, "`t`", &[("a".into(), "int; drop".into())]).is_none());
        t.kind = DbKind::Oracle;
        t.table = "\"HR\".\"T\"";
        assert_eq!(
            t.insert(&[&row]),
            "MERGE INTO \"HR\".\"T\" t USING (VALUES ('1', 'a''b')) s (\"id\", \"name\") ON (t.\"id\" = s.\"id\") \
             WHEN MATCHED THEN UPDATE SET t.\"name\" = s.\"name\" \
             WHEN NOT MATCHED THEN INSERT (\"id\", \"name\") VALUES (s.\"id\", s.\"name\")"
        );
        // 空间类型按导出时的写法还原，保留 SRID。
        let types = ["int".to_string(), "geometry".to_string()];
        t.kind = DbKind::Mssql;
        t.table = "[dbo].[t]";
        t.mode = Mode::Append;
        t.types = &types;
        let a: Row = vec![Some("1".into()), Some("SRID=3857;POINT (20 10)".into())];
        let b: Row = vec![Some("2".into()), Some("POINT (1 2)".into())];
        let c: Row = vec![Some("3".into()), None];
        assert_eq!(
            t.insert(&[&a, &b, &c]),
            "INSERT INTO [dbo].[t] ([id], [name]) VALUES \
             (N'1', geometry::STGeomFromText(N'POINT (20 10)', 3857)), \
             (N'2', geometry::Parse(N'POINT (1 2)')), (N'3', NULL)"
        );
    }

    fn temp(name: &str, data: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("rdata-import-{}-{name}", crate::util::new_id()));
        std::fs::write(&p, data).unwrap();
        p
    }

    fn all(path: &Path, opts: &SourceOptions) -> Preview {
        preview(path, opts, usize::MAX).unwrap()
    }

    #[test]
    fn csv_reading() {
        let p = temp(
            "a.csv",
            "\u{feff}id,name\n1,\"a,b\"\n2,\"x\"\"y\"\n3\n".as_bytes(),
        );
        let opts = SourceOptions {
            header: true,
            ..Default::default()
        };
        let r = all(&p, &opts);
        assert_eq!(r.columns, ["id", "name"]);
        assert_eq!(r.rows[0], [Some("1".into()), Some("a,b".into())]);
        assert_eq!(r.rows[1][1].as_deref(), Some("x\"y"));
        assert_eq!(r.rows[2], [Some("3".into()), None]);
        let _ = std::fs::remove_file(p);

        // NULL 的写法要完全相同才算，空的值仍是空字符串。
        let p = temp("null.csv", b"a,b,c\n\\N,,x\\N\n");
        let mut opts = opts;
        assert_eq!(all(&p, &opts).rows[0][0].as_deref(), Some("\\N"));
        opts.null_text = "\\N".into();
        assert_eq!(
            all(&p, &opts).rows[0],
            [None, Some("".into()), Some("x\\N".into())]
        );
        let _ = std::fs::remove_file(p);

        // GBK 编码、分号分隔、没有列名。
        let (bytes, _, _) = encoding_rs::GBK.encode("中文;1\n");
        let p = temp("b.csv", &bytes);
        let r = all(
            &p,
            &SourceOptions {
                encoding: "gbk".into(),
                delimiter: ";".into(),
                ..Default::default()
            },
        );
        assert_eq!(r.columns, ["column_1", "column_2"]);
        assert_eq!(r.rows[0][0].as_deref(), Some("中文"));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn json_reading() {
        let opts = SourceOptions {
            format: Format::Json,
            ..Default::default()
        };
        let p = temp(
            "a.json",
            br#" [{"b": 1.10, "a": "x"}, {"a": null, "c": true, "b": {"k": [1]}}, [5, 6]] "#,
        );
        let r = all(&p, &opts);
        assert_eq!(r.columns, ["b", "a", "c"]);
        assert_eq!(r.rows[0], [Some("1.10".into()), Some("x".into()), None]);
        assert_eq!(
            r.rows[1],
            [Some("{\"k\": [1]}".into()), None, Some("1".into())]
        );
        assert_eq!(r.rows[2], [Some("5".into()), Some("6".into()), None]);
        let first = preview(&p, &opts, 1).unwrap();
        assert_eq!(first.rows.len(), 1);
        let _ = std::fs::remove_file(p);

        let p = temp("b.json", b"{\"a\":1}\n{\"a\":2}\n");
        assert_eq!(all(&p, &opts).rows.len(), 2);
        let _ = std::fs::remove_file(p);

        let p = temp("c.json", b"[{\"a\":1},");
        assert!(preview(&p, &opts, 10).is_err());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn excel_reading() {
        use rust_xlsxwriter::Workbook;
        let p = std::env::temp_dir().join(format!("rdata-import-{}.xlsx", crate::util::new_id()));
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet().set_name("data").unwrap();
        ws.write(0, 0, "id").unwrap();
        ws.write(0, 1, "name").unwrap();
        ws.write(1, 0, 1).unwrap();
        ws.write(1, 1, "a").unwrap();
        ws.write(2, 0, 2.5).unwrap();
        ws.write(2, 1, true).unwrap();
        wb.save(&p).unwrap();
        assert_eq!(sheets(&p).unwrap(), ["data"]);
        let r = all(
            &p,
            &SourceOptions {
                format: Format::Excel,
                header: true,
                ..Default::default()
            },
        );
        assert_eq!(r.columns, ["id", "name"]);
        assert_eq!(r.rows[0], [Some("1".into()), Some("a".into())]);
        assert_eq!(r.rows[1], [Some("2.5".into()), Some("1".into())]);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn type_inference() {
        assert_eq!(
            infer_type(DbKind::Mysql, &[Some("1"), Some("-20"), None]),
            "BIGINT"
        );
        assert_eq!(
            infer_type(DbKind::Postgres, &[Some("1"), Some("2.5")]),
            "double precision"
        );
        assert_eq!(infer_type(DbKind::Sqlite, &[Some("007")]), "TEXT");
        assert_eq!(infer_type(DbKind::Mysql, &[Some("x")]), "VARCHAR(255)");
        assert_eq!(
            infer_type(DbKind::Mysql, &[Some("9223372036854775807")]),
            "BIGINT"
        );
        assert_eq!(
            infer_type(DbKind::Mysql, &[Some("9223372036854775808"), Some("1")]),
            "DECIMAL(65,0)"
        );
        assert_eq!(
            infer_type(DbKind::Postgres, &[Some("12345678901234567890")]),
            "numeric"
        );
        assert_eq!(
            infer_type(DbKind::Sqlite, &[Some("12345678901234567890")]),
            "TEXT"
        );
        assert_eq!(infer_type(DbKind::Mysql, &[]), "VARCHAR(255)");
        for (v, ty) in [
            ("1", "Nullable(Int64)"),
            ("12345678901234567890", "Nullable(Decimal(76, 0))"),
            ("2.5", "Nullable(Float64)"),
            ("x", "Nullable(String)"),
        ] {
            assert_eq!(infer_type(DbKind::Clickhouse, &[Some(v)]), ty);
            assert!(create_table(DbKind::Clickhouse, "t", &[("a".into(), ty.into())]).is_some());
        }
    }
}
