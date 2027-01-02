//! 表数据编辑：把界面上暂存的修改生成 UPDATE / INSERT / DELETE 语句。
//! 值都写成字符串字面量，由数据库按列类型转换（PostgreSQL 的未定类型字面量、MySQL 和 SQLite 的隐式转换）。

use std::collections::{HashMap, HashSet};
use std::io::Read;

use serde::Deserialize;

use crate::core::db::{DbKind, hex_upper, parse_hex};

/// 从文件载入的二进制值最大字节数。
pub const MAX_FILE_BYTES: u64 = 64 << 20;
/// 预览 SQL 时文件内容只写出开头这些字节。
const PREVIEW_FILE_BYTES: usize = 32;

/// 修改后的值。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "lowercase")]
pub enum Value {
    Null,
    Text(String),
    /// 列的默认值：新增行时不写这一列，修改时写 DEFAULT。
    Default,
    /// 从文件载入的二进制值，生成语句时读取文件。
    File(FileValue),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FileValue {
    pub path: String,
}

/// 原来的值，和查询结果的格式一样：null、文本或二进制预览。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Original {
    Text(String),
    Bin { hex: String, len: usize },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KeyPart {
    pub column: String,
    pub value: Option<Original>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Assign {
    pub column: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Change {
    Update { key: Vec<KeyPart>, set: Vec<Assign> },
    Insert { values: Vec<Assign> },
    Delete { key: Vec<KeyPart> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmlError {
    /// 定位行用的二进制值只有开头部分，无法写出完整的条件。
    KeyTruncated(String),
    NoKey,
    /// 读取要载入的文件失败。
    File {
        path: String,
        message: String,
    },
    /// 要载入的文件超过 MAX_FILE_BYTES。
    FileTooLarge(String),
}

/// 要修改的表。
pub struct Target<'a> {
    pub kind: DbKind,
    pub database: &'a str,
    pub schema: &'a str,
    pub table: &'a str,
    /// MySQL 的反斜杠是否为转义字符（sql_mode 没有 NO_BACKSLASH_ESCAPES 时）。
    pub backslash_escapes: bool,
    /// 列的默认值表达式。SQLite 不支持 `SET 列 = DEFAULT`，修改为默认值时直接写表达式。
    pub defaults: &'a HashMap<String, Option<String>>,
    /// MySQL 的 BIT 列，写入的数字不加引号；加了引号会按字符编码存进去。
    pub bits: &'a HashSet<String>,
    /// 各列的类型。ClickHouse 用来写默认值和 Map，SQL Server 用来写回 hierarchyid 和空间类型。
    pub types: &'a HashMap<String, String>,
    /// 只用于预览：文件内容只写出开头部分。
    pub preview: bool,
}

impl Target<'_> {
    fn ident(&self, name: &str) -> String {
        self.kind.quote_ident(name)
    }

    fn text(&self, s: &str) -> String {
        text_literal(self.kind, s, self.backslash_escapes)
    }

    fn bin(&self, hex: &str) -> String {
        bin_literal(self.kind, hex)
    }

    fn assigned(&self, a: &Assign) -> Result<String, DmlError> {
        Ok(match &a.value {
            Value::Null => "NULL".into(),
            Value::Text(s) if self.bits.contains(&a.column) => {
                bit_literal(s).unwrap_or_else(|| self.text(s))
            }
            Value::Text(s) => self.typed_text(&a.column, s),
            Value::Default if self.kind == DbKind::Sqlite => self
                .defaults
                .get(&a.column)
                .cloned()
                .flatten()
                .unwrap_or_else(|| "NULL".into()),
            // UPDATE 里不能写 DEFAULT，新增行时不写这一列。
            Value::Default if self.kind == DbKind::Clickhouse => self
                .defaults
                .get(&a.column)
                .cloned()
                .flatten()
                .unwrap_or_else(|| {
                    let ty = self.type_of(&a.column);
                    format!("defaultValueOfTypeName({})", self.text(ty))
                }),
            Value::Default => "DEFAULT".into(),
            Value::File(f) => self.file(&f.path)?,
        })
    }

    fn type_of(&self, column: &str) -> &str {
        self.types.get(column).map_or("", String::as_str)
    }

    fn typed_text(&self, column: &str, s: &str) -> String {
        typed_literal(self.kind, self.type_of(column), s, self.backslash_escapes)
    }

    /// UPDATE 里的值。ClickHouse 的文本不能直接转换成 Map，用 values 表函数解析。
    fn updated(&self, a: &Assign) -> Result<String, DmlError> {
        let ty = self.type_of(&a.column);
        let v = self.assigned(a)?;
        Ok(
            if matches!(a.value, Value::Text(_)) && ty.contains("Map(") {
                format!(
                    "(SELECT x FROM values({}, ({v})))",
                    self.text(&format!("x {ty}"))
                )
            } else {
                v
            },
        )
    }

    fn file(&self, path: &str) -> Result<String, DmlError> {
        let err = |e: std::io::Error| DmlError::File {
            path: path.to_string(),
            message: e.to_string(),
        };
        let len = std::fs::metadata(path).map_err(err)?.len();
        if len > MAX_FILE_BYTES {
            return Err(DmlError::FileTooLarge(path.to_string()));
        }
        if !self.preview {
            return Ok(self.bin(&hex_upper(&std::fs::read(path).map_err(err)?)));
        }
        let mut head = vec![0; PREVIEW_FILE_BYTES.min(len as usize)];
        std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .map_err(err)?;
        let lit = self.bin(&hex_upper(&head));
        Ok(if head.len() as u64 == len {
            lit
        } else {
            format!("{lit} /* … {len} bytes */")
        })
    }

    /// 读取一行里某一列的值。
    pub fn select_value(&self, key: &[KeyPart], column: &str) -> Result<String, DmlError> {
        self.select_row(key, &[column])
    }

    /// 读取一行里的几列。
    pub fn select_row(&self, key: &[KeyPart], columns: &[&str]) -> Result<String, DmlError> {
        let table = self.kind.qualified(self.database, self.schema, self.table);
        let cols = columns
            .iter()
            .map(|c| self.ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "SELECT {cols} FROM {table} WHERE {}",
            self.condition(key)?
        ))
    }

    /// 符合其中任意一个键。
    fn any_of(&self, keys: &[&[KeyPart]]) -> Result<String, DmlError> {
        if let [key] = keys {
            return self.condition(key);
        }
        let parts = keys
            .iter()
            .map(|k| Ok(format!("({})", self.condition(k)?)))
            .collect::<Result<Vec<_>, DmlError>>()?;
        Ok(parts.join(" OR "))
    }

    /// 用一条语句删除几个键的行（ClickHouse 的轻量删除）。
    pub fn delete_many(&self, keys: &[&[KeyPart]]) -> Result<String, DmlError> {
        Ok(format!(
            "DELETE FROM {} WHERE {}",
            self.kind.qualified(self.database, self.schema, self.table),
            self.any_of(keys)?
        ))
    }

    /// 轻量删除用不了时（旧版本、不支持的引擎、表上有投影）改用的删除语句，在后台完成。
    pub fn delete_mutation(&self, keys: &[&[KeyPart]]) -> Result<String, DmlError> {
        Ok(format!(
            "ALTER TABLE {} DELETE WHERE {}",
            self.kind.qualified(self.database, self.schema, self.table),
            self.any_of(keys)?
        ))
    }

    /// 一次数出几处修改或删除各影响几行，每个键一列（ClickHouse）。
    pub fn count_many(&self, keys: &[&[KeyPart]]) -> Result<String, DmlError> {
        let conditions = keys
            .iter()
            .map(|k| self.condition(k))
            .collect::<Result<Vec<_>, _>>()?;
        let list = |head: &str, sep: &str| {
            let items: Vec<String> = conditions.iter().map(|c| format!("{head}({c})")).collect();
            items.join(sep)
        };
        Ok(format!(
            "SELECT {} FROM {} WHERE {}",
            list("countIf", ", "),
            self.kind.qualified(self.database, self.schema, self.table),
            list("", " OR ")
        ))
    }

    /// 把几条修改语句合并成一个变更，按顺序生效（ClickHouse）。stmts 是 [`Target::statement`] 生成的。
    pub fn merge_updates(&self, stmts: &[String]) -> String {
        let table = self.kind.qualified(self.database, self.schema, self.table);
        let head = format!("ALTER TABLE {table} ");
        let parts: Vec<&str> = stmts
            .iter()
            .map(|s| s.strip_prefix(&head).unwrap_or(s))
            .collect();
        format!("{head}{}", parts.join(", "))
    }

    fn condition(&self, key: &[KeyPart]) -> Result<String, DmlError> {
        if key.is_empty() {
            return Err(DmlError::NoKey);
        }
        let parts = key
            .iter()
            .map(|k| {
                let col = self.ident(&k.column);
                Ok(match &k.value {
                    None => format!("{col} IS NULL"),
                    // Oracle 的空字符串就是 NULL，等号永远不成立。
                    Some(Original::Text(s)) if s.is_empty() && self.kind == DbKind::Oracle => {
                        format!("{col} IS NULL")
                    }
                    // NaN 和自己不相等。
                    Some(Original::Text(s))
                        if self.type_of(&k.column).contains("Float")
                            && s.trim_start_matches(['-', '+']).eq_ignore_ascii_case("nan") =>
                    {
                        format!("isNaN({col})")
                    }
                    Some(Original::Text(s)) => {
                        format!("{col} = {}", self.typed_text(&k.column, s))
                    }
                    Some(Original::Bin { hex, len }) if hex.len() == len * 2 => {
                        format!("{col} = {}", self.bin(hex))
                    }
                    Some(Original::Bin { .. }) => {
                        return Err(DmlError::KeyTruncated(k.column.clone()));
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(parts.join(" AND "))
    }

    pub fn statement(&self, change: &Change) -> Result<String, DmlError> {
        let table = self.kind.qualified(self.database, self.schema, self.table);
        Ok(match change {
            Change::Update { key, set } => {
                let set = set
                    .iter()
                    .map(|a| Ok(format!("{} = {}", self.ident(&a.column), self.updated(a)?)))
                    .collect::<Result<Vec<_>, DmlError>>()?
                    .join(", ");
                if self.kind == DbKind::Clickhouse {
                    return Ok(format!(
                        "ALTER TABLE {table} UPDATE {set} WHERE {}",
                        self.condition(key)?
                    ));
                }
                format!("UPDATE {table} SET {set} WHERE {}", self.condition(key)?)
            }
            Change::Delete { key } => format!("DELETE FROM {table} WHERE {}", self.condition(key)?),
            Change::Insert { values } => {
                let given: Vec<&Assign> = values
                    .iter()
                    .filter(|a| a.value != Value::Default)
                    .collect();
                if given.is_empty() {
                    return Ok(match self.kind {
                        DbKind::Mysql => format!("INSERT INTO {table} () VALUES ()"),
                        DbKind::Oracle | DbKind::Clickhouse => match values.first() {
                            Some(a) => format!(
                                "INSERT INTO {table} ({}) VALUES (DEFAULT)",
                                self.ident(&a.column)
                            ),
                            None => format!("INSERT INTO {table} VALUES (DEFAULT)"),
                        },
                        _ => format!("INSERT INTO {table} DEFAULT VALUES"),
                    });
                }
                let cols = given
                    .iter()
                    .map(|a| self.ident(&a.column))
                    .collect::<Vec<_>>()
                    .join(", ");
                let vals = given
                    .iter()
                    .map(|a| self.assigned(a))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(", ");
                format!("INSERT INTO {table} ({cols}) VALUES ({vals})")
            }
        })
    }
}

/// 能不能用 [`checked_block`] 把多条语句放进一次请求。
pub fn has_checked_block(kind: DbKind) -> bool {
    kind == DbKind::Mssql || kind.plsql()
}

/// 把多条 UPDATE、DELETE 拼成一次请求，依次执行。有一条出错或者不是正好影响一行时停下，整个请求报错。
/// 返回请求的内容和每条语句的起始位置（按字符计）。
pub fn checked_block(kind: DbKind, stmts: &[String]) -> (String, Vec<usize>) {
    let mssql = kind == DbKind::Mssql;
    // 开头要有声明：只写 BEGIN 时可能会当成开始事务。
    let mut out = String::from(if mssql {
        ""
    } else {
        "DECLARE\n  rd_n INT;\nBEGIN\n"
    });
    let mut chars = out.chars().count();
    let mut starts = Vec::with_capacity(stmts.len());
    for sql in stmts {
        starts.push(chars);
        out.push_str(sql);
        let check = if mssql {
            // 违反约束之类的错误不会让批次停下，这时 @@ROWCOUNT 是 0。
            ";\nIF @@ROWCOUNT <> 1 GOTO rd_bad;\n"
        } else {
            ";\nIF SQL%ROWCOUNT <> 1 THEN RAISE_APPLICATION_ERROR(-20999, 'rd_bad'); END IF;\n"
        };
        out.push_str(check);
        chars += sql.chars().count() + check.len();
    }
    out.push_str(if mssql {
        "RETURN;\nrd_bad:\nRAISERROR(N'rd_bad', 16, 1);"
    } else {
        "END;"
    });
    (out, starts)
}

/// 按列类型写的文本字面量。SQL Server 的 hierarchyid、geography、geometry 读出来是路径或 WKT，
/// 写回时转换成原来的类型；`SRID=n;` 开头的 WKT 带着默认值以外的 SRID。其他类型和 [`text_literal`] 一样。
pub fn typed_literal(kind: DbKind, type_name: &str, s: &str, backslash_escapes: bool) -> String {
    let lit = |s: &str| text_literal(kind, s, backslash_escapes);
    if kind != DbKind::Mssql {
        return lit(s);
    }
    let ty = type_name.to_ascii_lowercase();
    match ty.as_str() {
        "hierarchyid" => format!("CAST({} AS hierarchyid)", lit(s)),
        "geography" | "geometry" => {
            let srid = s
                .strip_prefix("SRID=")
                .and_then(|r| r.split_once(';'))
                .and_then(|(n, wkt)| Some((n.parse::<i32>().ok()?, wkt)));
            match srid {
                Some((n, wkt)) => format!("{ty}::STGeomFromText({}, {n})", lit(wkt)),
                None => format!("{ty}::Parse({})", lit(s)),
            }
        }
        _ => lit(s),
    }
}

/// 字符串字面量。backslash_escapes 表示 MySQL 把反斜杠当转义字符。
pub fn text_literal(kind: DbKind, s: &str, backslash_escapes: bool) -> String {
    let mut out = String::with_capacity(s.len() + 3);
    // 不带 N 的文本会按数据库的代码页转换，其他语言的字符会变成问号。
    if kind == DbKind::Mssql {
        out.push('N');
    }
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\'' => out.push_str("''"),
            '\\' if kind == DbKind::Clickhouse => out.push_str("\\\\"),
            '\\' if kind == DbKind::Mysql && backslash_escapes => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// 写入 MySQL BIT 列的值：十进制数字、`0x…` 或 `b'101'`，其他写法返回 None。
pub fn bit_literal(s: &str) -> Option<String> {
    let t = s.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        return Some(t.to_string());
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return parse_hex(hex)
            .filter(|b| !b.is_empty())
            .map(|_| bin_literal(DbKind::Mysql, &hex.to_ascii_uppercase()));
    }
    let bits = t
        .strip_prefix(['b', 'B'])?
        .strip_prefix('\'')?
        .strip_suffix('\'')?;
    (!bits.is_empty() && bits.bytes().all(|b| matches!(b, b'0' | b'1')))
        .then(|| format!("b'{bits}'"))
}

/// 十六进制表示的二进制字面量。
pub fn bin_literal(kind: DbKind, hex: &str) -> String {
    match kind {
        DbKind::Postgres => format!("'\\x{hex}'"),
        DbKind::Oracle => format!("HEXTORAW('{hex}')"),
        // `0x` 后面不能为空。
        DbKind::Dameng if hex.is_empty() => "''".into(),
        DbKind::Dameng | DbKind::Mssql => format!("0x{hex}"),
        DbKind::Clickhouse => format!("unhex('{hex}')"),
        _ => format!("X'{hex}'"),
    }
}

/// 开始和提交事务的语句。
pub fn begin(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Mysql => "START TRANSACTION",
        DbKind::Postgres
        | DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => "BEGIN",
        DbKind::Oracle | DbKind::Dameng => "SET TRANSACTION READ WRITE",
        DbKind::Mssql => "BEGIN TRANSACTION",
    }
}

/// 建保存点的语句。
pub fn savepoint(kind: DbKind, name: &str) -> String {
    if kind == DbKind::Mssql {
        format!("SAVE TRANSACTION {name}")
    } else {
        format!("SAVEPOINT {name}")
    }
}

/// 回到保存点的语句。
pub fn rollback_to(kind: DbKind, name: &str) -> String {
    if kind == DbKind::Mssql {
        format!("ROLLBACK TRANSACTION {name}")
    } else {
        format!("ROLLBACK TO SAVEPOINT {name}")
    }
}

/// 去掉保存点的语句。SQL Server 没有，同名的保存点以最后一个为准。
pub fn release(kind: DbKind, name: &str) -> Option<String> {
    (kind != DbKind::Mssql).then(|| format!("RELEASE SAVEPOINT {name}"))
}

/// SQL Server 开始读取数据的事务。数据库允许快照隔离时，各表的数据是同一时刻的，也不会挡住别人写入；
/// 不允许时只保证每条语句自己一致。
pub const MSSQL_SNAPSHOT: &str = "IF EXISTS (SELECT 1 FROM sys.databases WHERE database_id = DB_ID() \
     AND snapshot_isolation_state = 1) SET TRANSACTION ISOLATION LEVEL SNAPSHOT;\nBEGIN TRANSACTION;";

/// 写进 SQL 文件的 INSERT 能不能一条写多行。Oracle 23ai 以前不支持，
/// 在本程序里执行时由驱动改成数组绑定，不受这个限制。
pub fn multi_row_files(kind: DbKind) -> bool {
    kind != DbKind::Oracle
}

/// 执行顺序：先删除、再修改、最后新增，避免唯一索引冲突。
pub fn ordered(changes: &[Change]) -> Vec<&Change> {
    let rank = |c: &Change| match c {
        Change::Delete { .. } => 0,
        Change::Update { .. } => 1,
        Change::Insert { .. } => 2,
    };
    let mut out: Vec<&Change> = changes.iter().collect();
    out.sort_by_key(|c| rank(c));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target<'a>(kind: DbKind, defaults: &'a HashMap<String, Option<String>>) -> Target<'a> {
        Target {
            kind,
            database: if kind == DbKind::Sqlite {
                "main"
            } else {
                "shop"
            },
            schema: "public",
            table: "users",
            backslash_escapes: true,
            defaults,
            types: NO_TYPES.get_or_init(HashMap::new),
            bits: NO_BITS.get_or_init(HashSet::new),
            preview: false,
        }
    }

    #[test]
    fn clickhouse() {
        let k = DbKind::Clickhouse;
        let text = |s: &str| Value::Text(s.into());
        let set = |column: &str, value| Assign {
            column: column.into(),
            value,
        };
        let part = |column: &str, v: Option<&str>| KeyPart {
            column: column.into(),
            value: v.map(|v| Original::Text(v.into())),
        };
        let types: HashMap<String, String> = [
            ("m", "Map(String, UInt8)"),
            ("f", "Nullable(Float64)"),
            ("a", "String"),
        ]
        .map(|(n, t)| (n.to_string(), t.to_string()))
        .into();
        let defaults = HashMap::from([("a".to_string(), Some("'x'".to_string()))]);
        let t = Target {
            types: &types,
            ..target(k, &defaults)
        };
        let key = vec![
            part("id", Some("1")),
            part("f", Some("nan")),
            part("n", None),
        ];
        let cond = "`id` = '1' AND isNaN(`f`) AND `n` IS NULL";
        let update = Change::Update {
            key: key.clone(),
            set: vec![
                set("a", Value::Default),
                set("f", Value::Default),
                set("m", text("{'k':1}")),
            ],
        };
        assert_eq!(
            t.statement(&update).unwrap(),
            format!(
                "ALTER TABLE `shop`.`users` UPDATE `a` = 'x', \
                 `f` = defaultValueOfTypeName('Nullable(Float64)'), \
                 `m` = (SELECT x FROM values('x Map(String, UInt8)', ('{{''k'':1}}'))) WHERE {cond}"
            )
        );
        assert_eq!(
            t.count_many(&[&key]).unwrap(),
            format!("SELECT countIf({cond}) FROM `shop`.`users` WHERE ({cond})")
        );
        let delete = Change::Delete { key: key.clone() };
        assert_eq!(
            t.statement(&delete).unwrap(),
            format!("DELETE FROM `shop`.`users` WHERE {cond}")
        );
        assert_eq!(
            t.delete_mutation(&[&key]).unwrap(),
            format!("ALTER TABLE `shop`.`users` DELETE WHERE {cond}")
        );
        let insert = Change::Insert {
            values: vec![set("a", Value::Default)],
        };
        assert_eq!(
            t.statement(&insert).unwrap(),
            "INSERT INTO `shop`.`users` (`a`) VALUES (DEFAULT)"
        );
        assert_eq!(text_literal(k, "a\\'b", false), "'a\\\\''b'");
        assert_eq!(bin_literal(k, "00FF"), "unhex('00FF')");
    }

    #[test]
    fn merged_changes() {
        let d = HashMap::new();
        let t = target(DbKind::Clickhouse, &d);
        let (k1, k2) = (key("1"), key("2"));
        assert_eq!(
            t.count_many(&[&k1, &k2]).unwrap(),
            "SELECT countIf(`id` = '1'), countIf(`id` = '2') FROM `shop`.`users` \
             WHERE (`id` = '1') OR (`id` = '2')"
        );
        assert_eq!(
            t.delete_many(&[&k1, &k2]).unwrap(),
            "DELETE FROM `shop`.`users` WHERE (`id` = '1') OR (`id` = '2')"
        );
        assert_eq!(
            t.delete_mutation(&[&k1, &k2]).unwrap(),
            "ALTER TABLE `shop`.`users` DELETE WHERE (`id` = '1') OR (`id` = '2')"
        );
        let stmts = [("1", "x"), ("2", "y")].map(|(id, v)| {
            t.statement(&Change::Update {
                key: key(id),
                set: vec![set("a", Value::Text(v.into()))],
            })
            .unwrap()
        });
        assert_eq!(
            t.merge_updates(&stmts),
            "ALTER TABLE `shop`.`users` UPDATE `a` = 'x' WHERE `id` = '1', \
             UPDATE `a` = 'y' WHERE `id` = '2'"
        );

        let list = ["UPDATE 中".to_string(), "UPDATE b".to_string()];
        assert_eq!(
            checked_block(DbKind::Mssql, &list).0,
            "UPDATE 中;\nIF @@ROWCOUNT <> 1 GOTO rd_bad;\n\
             UPDATE b;\nIF @@ROWCOUNT <> 1 GOTO rd_bad;\n\
             RETURN;\nrd_bad:\nRAISERROR(N'rd_bad', 16, 1);"
        );
        for kind in [DbKind::Oracle, DbKind::Dameng] {
            let (sql, starts) = checked_block(kind, &list);
            let second: String = sql.chars().skip(starts[1]).collect();
            assert!(second.starts_with("UPDATE b;"), "{sql}");
            assert!(sql.starts_with("DECLARE\n") && sql.ends_with("END IF;\nEND;"));
        }
        assert!(!has_checked_block(DbKind::Mysql) && !has_checked_block(DbKind::Sqlite));
    }

    static NO_TYPES: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    static NO_BITS: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();

    #[test]
    fn mssql_literals() {
        let k = DbKind::Mssql;
        assert_eq!(text_literal(k, "中'文\\", true), "N'中''文\\'");
        assert_eq!(bin_literal(k, "00FF"), "0x00FF");
        assert_eq!(bin_literal(k, ""), "0x");
        for (ty, v, want) in [
            ("hierarchyid", "/1/2/", "CAST(N'/1/2/' AS hierarchyid)"),
            (
                "geography",
                "POINT (20 10)",
                "geography::Parse(N'POINT (20 10)')",
            ),
            (
                "geometry",
                "SRID=3857;POINT (20 10)",
                "geometry::STGeomFromText(N'POINT (20 10)', 3857)",
            ),
            ("nvarchar(20)", "SRID=1;x", "N'SRID=1;x'"),
            ("[dbo].[geometry]", "x", "N'x'"),
        ] {
            assert_eq!(typed_literal(k, ty, v, true), want);
        }
    }

    #[test]
    fn bit_values() {
        assert_eq!(bit_literal(" 5 ").as_deref(), Some("5"));
        assert_eq!(bit_literal("0x0a").as_deref(), Some("X'0A'"));
        assert_eq!(bit_literal("b'101'").as_deref(), Some("b'101'"));
        for s in ["", "x", "0x", "0xg1", "b'12'", "b''", "1; DROP"] {
            assert_eq!(bit_literal(s), None, "{s}");
        }
    }

    fn key(id: &str) -> Vec<KeyPart> {
        vec![KeyPart {
            column: "id".into(),
            value: Some(Original::Text(id.into())),
        }]
    }

    fn set(col: &str, value: Value) -> Assign {
        Assign {
            column: col.into(),
            value,
        }
    }

    #[test]
    fn update_quotes_and_escapes() {
        let d = HashMap::new();
        let c = Change::Update {
            key: key("1"),
            set: vec![
                set("name", Value::Text("O'Re\\illy".into())),
                set("note", Value::Null),
            ],
        };
        assert_eq!(
            target(DbKind::Mysql, &d).statement(&c).unwrap(),
            "UPDATE `shop`.`users` SET `name` = 'O''Re\\\\illy', `note` = NULL WHERE `id` = '1'"
        );
        assert_eq!(
            target(DbKind::Postgres, &d).statement(&c).unwrap(),
            "UPDATE \"public\".\"users\" SET \"name\" = 'O''Re\\illy', \"note\" = NULL WHERE \"id\" = '1'"
        );
        let mut t = target(DbKind::Mysql, &d);
        t.backslash_escapes = false;
        assert!(t.statement(&c).unwrap().contains("'O''Re\\illy'"));
    }

    #[test]
    fn default_values() {
        let mut d = HashMap::new();
        d.insert("created".to_string(), Some("CURRENT_TIMESTAMP".to_string()));
        let c = Change::Update {
            key: key("1"),
            set: vec![set("created", Value::Default), set("x", Value::Default)],
        };
        assert_eq!(
            target(DbKind::Sqlite, &d).statement(&c).unwrap(),
            "UPDATE \"users\" SET \"created\" = CURRENT_TIMESTAMP, \"x\" = NULL WHERE \"id\" = '1'"
        );
        assert!(
            target(DbKind::Mysql, &d)
                .statement(&c)
                .unwrap()
                .contains("`created` = DEFAULT")
        );

        let insert = Change::Insert {
            values: vec![
                set("id", Value::Default),
                set("name", Value::Text("张三".into())),
            ],
        };
        assert_eq!(
            target(DbKind::Postgres, &d).statement(&insert).unwrap(),
            "INSERT INTO \"public\".\"users\" (\"name\") VALUES ('张三')"
        );
        let empty = Change::Insert {
            values: vec![set("id", Value::Default)],
        };
        assert_eq!(
            target(DbKind::Mysql, &d).statement(&empty).unwrap(),
            "INSERT INTO `shop`.`users` () VALUES ()"
        );
        assert_eq!(
            target(DbKind::Sqlite, &d).statement(&empty).unwrap(),
            "INSERT INTO \"users\" DEFAULT VALUES"
        );
    }

    #[test]
    fn keys() {
        let d = HashMap::new();
        let bin = |hex: &str, len| Change::Delete {
            key: vec![
                KeyPart {
                    column: "a".into(),
                    value: Some(Original::Bin {
                        hex: hex.into(),
                        len,
                    }),
                },
                KeyPart {
                    column: "b".into(),
                    value: None,
                },
            ],
        };
        assert_eq!(
            target(DbKind::Mysql, &d)
                .statement(&bin("DEAD", 2))
                .unwrap(),
            "DELETE FROM `shop`.`users` WHERE `a` = X'DEAD' AND `b` IS NULL"
        );
        assert!(
            target(DbKind::Postgres, &d)
                .statement(&bin("DEAD", 2))
                .unwrap()
                .contains("\"a\" = '\\xDEAD'")
        );
        assert_eq!(
            target(DbKind::Mysql, &d).statement(&bin("DEAD", 100)),
            Err(DmlError::KeyTruncated("a".into()))
        );
        assert_eq!(
            target(DbKind::Mysql, &d).statement(&Change::Delete { key: vec![] }),
            Err(DmlError::NoKey)
        );
    }

    #[test]
    fn file_values() {
        let d = HashMap::new();
        let dir = std::env::temp_dir().join(format!("rdata-dml-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.bin");
        std::fs::write(&small, [0xde, 0xad, 0xbe, 0xef]).unwrap();
        let big = dir.join("big.bin");
        std::fs::write(&big, vec![0xab; 100]).unwrap();
        let file = |p: &std::path::Path| Change::Update {
            key: key("1"),
            set: vec![set(
                "data",
                Value::File(FileValue {
                    path: p.display().to_string(),
                }),
            )],
        };

        assert_eq!(
            target(DbKind::Mysql, &d).statement(&file(&small)).unwrap(),
            "UPDATE `shop`.`users` SET `data` = X'DEADBEEF' WHERE `id` = '1'"
        );
        assert!(
            target(DbKind::Postgres, &d)
                .statement(&file(&small))
                .unwrap()
                .contains("\"data\" = '\\xDEADBEEF'")
        );
        let full = target(DbKind::Sqlite, &d).statement(&file(&big)).unwrap();
        assert!(full.contains(&"AB".repeat(100)));
        let mut t = target(DbKind::Sqlite, &d);
        t.preview = true;
        let short = t.statement(&file(&big)).unwrap();
        assert!(short.contains(&format!("X'{}' /* … 100 bytes */", "AB".repeat(32))));
        assert!(matches!(
            t.statement(&file(&dir.join("missing.bin"))),
            Err(DmlError::File { .. })
        ));

        let v: Value = serde_json::from_value(
            serde_json::json!({ "t": "file", "v": { "path": "a.bin", "len": 3, "hex": "00" } }),
        )
        .unwrap();
        assert_eq!(
            v,
            Value::File(FileValue {
                path: "a.bin".into()
            })
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn select_value() {
        let d = HashMap::new();
        assert_eq!(
            target(DbKind::Mysql, &d)
                .select_value(&key("7"), "avatar")
                .unwrap(),
            "SELECT `avatar` FROM `shop`.`users` WHERE `id` = '7'"
        );
        assert_eq!(
            target(DbKind::Postgres, &d)
                .select_row(&key("7"), &["id", "na\"me"])
                .unwrap(),
            "SELECT \"id\", \"na\"\"me\" FROM \"public\".\"users\" WHERE \"id\" = '7'"
        );
    }

    #[test]
    fn order_and_json() {
        let changes: Vec<Change> = serde_json::from_value(serde_json::json!([
            { "op": "insert", "values": [{ "column": "id", "value": { "t": "default" } }] },
            { "op": "update", "key": [{ "column": "id", "value": "1" }], "set": [{ "column": "n", "value": { "t": "text", "v": "x" } }] },
            { "op": "delete", "key": [{ "column": "id", "value": { "hex": "00", "len": 1 } }] },
        ]))
        .unwrap();
        let ops: Vec<_> = ordered(&changes)
            .iter()
            .map(|c| match c {
                Change::Delete { .. } => "delete",
                Change::Update { .. } => "update",
                Change::Insert { .. } => "insert",
            })
            .collect();
        assert_eq!(ops, ["delete", "update", "insert"]);
    }
}
