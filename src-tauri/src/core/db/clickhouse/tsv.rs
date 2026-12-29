//! 解析 `TabSeparatedWithNamesAndTypes`：第一行列名，第二行类型，后面每行一条记录。
//! 值里的制表符、换行和反斜杠都转义过，`\N` 是 NULL，所以可以直接按换行和制表符切开。

use super::http;
use crate::core::db::{Cell, Column, DbError};

/// 边收边解析。
pub struct Reader {
    /// 还没有收到换行的部分。
    rest: Vec<u8>,
    names: Option<Vec<String>>,
    columns: usize,
    /// 各列是不是数组、Map、元组，见 [`is_nested`]。
    nested: Vec<bool>,
    limit: usize,
    /// 旧版本的错误没有标记：像错误原文的一行先放在这里，读完后再判断。
    suspect: Option<Vec<u8>>,
    tagged: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub columns: Option<Vec<Column>>,
    pub rows: Vec<Vec<Cell>>,
}

impl Reader {
    /// limit 是二进制值最多转换的字节数；tagged 表示出错时有标记，见 [`http::Reply::tagged`]。
    pub fn new(limit: usize, tagged: bool) -> Self {
        Reader {
            rest: Vec::new(),
            names: None,
            columns: 0,
            nested: Vec::new(),
            limit,
            suspect: None,
            tagged,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Parsed {
        let mut out = Parsed::default();
        if let Some(s) = &mut self.suspect {
            s.extend_from_slice(chunk);
            return out;
        }
        self.rest.extend_from_slice(chunk);
        let buf = std::mem::take(&mut self.rest);
        let mut at = 0;
        while let Some(n) = buf[at..].iter().position(|c| *c == b'\n') {
            let line = &buf[at..at + n];
            if !self.tagged && is_error(line) {
                self.suspect = Some(buf[at..].to_vec());
                return out;
            }
            self.line(line, &mut out);
            at += n + 1;
        }
        self.rest = buf[at..].to_vec();
        out
    }

    /// 响应正常读完。返回剩下的行，或旧版本写在末尾的错误。
    pub fn finish(&mut self) -> Result<Parsed, DbError> {
        let mut out = Parsed::default();
        let tail = match self.suspect.take() {
            // 错误原文一定带着版本；查询结果里碰巧有这样的文字时，它后面还有别的行。
            Some(s) if error_tail(&s) => return Err(http::server_error(200, &s)),
            Some(s) => s,
            None => std::mem::take(&mut self.rest),
        };
        let parts: Vec<&[u8]> = tail.split(|c| *c == b'\n').collect();
        let last = parts.iter().rposition(|l| !l.is_empty());
        for (i, line) in parts.iter().enumerate() {
            // 只有一个 String 列时，空字符串也是一行，所以只跳过结尾换行之后的那一段。
            if !line.is_empty() {
                // 错误原文一定在末尾；查询结果里碰巧有这样的文字时，它后面还有别的行。
                if Some(i) == last && !self.tagged && is_error(line) && error_tail(line) {
                    return Err(http::server_error(200, line));
                }
                self.line(line, &mut out);
            }
        }
        Ok(out)
    }

    fn line(&mut self, line: &[u8], out: &mut Parsed) {
        let mut fields = line.split(|c| *c == b'\t');
        match self.names.take() {
            None if self.columns == 0 => {
                self.names = Some(fields.map(text).collect());
            }
            Some(names) => {
                let columns: Vec<Column> = names
                    .into_iter()
                    .map(|name| {
                        let type_name = fields.next().map(text).unwrap_or_default();
                        Column {
                            name,
                            numeric: is_numeric(&type_name),
                            type_name,
                            source: None,
                        }
                    })
                    .collect();
                self.columns = columns.len();
                self.nested = columns.iter().map(|c| is_nested(&c.type_name)).collect();
                out.columns = Some(columns);
            }
            None => {
                let nested = self.nested.iter().copied().chain(std::iter::repeat(false));
                let row = fields.zip(nested).map(|(f, n)| cell(f, n, self.limit));
                out.rows.push(row.collect());
            }
        }
    }
}

fn is_error(line: &[u8]) -> bool {
    line.starts_with(b"Code: ") && String::from_utf8_lossy(line).contains(". DB::Exception: ")
}

fn error_tail(text: &[u8]) -> bool {
    String::from_utf8_lossy(text)
        .trim_end()
        .rsplit_once("(version ")
        .is_some_and(|(_, v)| !v.contains('\n') && v.ends_with(')'))
}

fn text(field: &[u8]) -> String {
    String::from_utf8(unescape(field))
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn cell(field: &[u8], nested: bool, limit: usize) -> Cell {
    if field == b"\\N" {
        return Cell::Null;
    }
    let bytes = if nested {
        field.to_vec()
    } else {
        unescape(field)
    };
    Cell::from_bytes_upto(bytes, limit)
}

/// 数组这类值里的字符串带引号，反斜杠转义是字面量的一部分，去掉后就不能再写回去。
fn is_nested(ty: &str) -> bool {
    let t = inner_type(ty);
    ["Array(", "Map(", "Tuple(", "Nested("]
        .iter()
        .any(|p| t.starts_with(p))
}

pub fn unescape(field: &[u8]) -> Vec<u8> {
    if !field.contains(&b'\\') {
        return field.to_vec();
    }
    let mut out = Vec::with_capacity(field.len());
    let mut it = field.iter().copied();
    while let Some(c) = it.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        out.push(match it.next() {
            Some(b'b') => 8,
            Some(b'f') => 12,
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'0') => 0,
            Some(c) => c,
            None => b'\\',
        });
    }
    out
}

/// 去掉外层的 Nullable 和 LowCardinality。
pub fn inner_type(ty: &str) -> &str {
    let mut t = ty.trim();
    while let Some(inner) = ["Nullable(", "LowCardinality("]
        .iter()
        .find_map(|p| t.strip_prefix(p)?.strip_suffix(')'))
    {
        t = inner.trim();
    }
    t
}

pub fn is_numeric(ty: &str) -> bool {
    let t = inner_type(ty);
    let digits = |p: &str| {
        t.strip_prefix(p)
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|c| c.is_ascii_digit()))
    };
    ["Int", "UInt", "Float", "BFloat"].iter().any(|p| digits(p)) || t.starts_with("Decimal")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    /// 在任意位置切开，结果都一样。
    fn read(
        data: &[u8],
        cut: usize,
        tagged: bool,
    ) -> Result<(Vec<Column>, Vec<Vec<Cell>>), DbError> {
        let mut r = Reader::new(64, tagged);
        let (mut columns, mut rows) = (Vec::new(), Vec::new());
        let mut add = |p: Parsed| {
            columns.extend(p.columns.into_iter().flatten());
            rows.extend(p.rows);
        };
        for c in data.chunks(cut) {
            add(r.push(c));
        }
        add(r.finish()?);
        Ok((columns, rows))
    }

    #[test]
    fn values() {
        let data =
            "a\tb\\'c\nUInt8\tNullable(String)\n1\tx\\ty\\nz\n2\t\\N\n3\t\\\\N\n4\t\n5\t中😀\n";
        for cut in 1..data.len() {
            let (columns, rows) = read(data.as_bytes(), cut, true).unwrap();
            assert_eq!(columns.len(), 2, "cut = {cut}");
            assert_eq!(
                (columns[1].name.as_str(), columns[0].numeric),
                ("b'c", true)
            );
            assert_eq!(rows[0], [t("1"), t("x\ty\nz")]);
            assert_eq!(rows[1][1], Cell::Null);
            assert_eq!(rows[2][1], t("\\N"));
            assert_eq!(rows[3][1], t(""));
            assert_eq!(rows[4][1], t("中😀"));
        }
        let (_, rows) = read(b"s\nString\n\n\nx\n", 3, true).unwrap();
        assert_eq!(rows, [[t("")], [t("")], [t("x")]]);
        let (_, rows) = read(b"s\nString\n\\0\xff\n", 4, true).unwrap();
        assert!(matches!(rows[0][0], Cell::Bin { len: 2, .. }));
        let (columns, rows) = read(b"s\nString\n", 2, true).unwrap();
        assert_eq!((columns.len(), rows.len()), (1, 0));
    }

    #[test]
    fn nested_values() {
        let data = "a\tm\ts\nArray(String)\tMap(String, String)\tString\n\
                    ['it\\'s','a\\tb','c\\\\d']\t{'k\\'':'v'}\tit\\'s\n";
        let (_, rows) = read(data.as_bytes(), 5, true).unwrap();
        assert_eq!(
            rows[0],
            [t(r"['it\'s','a\tb','c\\d']"), t(r"{'k\'':'v'}"), t("it's")]
        );
    }

    #[test]
    fn untagged_errors() {
        let head = "n\nString\n1\n";
        let err = "Code: 395. DB::Exception: boom. (X) (version 23.8.1.1 (official build))\n";
        for cut in [1, 7, 1000] {
            let e = read(format!("{head}{err}").as_bytes(), cut, false).unwrap_err();
            assert_eq!(e.message, "Code: 395. DB::Exception: boom. (X)");
            // 查询结果里有同样的文字，后面还有别的行。
            let (_, rows) = read(format!("{head}{err}2\n").as_bytes(), cut, false).unwrap();
            assert_eq!(rows.len(), 3, "cut = {cut}");
        }
    }

    #[test]
    fn types() {
        assert_eq!(inner_type("LowCardinality(Nullable(String))"), "String");
        for ty in ["UInt256", "Nullable(Float64)", "Decimal(76, 10)"] {
            assert!(is_numeric(ty), "{ty}");
        }
        for ty in ["Array(Int8)", "IntervalDay", "String", "DateTime64(3)"] {
            assert!(!is_numeric(ty), "{ty}");
        }
    }
}
