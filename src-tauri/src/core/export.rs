//! 把结果集写成 CSV、JSON、Excel、SQL 或 Markdown 文件。按批写入，不把全部数据放在内存里。

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use encoding_rs::{Encoder, EncoderResult, Encoding};
use rust_xlsxwriter::{Format as XlsxFormat, Workbook, XlsxError};
use serde::Deserialize;

use crate::core::db::{Cell, Column, DbKind};
use crate::core::sql::dml::{bin_literal, typed_literal};

/// Excel 一个工作表最多 1048576 行，第一行是列名。
pub const XLSX_MAX_ROWS: usize = 1_048_575;
/// Excel 单元格最多 32767 个字符。
const XLSX_MAX_CHARS: usize = 32_767;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Csv,
    Json,
    Xlsx,
    Sql,
    Markdown,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Xlsx => "xlsx",
            Format::Sql => "sql",
            Format::Markdown => "md",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub format: Format,
    /// CSV：第一行写列名。
    #[serde(default = "yes")]
    pub header: bool,
    /// CSV：编码为 UTF-8 时写 BOM，Excel 打开时才能正确识别中文。UTF-16 总是写 BOM。
    #[serde(default = "yes")]
    pub bom: bool,
    #[serde(default = "comma")]
    pub delimiter: char,
    /// 文本格式（Excel 以外）的编码，为空或不认识时用 UTF-8。
    #[serde(default)]
    pub encoding: String,
    /// CSV、Markdown、Excel 里 NULL 写成的文字，默认为空。
    #[serde(default)]
    pub null_text: String,
    /// 日期的写法，为空时原样写出，见 [`DateFormat`]。SQL 格式不用。
    #[serde(default)]
    pub date_format: String,
}

fn yes() -> bool {
    true
}

fn comma() -> char {
    ','
}

/// SQL 格式的 INSERT 目标。
pub struct SqlTarget {
    pub kind: DbKind,
    /// 已经加好引号的表名。
    pub table: String,
    /// MySQL 的反斜杠是否为转义字符。
    pub backslash_escapes: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Xlsx(#[from] XlsxError),
    #[error("Excel 最多 {XLSX_MAX_ROWS} 行")]
    TooManyRows,
}

pub type Result<T> = std::result::Result<T, ExportError>;

pub trait Writer: Send {
    fn columns(&mut self, columns: &[Column]) -> Result<()>;
    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()>;
    /// 写完文件，返回编码里没有、写成 `?` 的字符数。
    fn finish(self: Box<Self>) -> Result<u64>;
}

/// 新建写入 path 的 Writer。target 只有 SQL 格式用到。
pub fn create(path: &Path, opts: &Options, target: SqlTarget) -> Result<Box<dyn Writer>> {
    let text = |bom: bool| TextOut::create(path, &opts.encoding, bom);
    Ok(match opts.format {
        Format::Csv => Box::new(Csv {
            out: text(opts.bom)?,
            texts: Texts::new(opts),
            header: opts.header,
            delimiter: opts.delimiter,
            null_text: opts.null_text.clone(),
        }),
        Format::Json => Box::new(Json {
            out: text(false)?,
            texts: Texts::new(opts),
            columns: Vec::new(),
            first: true,
        }),
        Format::Sql => Box::new(Sql {
            out: text(false)?,
            target,
            prefix: String::new(),
            numeric: Vec::new(),
            types: Vec::new(),
        }),
        Format::Markdown => Box::new(Markdown {
            out: text(false)?,
            texts: Texts::new(opts),
            null_text: opts.null_text.clone(),
        }),
        Format::Xlsx => {
            let mut book = Workbook::new();
            book.add_worksheet_with_constant_memory()?;
            Box::new(Xlsx {
                book,
                path: path.to_path_buf(),
                texts: Texts::new(opts),
                null_text: opts.null_text.clone(),
                numeric: Vec::new(),
                row: 0,
            })
        }
    })
}

/// 按编码写文本文件。
struct TextOut {
    out: BufWriter<File>,
    enc: Enc,
    buf: Vec<u8>,
    /// 编码里没有、写成 `?` 的字符数。
    replaced: u64,
}

enum Enc {
    Utf8,
    Utf16 { le: bool },
    Other(Encoder),
}

impl TextOut {
    /// bom 只对 UTF-8 起作用，UTF-16 总是写 BOM。
    fn create(path: &Path, label: &str, bom: bool) -> io::Result<Self> {
        let encoding = Encoding::for_label(label.trim().as_bytes()).unwrap_or(encoding_rs::UTF_8);
        let enc = if encoding == encoding_rs::UTF_16LE {
            Enc::Utf16 { le: true }
        } else if encoding == encoding_rs::UTF_16BE {
            Enc::Utf16 { le: false }
        } else if encoding.output_encoding() == encoding_rs::UTF_8 {
            Enc::Utf8
        } else {
            Enc::Other(encoding.new_encoder())
        };
        let mut out = BufWriter::with_capacity(1 << 16, File::create(path)?);
        match enc {
            Enc::Utf8 if bom => out.write_all(b"\xEF\xBB\xBF")?,
            Enc::Utf16 { le: true } => out.write_all(b"\xFF\xFE")?,
            Enc::Utf16 { le: false } => out.write_all(b"\xFE\xFF")?,
            _ => {}
        }
        Ok(TextOut {
            out,
            enc,
            buf: Vec::with_capacity(1 << 16),
            replaced: 0,
        })
    }

    fn write(&mut self, s: &str) -> io::Result<()> {
        match &mut self.enc {
            Enc::Utf8 => self.out.write_all(s.as_bytes()),
            Enc::Utf16 { le } => {
                self.buf.clear();
                for u in s.encode_utf16() {
                    self.buf.extend_from_slice(&if *le {
                        u.to_le_bytes()
                    } else {
                        u.to_be_bytes()
                    });
                }
                self.out.write_all(&self.buf)
            }
            Enc::Other(e) => {
                self.replaced += encode(e, s, false, &mut self.buf, &mut self.out)?;
                Ok(())
            }
        }
    }

    fn finish(mut self) -> io::Result<u64> {
        if let Enc::Other(e) = &mut self.enc {
            encode(e, "", true, &mut self.buf, &mut self.out)?;
        }
        self.out.flush()?;
        Ok(self.replaced)
    }
}

/// 编码 s 并写出，编码里没有的字符写成 `?`，返回这样的字符数。buf 要有空余容量。
fn encode(
    e: &mut Encoder,
    mut s: &str,
    last: bool,
    buf: &mut Vec<u8>,
    out: &mut impl Write,
) -> io::Result<u64> {
    let mut replaced = 0;
    loop {
        buf.clear();
        let (r, read) = e.encode_from_utf8_to_vec_without_replacement(s, buf, last);
        s = &s[read..];
        out.write_all(buf)?;
        match r {
            EncoderResult::InputEmpty => return Ok(replaced),
            EncoderResult::OutputFull => {}
            EncoderResult::Unmappable(_) => {
                replaced += 1;
                encode(e, "?", false, buf, out)?;
            }
        }
    }
}

/// 日期的写法：`YYYY`、`YY`、`MM`、`M`、`DD`、`D` 换成年、月、日（`M`、`D` 不补零），其他字符原样写出。
/// 只改写 `YYYY-MM-DD` 开头的值，后面的时间、时区和 PostgreSQL 的 ` BC` 原样保留；
/// 零日期和其他写法（`infinity`、超过四位的年份等）不改。
pub struct DateFormat(Vec<DatePart>);

enum DatePart {
    Text(String),
    /// 四位年份或年份的后两位。
    Year(bool),
    /// 月，是否补零到两位。
    Month(bool),
    Day(bool),
}

impl DateFormat {
    /// 空的写法返回 None。
    pub fn parse(pattern: &str) -> Option<Self> {
        if pattern.is_empty() {
            return None;
        }
        let token = |s: &str| -> Option<(DatePart, usize)> {
            let (part, len) = match s.as_bytes() {
                [b'Y', b'Y', b'Y', b'Y', ..] => (DatePart::Year(true), 4),
                [b'Y', b'Y', ..] => (DatePart::Year(false), 2),
                [b'M', b'M', ..] => (DatePart::Month(true), 2),
                [b'M', ..] => (DatePart::Month(false), 1),
                [b'D', b'D', ..] => (DatePart::Day(true), 2),
                [b'D', ..] => (DatePart::Day(false), 1),
                _ => return None,
            };
            Some((part, len))
        };
        let mut parts = Vec::new();
        let mut rest = pattern;
        while let Some(c) = rest.chars().next() {
            if let Some((part, len)) = token(rest) {
                parts.push(part);
                rest = &rest[len..];
                continue;
            }
            match parts.last_mut() {
                Some(DatePart::Text(t)) => t.push(c),
                _ => parts.push(DatePart::Text(c.to_string())),
            }
            rest = &rest[c.len_utf8()..];
        }
        Some(DateFormat(parts))
    }

    /// 按写法改写 v，不是 `YYYY-MM-DD` 开头的值返回 None。
    pub fn apply(&self, v: &str) -> Option<String> {
        let b = v.as_bytes();
        if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let num = |r: std::ops::Range<usize>| -> Option<u32> {
            let s = &b[r];
            s.iter()
                .all(u8::is_ascii_digit)
                .then(|| s.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
        };
        let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
        let time = &v[10..];
        if m == 0 || d == 0 || !(time.is_empty() || time.starts_with([' ', 'T'])) {
            return None;
        }
        let mut out = String::with_capacity(v.len() + 4);
        for p in &self.0 {
            match p {
                DatePart::Text(t) => out.push_str(t),
                DatePart::Year(true) => out.push_str(&format!("{y:04}")),
                DatePart::Year(false) => out.push_str(&format!("{:02}", y % 100)),
                DatePart::Month(true) => out.push_str(&format!("{m:02}")),
                DatePart::Month(false) => out.push_str(&m.to_string()),
                DatePart::Day(true) => out.push_str(&format!("{d:02}")),
                DatePart::Day(false) => out.push_str(&d.to_string()),
            }
        }
        out.push_str(time);
        Some(out)
    }
}

/// 日期或日期时间类型：MySQL 的 DATE、DATETIME、TIMESTAMP，PostgreSQL 的 date、timestamp、timestamptz，
/// SQLite 按声明的类型名。
fn is_date_type(t: &str) -> bool {
    let t = t.to_ascii_lowercase();
    t.contains("date") || t.starts_with("timestamp")
}

/// 单元格写成文本：二进制写成 0x 开头的十六进制，日期列按日期格式改写，NULL 为 None。
struct Texts {
    date: Option<DateFormat>,
    /// 每一列是否要按日期格式改写。
    dates: Vec<bool>,
}

impl Texts {
    fn new(opts: &Options) -> Self {
        Texts {
            date: DateFormat::parse(&opts.date_format),
            dates: Vec::new(),
        }
    }

    fn columns(&mut self, columns: &[Column]) {
        self.dates = columns
            .iter()
            .map(|c| self.date.is_some() && is_date_type(&c.type_name))
            .collect();
    }

    fn get(&self, i: usize, c: &Cell) -> Option<String> {
        match c {
            Cell::Null => None,
            Cell::Text(s) if self.dates.get(i) == Some(&true) => Some(
                self.date
                    .as_ref()
                    .and_then(|f| f.apply(s))
                    .unwrap_or_else(|| s.clone()),
            ),
            Cell::Text(s) => Some(s.clone()),
            Cell::Bin { hex, .. } => Some(format!("0x{hex}")),
        }
    }
}

/// 十进制数字（可带小数和指数），可以不加引号写出。
pub(crate) fn is_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let (int, frac) = match mantissa.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (mantissa, None),
    };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    digits(int)
        && frac.is_none_or(digits)
        && exp.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
}

/// 能直接写进 JSON 的数字：不能有前导零（MySQL 的 ZEROFILL 列）。
fn is_json_number(s: &str) -> bool {
    let d = s.strip_prefix('-').unwrap_or(s).as_bytes();
    is_number(s) && !(d.len() > 1 && d[0] == b'0' && d[1].is_ascii_digit())
}

struct Csv {
    out: TextOut,
    texts: Texts,
    header: bool,
    delimiter: char,
    null_text: String,
}

fn csv_line<'a>(
    out: &mut TextOut,
    delimiter: char,
    fields: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    let mut line = String::new();
    for (i, f) in fields.enumerate() {
        if i > 0 {
            line.push(delimiter);
        }
        if f.contains([delimiter, '"', '\n', '\r']) {
            line.push('"');
            line.push_str(&f.replace('"', "\"\""));
            line.push('"');
        } else {
            line.push_str(f);
        }
    }
    line.push_str("\r\n");
    out.write(&line)
}

impl Writer for Csv {
    fn columns(&mut self, columns: &[Column]) -> Result<()> {
        self.texts.columns(columns);
        if self.header {
            csv_line(
                &mut self.out,
                self.delimiter,
                columns.iter().map(|c| c.name.as_str()),
            )?;
        }
        Ok(())
    }

    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()> {
        for r in rows {
            let texts: Vec<Option<String>> = r
                .iter()
                .enumerate()
                .map(|(i, c)| self.texts.get(i, c))
                .collect();
            let fields = texts
                .iter()
                .map(|t| t.as_deref().unwrap_or(&self.null_text));
            csv_line(&mut self.out, self.delimiter, fields)?;
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<u64> {
        Ok(self.out.finish()?)
    }
}

struct Json {
    out: TextOut,
    texts: Texts,
    /// 列名（已转成 JSON 字符串）和是否为数值列。
    columns: Vec<(String, bool)>,
    first: bool,
}

impl Writer for Json {
    fn columns(&mut self, columns: &[Column]) -> Result<()> {
        self.texts.columns(columns);
        self.columns = columns
            .iter()
            .map(|c| {
                (
                    serde_json::to_string(&c.name).unwrap_or_default(),
                    c.numeric,
                )
            })
            .collect();
        Ok(self.out.write("[")?)
    }

    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()> {
        let mut s = String::new();
        for r in rows {
            s.push_str(if self.first { "\n  {" } else { ",\n  {" });
            self.first = false;
            for (i, ((name, numeric), c)) in self.columns.iter().zip(r).enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(name);
                s.push_str(": ");
                match self.texts.get(i, c) {
                    None => s.push_str("null"),
                    Some(t) if *numeric && is_json_number(&t) => s.push_str(&t),
                    Some(t) => s.push_str(&serde_json::to_string(&t).unwrap_or_default()),
                }
            }
            s.push('}');
        }
        Ok(self.out.write(&s)?)
    }

    fn finish(mut self: Box<Self>) -> Result<u64> {
        self.out.write(if self.first { "]\n" } else { "\n]\n" })?;
        Ok(self.out.finish()?)
    }
}

struct Sql {
    out: TextOut,
    target: SqlTarget,
    /// `INSERT INTO 表 (列) VALUES `
    prefix: String,
    numeric: Vec<bool>,
    types: Vec<String>,
}

impl Writer for Sql {
    fn columns(&mut self, columns: &[Column]) -> Result<()> {
        let cols = columns
            .iter()
            .map(|c| self.target.kind.quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        self.prefix = format!("INSERT INTO {} ({cols}) VALUES ", self.target.table);
        self.numeric = columns.iter().map(|c| c.numeric).collect();
        self.types = columns.iter().map(|c| c.type_name.clone()).collect();
        Ok(())
    }

    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()> {
        let t = &self.target;
        let mut s = String::new();
        for r in rows {
            s.push_str(&self.prefix);
            s.push('(');
            for (i, c) in r.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                match c {
                    Cell::Null => s.push_str("NULL"),
                    Cell::Bin { hex, .. } => s.push_str(&bin_literal(t.kind, hex)),
                    Cell::Text(v) if self.numeric.get(i) == Some(&true) && is_number(v) => {
                        s.push_str(v)
                    }
                    Cell::Text(v) => {
                        let ty = self.types.get(i).map_or("", String::as_str);
                        s.push_str(&typed_literal(t.kind, ty, v, t.backslash_escapes));
                    }
                }
            }
            s.push_str(");\n");
        }
        Ok(self.out.write(&s)?)
    }

    fn finish(self: Box<Self>) -> Result<u64> {
        Ok(self.out.finish()?)
    }
}

/// Markdown 表格的单元格：反斜杠和竖线转义，换行写成 `<br>`。
fn md_field(s: &str, out: &mut String) {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
}

struct Markdown {
    out: TextOut,
    texts: Texts,
    null_text: String,
}

impl Writer for Markdown {
    fn columns(&mut self, columns: &[Column]) -> Result<()> {
        self.texts.columns(columns);
        let mut s = String::from("|");
        for c in columns {
            s.push(' ');
            md_field(&c.name, &mut s);
            s.push_str(" |");
        }
        s.push_str("\n|");
        for c in columns {
            s.push_str(if c.numeric { " ---: |" } else { " --- |" });
        }
        s.push('\n');
        Ok(self.out.write(&s)?)
    }

    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()> {
        let mut s = String::new();
        for r in rows {
            s.push('|');
            for (i, c) in r.iter().enumerate() {
                s.push(' ');
                match self.texts.get(i, c) {
                    Some(t) => md_field(&t, &mut s),
                    None => md_field(&self.null_text, &mut s),
                }
                s.push_str(" |");
            }
            s.push('\n');
        }
        Ok(self.out.write(&s)?)
    }

    fn finish(self: Box<Self>) -> Result<u64> {
        Ok(self.out.finish()?)
    }
}

struct Xlsx {
    book: Workbook,
    path: std::path::PathBuf,
    texts: Texts,
    null_text: String,
    numeric: Vec<bool>,
    row: u32,
}

/// 能用 f64 精确表示的数字（不超过 15 位有效数字），否则按文本写，避免 Excel 改掉末尾的数字。
fn exact_number(s: &str) -> Option<f64> {
    if !is_number(s) {
        return None;
    }
    let mantissa = s
        .trim_start_matches('-')
        .split(['e', 'E'])
        .next()
        .unwrap_or("");
    let digits = mantissa.replace('.', "");
    let significant = digits.trim_start_matches('0').trim_end_matches('0');
    (significant.len() <= 15).then(|| s.parse().ok()).flatten()
}

impl Writer for Xlsx {
    fn columns(&mut self, columns: &[Column]) -> Result<()> {
        self.texts.columns(columns);
        let bold = XlsxFormat::new().set_bold();
        let sheet = self.book.worksheet_from_index(0)?;
        for (i, c) in columns.iter().enumerate() {
            sheet.write_string_with_format(0, i as u16, &c.name, &bold)?;
        }
        self.numeric = columns.iter().map(|c| c.numeric).collect();
        self.row = 1;
        Ok(())
    }

    fn rows(&mut self, rows: &[Vec<Cell>]) -> Result<()> {
        if self.row as usize + rows.len() > XLSX_MAX_ROWS + 1 {
            return Err(ExportError::TooManyRows);
        }
        let sheet = self.book.worksheet_from_index(0)?;
        for r in rows {
            for (i, c) in r.iter().enumerate() {
                let col = i as u16;
                let Some(t) = self.texts.get(i, c) else {
                    if !self.null_text.is_empty() {
                        sheet.write_string(self.row, col, &self.null_text)?;
                    }
                    continue;
                };
                match exact_number(&t) {
                    Some(n) if self.numeric.get(i) == Some(&true) => {
                        sheet.write_number(self.row, col, n)?;
                    }
                    _ => {
                        let t = match t.char_indices().nth(XLSX_MAX_CHARS) {
                            Some((at, _)) => &t[..at],
                            None => &t,
                        };
                        sheet.write_string(self.row, col, t)?;
                    }
                }
            }
            self.row += 1;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<u64> {
        let path = self.path.clone();
        self.book.save(path)?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<Column> {
        vec![
            Column {
                name: "id".into(),
                type_name: "INT".into(),
                numeric: true,
                ..Default::default()
            },
            Column {
                name: "name".into(),
                type_name: "TEXT".into(),
                ..Default::default()
            },
        ]
    }

    fn rows() -> Vec<Vec<Cell>> {
        vec![
            vec![Cell::Text("1".into()), Cell::Text("a,\"b\"\nc".into())],
            vec![Cell::Text("2".into()), Cell::Null],
            vec![
                Cell::Null,
                Cell::Bin {
                    hex: "DEAD".into(),
                    len: 2,
                },
            ],
        ]
    }

    fn mysql() -> SqlTarget {
        SqlTarget {
            kind: DbKind::Mysql,
            table: "`t`".into(),
            backslash_escapes: true,
        }
    }

    /// 导出后的文件内容和写成 `?` 的字符数。
    fn export_with(
        opts: Options,
        target: SqlTarget,
        columns: &[Column],
        rows: &[Vec<Cell>],
    ) -> (Vec<u8>, u64) {
        let dir = std::env::temp_dir().join(format!("rdata-export-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("out.{}", opts.format.extension()));
        let mut w = create(&path, &opts, target).unwrap();
        w.columns(columns).unwrap();
        w.rows(rows).unwrap();
        let replaced = w.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        (bytes, replaced)
    }

    fn export(opts: Options, target: SqlTarget) -> Vec<u8> {
        export_with(opts, target, &cols(), &rows()).0
    }

    fn opts(format: Format) -> Options {
        Options {
            format,
            header: true,
            bom: false,
            delimiter: ',',
            encoding: String::new(),
            null_text: String::new(),
            date_format: String::new(),
        }
    }

    #[test]
    fn csv() {
        let out = String::from_utf8(export(opts(Format::Csv), mysql())).unwrap();
        assert_eq!(out, "id,name\r\n1,\"a,\"\"b\"\"\nc\"\r\n2,\r\n,0xDEAD\r\n");
        let mut o = opts(Format::Csv);
        o.bom = true;
        o.header = false;
        o.delimiter = '\t';
        let out = export(o, mysql());
        assert!(out.starts_with(b"\xEF\xBB\xBF1\t\"a,"));

        let mut o = opts(Format::Csv);
        o.null_text = "NULL".into();
        let out = String::from_utf8(export(o, mysql())).unwrap();
        assert!(out.ends_with("2,NULL\r\nNULL,0xDEAD\r\n"), "{out}");
    }

    #[test]
    fn json() {
        let out = String::from_utf8(export(opts(Format::Json), mysql())).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v,
            serde_json::json!([
                { "id": 1, "name": "a,\"b\"\nc" },
                { "id": 2, "name": null },
                { "id": null, "name": "0xDEAD" },
            ])
        );
    }

    #[test]
    fn sql() {
        let target = SqlTarget {
            kind: DbKind::Postgres,
            table: "\"public\".\"t\"".into(),
            backslash_escapes: false,
        };
        let out = String::from_utf8(export(opts(Format::Sql), target)).unwrap();
        assert_eq!(
            out,
            "INSERT INTO \"public\".\"t\" (\"id\", \"name\") VALUES (1, 'a,\"b\"\nc');\n\
             INSERT INTO \"public\".\"t\" (\"id\", \"name\") VALUES (2, NULL);\n\
             INSERT INTO \"public\".\"t\" (\"id\", \"name\") VALUES (NULL, '\\xDEAD');\n"
        );
        let out = String::from_utf8(export(opts(Format::Sql), mysql())).unwrap();
        assert!(out.ends_with("VALUES (NULL, X'DEAD');\n"), "{out}");
    }

    #[test]
    fn markdown() {
        let mut o = opts(Format::Markdown);
        o.null_text = "NULL".into();
        let rows = vec![
            vec![Cell::Text("1".into()), Cell::Text("a|b\\c\r\nd\ne".into())],
            vec![Cell::Null, Cell::Null],
        ];
        let (out, _) = export_with(o, mysql(), &cols(), &rows);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "| id | name |\n| ---: | --- |\n| 1 | a\\|b\\\\c<br>d<br>e |\n| NULL | NULL |\n"
        );
    }

    #[test]
    fn xlsx() {
        let out = export(opts(Format::Xlsx), mysql());
        assert!(out.starts_with(b"PK"), "xlsx 是 zip 文件");
    }

    #[test]
    fn encodings() {
        let rows = vec![vec![Cell::Text("1".into()), Cell::Text("中文😀".into())]];
        let mut o = opts(Format::Csv);
        o.header = false;
        o.encoding = "gbk".into();
        let (out, replaced) = export_with(o.clone(), mysql(), &cols(), &rows);
        assert_eq!(out, encoding_rs::GBK.encode("1,中文?\r\n").0.as_ref());
        assert_eq!(replaced, 1);

        o.encoding = "gb18030".into();
        let (out, replaced) = export_with(o.clone(), mysql(), &cols(), &rows);
        let (text, _, bad) = encoding_rs::GB18030.decode(&out);
        assert!(!bad);
        assert_eq!(text, "1,中文😀\r\n");
        assert_eq!(replaced, 0);

        // UTF-16 总是写 BOM，bom 选项只对 UTF-8 起作用。
        o.encoding = "utf-16le".into();
        o.bom = false;
        let (out, _) = export_with(o.clone(), mysql(), &cols(), &rows);
        let mut expected = vec![0xFF, 0xFE];
        expected.extend("1,中文😀\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(out, expected);

        o.encoding = "utf-16be".into();
        let (out, _) = export_with(o, mysql(), &cols(), &rows);
        assert_eq!(&out[..4], &[0xFE, 0xFF, 0x00, b'1']);
    }

    #[test]
    fn dates() {
        let f = DateFormat::parse("DD/MM/YYYY").unwrap();
        assert_eq!(f.apply("2026-01-05").as_deref(), Some("05/01/2026"));
        assert_eq!(
            f.apply("2026-01-05 03:04:05.123+08").as_deref(),
            Some("05/01/2026 03:04:05.123+08")
        );
        assert_eq!(
            f.apply("2026-01-05T03:04:05").as_deref(),
            Some("05/01/2026T03:04:05")
        );
        assert_eq!(f.apply("0000-00-00 00:00:00"), None);
        assert_eq!(f.apply("infinity"), None);
        assert_eq!(f.apply("12026-01-05"), None);
        assert_eq!(f.apply("2026-01-05 BC"), Some("05/01/2026 BC".into()));
        let f = DateFormat::parse("YY年M月D日").unwrap();
        assert_eq!(f.apply("2026-01-05").as_deref(), Some("26年1月5日"));
        assert!(DateFormat::parse("").is_none());

        let columns = vec![
            Column {
                name: "d".into(),
                type_name: "DATE".into(),
                ..Default::default()
            },
            Column {
                name: "t".into(),
                type_name: "timestamptz".into(),
                ..Default::default()
            },
            Column {
                name: "s".into(),
                type_name: "TEXT".into(),
                ..Default::default()
            },
        ];
        let rows = vec![vec![
            Cell::Text("2026-11-30".into()),
            Cell::Text("2026-11-30 21:40:00+08".into()),
            Cell::Text("2026-11-30".into()),
        ]];
        let mut o = opts(Format::Csv);
        o.header = false;
        o.date_format = "MM/DD/YYYY".into();
        let (out, _) = export_with(o, mysql(), &columns, &rows);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "11/30/2026,11/30/2026 21:40:00+08,2026-11-30\r\n"
        );
    }

    #[test]
    fn numbers() {
        assert!(is_number("-12.5e+3"));
        assert!(is_number("0"));
        assert!(!is_number("1."));
        assert!(!is_number("NaN"));
        assert!(!is_number("0x1F"));
        assert_eq!(exact_number("123456789012345"), Some(123456789012345.0));
        assert_eq!(exact_number("1234567890123456"), None);
        assert_eq!(exact_number("0.000100"), Some(0.0001));
    }
}
