//! 表结构转换：把源表的定义转换成目标数据库的定义。
//! 同类型数据库之间只改名称；不同类型时映射类型、转换默认值，去掉目标数据库表达不了的部分并给出提示。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::type_map::{Family, base_name, family, map_type, mysql_unindexable, precision};
use crate::core::db::DbKind;
use crate::core::export::is_number;
use crate::core::schema::{IndexPart, TableDef, strip_parens};
use crate::core::sql::dml::text_literal;
use crate::core::sql::tsql::Tokens;
use crate::core::sql::{design, partition};
use crate::i18n::Msg;

/// 目标对象名的大小写。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameCase {
    #[default]
    Keep,
    Lower,
    Upper,
}

impl NameCase {
    pub fn apply(self, s: &str) -> String {
        match self {
            NameCase::Keep => s.to_string(),
            NameCase::Lower => s.to_lowercase(),
            NameCase::Upper => s.to_uppercase(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ConvertOptions {
    pub name_case: NameCase,
    pub indexes: bool,
    pub foreign_keys: bool,
    /// 目标与源同类型、可以沿用读取时的索引定义原文（保留部分索引、ON ONLY 等写法）：
    /// PostgreSQL 换了模式和表名也可以；SQLite 要求同名、在同一个库里。
    pub keep_index_sql: bool,
    /// 达梦两边的字符集不同：按字节算长度的文本列改成按字符算。
    pub char_length: bool,
}

/// 源列和目标列的对应关系，界面上显示，导入数据时按它取值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMap {
    pub name: String,
    pub target: String,
    pub source_type: String,
    pub target_type: String,
    pub exact: bool,
    /// 复制这一列的数据；目标是生成列时不能写入。
    pub copy: bool,
}

#[derive(Debug, Clone)]
pub struct Converted {
    pub table: TableDef,
    pub columns: Vec<ColumnMap>,
    pub warnings: Vec<Msg>,
}

/// 转换一张表。overrides 是用户指定的目标类型（按源列名）；tables 把源表名换成目标表名，用于外键；
/// used 是目标里已经用掉的索引和约束名（小写），转换时去重并加入新名称。
#[allow(clippy::too_many_arguments)]
pub fn convert_table(
    from: DbKind,
    to: DbKind,
    t: &TableDef,
    target_name: &str,
    opts: &ConvertOptions,
    overrides: &HashMap<String, String>,
    tables: &dyn Fn(&str) -> String,
    used: &mut HashSet<String>,
) -> Converted {
    let same = from == to;
    let case = opts.name_case;
    let mut warnings = Vec::new();
    let mut out = t.clone();
    out.name = target_name.to_string();
    let col_name = |n: &str| case.apply(n);

    let single_pk = (t.primary_key.len() == 1).then(|| t.primary_key[0].as_str());
    let mut maps = Vec::with_capacity(t.columns.len());
    for (src, c) in t.columns.iter().zip(out.columns.iter_mut()) {
        let source_type = c.data_type.clone();
        c.name = col_name(&c.name);
        c.orig.clear();
        if from == DbKind::Postgres && c.default.trim_start().starts_with("nextval(") {
            c.auto_increment = true;
            c.default.clear();
        }
        let is_pk = single_pk == Some(src.name.as_str());
        // SQLite 的 INTEGER PRIMARY KEY 是 rowid 的别名，不写值时自动编号。
        if from == DbKind::Sqlite && !same && is_pk && c.data_type.eq_ignore_ascii_case("integer") {
            c.auto_increment = true;
        }
        let mut exact = true;
        match overrides.get(&src.name).filter(|s| !s.trim().is_empty()) {
            Some(ty) => c.data_type = ty.trim().to_string(),
            None if !same => {
                let m = map_type(from, to, &c.data_type);
                c.data_type = m.data_type;
                exact = m.exact;
            }
            None if opts.char_length => {
                if let Some(ty) = by_chars(&c.data_type) {
                    c.data_type = ty;
                }
            }
            None => {}
        }
        // Oracle 的 DEFAULT ON NULL：写入 NULL 时也用默认值，其他数据库没有。
        if from == DbKind::Oracle && !same {
            let d = c.default.trim();
            if let Some(head) = d.get(..7)
                && head.eq_ignore_ascii_case("ON NULL")
            {
                c.default = d[7..].trim_start().to_string();
            }
        }
        if !same {
            if !c.generated.trim().is_empty() {
                warnings.push(msg!(
                    "transfer.warn.generated",
                    "生成列 {column} 改为普通列，复制计算好的值",
                    column = &c.name
                ));
                c.generated.clear();
                c.stored = false;
            }
            if !c.default.trim().is_empty() {
                match convert_default(from, to, &c.default, &c.data_type) {
                    Some(d) => c.default = d,
                    None => {
                        warnings.push(msg!(
                            "transfer.warn.default",
                            "列 {column} 的默认值 {value} 无法转换，已去掉",
                            column = &c.name,
                            value = c.default.trim()
                        ));
                        c.default.clear();
                    }
                }
            }
            if !c.on_update.trim().is_empty() {
                warnings.push(msg!(
                    "transfer.warn.onUpdate",
                    "列 {column} 的 ON UPDATE 已去掉",
                    column = &c.name
                ));
                c.on_update.clear();
            }
            c.charset.clear();
            c.collation.clear();
        }
        if c.auto_increment {
            match to {
                DbKind::Postgres
                    if family(to, &c.data_type) != Family::Integer
                        || base_name(&c.data_type) == "numeric" =>
                {
                    c.data_type = "bigint".into();
                    exact = false;
                }
                DbKind::Oracle
                    if !matches!(family(to, &c.data_type), Family::Integer | Family::Numeric) =>
                {
                    c.data_type = "NUMBER(19)".into();
                    exact = false;
                }
                // 自增列只能是 INT、BIGINT 和没有小数的 DECIMAL。
                DbKind::Dameng if !same => {
                    let ty = match base_name(&c.data_type).as_str() {
                        "int" | "bigint" => None,
                        "tinyint" | "smallint" => Some("INT"),
                        "decimal" if c.data_type.replace(' ', "").ends_with(",0)") => None,
                        _ => {
                            exact = false;
                            Some("BIGINT")
                        }
                    };
                    if let Some(ty) = ty {
                        c.data_type = ty.into();
                    }
                }
                // 标识列只能是整数和没有小数的 decimal，不能有默认值，也不能为空。
                DbKind::Mssql if !same => {
                    let ok = match base_name(&c.data_type).as_str() {
                        "tinyint" | "smallint" | "int" | "bigint" => true,
                        "decimal" | "numeric" => {
                            let ty = c.data_type.replace(' ', "");
                            ty.ends_with(",0)") || !ty.contains(',')
                        }
                        _ => false,
                    };
                    if !ok {
                        c.data_type = "bigint".into();
                        exact = false;
                    }
                    c.default.clear();
                    c.not_null = true;
                }
                DbKind::Sqlite if !same => {
                    if is_pk {
                        c.data_type = "INTEGER".into();
                    } else {
                        c.auto_increment = false;
                    }
                }
                _ => {}
            }
        }
        maps.push(ColumnMap {
            name: src.name.clone(),
            target: c.name.clone(),
            source_type,
            target_type: c.data_type.clone(),
            exact,
            copy: c.generated.trim().is_empty() && !design::row_version(to, &c.data_type),
        });
    }
    // SQL Server 一张表只能有一个标识列。
    if to == DbKind::Mssql && !same {
        let identities = out.columns.iter_mut().filter(|c| c.auto_increment);
        identities.skip(1).for_each(|c| c.auto_increment = false);
    }
    let map_col = |n: &String| col_name(n);
    out.primary_key = t.primary_key.iter().map(map_col).collect();
    // SQLite 允许主键列为 NULL，其他数据库的主键列必须 NOT NULL。
    if to != DbKind::Sqlite {
        for c in out
            .columns
            .iter_mut()
            .filter(|c| out.primary_key.contains(&c.name))
        {
            c.not_null = true;
        }
    }

    // 索引
    let keep_sql = opts.keep_index_sql && same && from != DbKind::Mysql && case == NameCase::Keep;
    if !opts.indexes {
        out.indexes.clear();
    }
    let mut indexes = Vec::new();
    for mut idx in std::mem::take(&mut out.indexes) {
        // 带 WHERE 的部分索引只能按原来的定义建；去掉条件的唯一索引会拒绝原本允许的行。
        let partial = from != DbKind::Mysql
            && idx
                .sql
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w.eq_ignore_ascii_case("WHERE"));
        if !same {
            // 达梦的聚集索引只影响存放顺序，建成普通索引。
            if from == DbKind::Dameng && idx.kind == "CLUSTER"
                || from == DbKind::Mssql && idx.kind == "CLUSTERED"
            {
                idx.kind.clear();
            }
            let expr = idx.columns.iter().any(|p| !p.expr.trim().is_empty());
            // 这些类型的列不能建普通索引。
            let unindexable: &[&str] = match to {
                DbKind::Mysql => &["json"],
                DbKind::Mssql => &["xml", "geometry", "geography", "json"],
                _ => &[],
            };
            let json = idx.columns.iter().any(|p| {
                out.columns.iter().any(|c| {
                    c.name == col_name(&p.column)
                        && unindexable.contains(&base_name(&c.data_type).as_str())
                })
            });
            if !idx.kind.is_empty() || expr || partial || json {
                warnings.push(msg!(
                    "transfer.warn.index",
                    "索引 {name} 无法转换，已去掉",
                    name = &idx.name
                ));
                continue;
            }
            idx.method.clear();
            if to != DbKind::Mysql {
                idx.columns.iter_mut().for_each(|p| p.length = None);
            }
        }
        for p in idx.columns.iter_mut() {
            p.column = col_name(&p.column);
        }
        let original = idx.name.clone();
        if idx.name.trim().is_empty() && !(to == DbKind::Sqlite && idx.constraint) {
            let cols: Vec<&str> = idx.columns.iter().map(|p| p.column.as_str()).collect();
            idx.name = format!(
                "{target_name}_{}_{}",
                cols.join("_"),
                if idx.unique { "key" } else { "idx" }
            );
        } else {
            idx.name = case.apply(&idx.name);
        }
        // SQL Server 的索引名只要在表里不重复，约束名在模式里不能重复。
        if to != DbKind::Mysql && !idx.name.is_empty() && (to != DbKind::Mssql || idx.constraint) {
            idx.name = unique_name(&idx.name, used);
        }
        if !idx.attach_to.is_empty() {
            idx.attach_to = case.apply(&idx.attach_to);
        }
        // PostgreSQL 建索引时会把定义里的表名和索引名换成目标的，改了名也能按定义建；
        // SQL Server 的列存储、XML、空间索引照原文建，改了名就不能用。
        let verbatim = to == DbKind::Mssql && same && design::verbatim_index(&idx);
        let renamed = idx.name != original || target_name != t.name;
        if !(keep_sql && (to == DbKind::Postgres || (to == DbKind::Mssql && !verbatim) || !renamed))
        {
            if partial || verbatim {
                warnings.push(msg!(
                    "transfer.warn.index",
                    "索引 {name} 无法转换，已去掉",
                    name = &original
                ));
                continue;
            }
            idx.sql.clear();
        }
        // SQL Server 的唯一索引里只允许一个 NULL，其他数据库不限制：不包括有 NULL 的行。
        if to == DbKind::Mssql && !same && idx.unique {
            let nullable: Vec<String> = idx
                .columns
                .iter()
                .filter(|p| {
                    let col = out.columns.iter().find(|c| c.name == p.column);
                    col.is_some_and(|c| !c.not_null)
                })
                .map(|p| format!("{} IS NOT NULL", to.quote_ident(&p.column)))
                .collect();
            if !nullable.is_empty() {
                // 建索引时只取列清单后面的部分。
                idx.sql = format!(
                    "CREATE UNIQUE INDEX i ON t (c) WHERE {}",
                    nullable.join(" AND ")
                );
                idx.constraint = false;
            }
        }
        indexes.push(idx);
    }
    out.indexes = indexes;

    // MySQL 不能整列索引 TEXT、BLOB，SQL Server 不能索引 max 类型：主键和索引里的这类列改成有长度的类型。
    let long = |ty: &str| match to {
        DbKind::Mysql => mysql_unindexable(ty),
        _ => {
            ty.to_ascii_lowercase().ends_with("(max)")
                || matches!(base_name(ty).as_str(), "text" | "ntext" | "image")
        }
    };
    if matches!(to, DbKind::Mysql | DbKind::Mssql) && !same {
        let keyed: HashSet<String> = out
            .primary_key
            .iter()
            .cloned()
            .chain(
                out.indexes
                    .iter()
                    .flat_map(|i| i.columns.iter().map(|p| p.column.clone())),
            )
            .chain(
                out.foreign_keys
                    .iter()
                    .flat_map(|f| f.columns.iter().map(map_col)),
            )
            .collect();
        for (c, m) in out.columns.iter_mut().zip(maps.iter_mut()) {
            if keyed.contains(&c.name) && long(&c.data_type) && !overrides.contains_key(&m.name) {
                let b = base_name(&c.data_type);
                c.data_type = if b.ends_with("blob") || matches!(b.as_str(), "varbinary" | "image")
                {
                    "varbinary(255)"
                } else if to == DbKind::Mssql {
                    "nvarchar(255)"
                } else {
                    "varchar(255)"
                }
                .into();
                m.target_type = c.data_type.clone();
                m.exact = false;
            }
        }
    }

    // MySQL 的自增列必须是某个索引的第一列，一张表只能有一个。
    if to == DbKind::Mysql {
        let mut seen = false;
        for c in out.columns.iter_mut().filter(|c| c.auto_increment) {
            let keyed = out.primary_key.first() == Some(&c.name)
                || out
                    .indexes
                    .iter()
                    .any(|i| i.columns.first().is_some_and(|p| p.column == c.name));
            if seen || !keyed {
                c.auto_increment = false;
            }
            seen |= c.auto_increment;
        }
    }

    // Oracle 的主键列和唯一约束已经带索引，再建同样的索引会报错。
    if to == DbKind::Oracle && !same {
        let pk = out.primary_key.clone();
        let mut seen: Vec<Vec<String>> = vec![pk];
        out.indexes.retain(|i| {
            let cols: Vec<String> = i.columns.iter().map(|p| p.column.clone()).collect();
            let fresh = !seen.contains(&cols);
            if fresh {
                seen.push(cols);
            }
            fresh
        });
    }

    // 达梦同样的列上只能有一个普通索引，和主键、唯一索引重复的可以建。
    if to == DbKind::Dameng && !same {
        let mut seen: Vec<Vec<IndexPart>> = Vec::new();
        out.indexes.retain(|i| {
            let fresh = i.unique || !seen.contains(&i.columns);
            if fresh && !i.unique {
                seen.push(i.columns.clone());
            }
            fresh
        });
    }

    if !same || target_name != t.name {
        out.primary_key_name.clear();
    } else if !out.primary_key_name.is_empty() && to != DbKind::Mysql {
        used.insert(out.primary_key_name.to_lowercase());
    }

    // 外键
    if !opts.foreign_keys {
        out.foreign_keys.clear();
    }
    let mut fks = Vec::new();
    for mut fk in std::mem::take(&mut out.foreign_keys) {
        if !same && !fk.ref_schema.is_empty() {
            warnings.push(msg!(
                "transfer.warn.foreignKey",
                "外键 {name} 引用其他数据库的表，已去掉",
                name = &fk.name
            ));
            continue;
        }
        fk.columns = fk.columns.iter().map(map_col).collect();
        fk.ref_columns = fk.ref_columns.iter().map(map_col).collect();
        if fk.ref_schema.is_empty() {
            fk.ref_table = tables(&fk.ref_table);
        }
        if !same {
            for (clause, rule) in [
                ("ON UPDATE", &mut fk.on_update),
                ("ON DELETE", &mut fk.on_delete),
            ] {
                let r = rule.trim().to_ascii_uppercase();
                let supported = match to {
                    DbKind::Mysql => r != "SET DEFAULT",
                    // 没有 ON UPDATE，删除时只有级联和置空；不写就是拒绝。
                    DbKind::Oracle => {
                        clause == "ON DELETE" && matches!(r.as_str(), "CASCADE" | "SET NULL")
                    }
                    DbKind::Mssql => r != "RESTRICT",
                    _ => true,
                };
                if r.is_empty() || supported {
                    continue;
                }
                if !matches!(r.as_str(), "NO ACTION" | "RESTRICT") {
                    warnings.push(msg!(
                        "transfer.warn.fkRule",
                        "外键 {name} 的 {rule} 规则目标数据库不支持，已去掉",
                        name = &fk.name,
                        rule = format!("{clause} {r}")
                    ));
                }
                rule.clear();
            }
        }
        let original = fk.name.clone();
        fk.name = case.apply(&fk.name);
        if !fk.name.is_empty()
            && (matches!(to, DbKind::Mysql | DbKind::Mssql)
                || to.plsql()
                || (same && target_name != t.name))
        {
            fk.name = unique_name(&fk.name, used);
        }
        if partition::reference(&out.partition_by) == Some(original.as_str()) {
            out.partition_by = design::rename_reference(&out.partition_by, &original, &fk.name);
        }
        fks.push(fk);
    }
    out.foreign_keys = fks;
    if same && to.plsql() {
        if out.foreign_keys.is_empty() && partition::reference(&out.partition_by).is_some() {
            out.partition_by.clear();
            warnings.push(msg!(
                "transfer.warn.referencePartition",
                "没有传输外键，按外键引用父表的分区无法保留，已建成普通表"
            ));
        }
        // 分区键写在分区子句里，列名改了大小写时一起改。
        for (src, c) in t.columns.iter().zip(&out.columns) {
            if src.name == c.name {
                continue;
            }
            let (from, name) = (to.quote_ident(&src.name), to.quote_ident(&c.name));
            out.partition_by = out.partition_by.replace(&from, &name);
            for i in &mut out.indexes {
                i.partition = i.partition.replace(&from, &name);
            }
            out.primary_key_partition = out.primary_key_partition.replace(&from, &name);
        }
    }

    // 检查约束的表达式是数据库的方言，不同类型之间不转换。
    if !same {
        for ck in out.checks.drain(..) {
            warnings.push(msg!(
                "transfer.warn.check",
                "检查约束 {name} 已去掉",
                name = &ck.name
            ));
        }
        for x in out.exclusions.drain(..) {
            warnings.push(msg!(
                "transfer.warn.check",
                "检查约束 {name} 已去掉",
                name = &x.name
            ));
        }
        if !t.temporary.is_empty() {
            warnings.push(msg!(
                "transfer.warn.temporary",
                "临时表无法转换，已建成普通表，不含各会话里的数据"
            ));
        }
        if !t.partition_by.is_empty() || t.has_parent() {
            warnings.push(msg!(
                "transfer.warn.partition",
                "表的分区和继承关系无法转换，已建成普通表"
            ));
        }
        out.engine.clear();
        out.charset.clear();
        out.collation.clear();
        out.options.clear();
        out.auto_increment = None;
        out.row_format.clear();
        out.key_block_size = None;
        out.partition_by.clear();
        out.partition_of.clear();
        out.partition_bound.clear();
        out.inherits.clear();
        out.unlogged = false;
        out.tablespace.clear();
        out.storage.clear();
        out.temporary.clear();
        out.primary_key_partition.clear();
        out.primary_key_cluster = false;
        if to == DbKind::Dameng && dm_row_bytes(&out) > DM_ROW {
            out.storage = vec![design::LONG_ROW.into()];
        }
        out.indexes.iter_mut().for_each(|i| i.partition.clear());
        for c in &mut out.columns {
            c.inherited = false;
            c.always = false;
            c.identity.clear();
        }
        out.indexes.iter_mut().for_each(|i| i.attach_to.clear());
    } else {
        if target_name != t.name {
            out.checks.iter_mut().for_each(|c| c.name.clear());
            out.exclusions.iter_mut().for_each(|c| c.name.clear());
        }
        let parent = |p: &String| {
            if p.starts_with('"') {
                p.clone()
            } else {
                tables(p)
            }
        };
        if !out.partition_of.is_empty() {
            out.partition_of = parent(&out.partition_of);
        }
        out.inherits = out.inherits.iter().map(parent).collect();
    }

    Converted {
        table: out,
        columns: maps,
        warnings,
    }
}

/// SQL Server 的表和索引不再指定文件组、分区方案（目标里不一定有），返回有没有去掉。
pub fn drop_spaces(t: &mut TableDef) -> bool {
    let mut found = !t.tablespace.is_empty();
    t.tablespace.clear();
    for i in t.indexes.iter_mut() {
        if let Some(at) = space_clause(&i.sql) {
            i.sql.truncate(at);
            found = true;
        }
    }
    found
}

/// 索引定义结尾 `ON [文件组]` 的位置：括号外面的第二个 ON，第一个后面是表名。
fn space_clause(sql: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut on = Vec::new();
    for t in Tokens::new(sql) {
        if t.punct('(') {
            depth += 1;
        } else if t.punct(')') {
            depth -= 1;
        } else if depth == 0 && t.is("ON") {
            on.push(t.start);
        }
    }
    on.get(1).map(|&at| sql[..at].trim_end().len())
}

/// 达梦一行最多半页（默认的页是 8 KB），文本列加起来可能超过时建表要允许超长记录。
const DM_ROW: u32 = 4000;

/// `VARCHAR(20)` 改成 `VARCHAR(20 CHAR)`；已经按字符算的和其他类型返回 None。
fn by_chars(ty: &str) -> Option<String> {
    let (name, rest) = ty.split_once('(')?;
    let text = ["VARCHAR", "VARCHAR2", "CHAR", "CHARACTER"];
    if !text.iter().any(|t| name.trim().eq_ignore_ascii_case(t)) {
        return None;
    }
    let args = rest.trim().strip_suffix(')')?.trim();
    let digits = args.split_whitespace().next()?;
    let unit = args[digits.len()..].trim();
    (digits.bytes().all(|b| b.is_ascii_digit())
        && (unit.is_empty() || unit.eq_ignore_ascii_case("BYTE")))
    .then(|| format!("{}({digits} CHAR)", name.trim()))
}

/// 一行里文本和二进制列最多占的字节数，大字段不存在行里。
fn dm_row_bytes(t: &TableDef) -> u32 {
    t.columns
        .iter()
        .map(|c| {
            let ty = c.data_type.to_ascii_lowercase();
            let n = precision(&ty).unwrap_or(0);
            match base_name(&ty).as_str() {
                "char" | "varchar" | "varchar2" if ty.contains("char)") => n.saturating_mul(4),
                "char" | "varchar" | "varchar2" | "binary" | "varbinary" => n,
                _ => 8,
            }
        })
        .fold(0, u32::saturating_add)
}

/// 名称已被使用时加上 _2、_3……
fn unique_name(name: &str, used: &mut HashSet<String>) -> String {
    let mut out = name.to_string();
    let mut n = 2;
    while used.contains(&out.to_lowercase()) {
        out = format!("{name}_{n}");
        n += 1;
    }
    used.insert(out.to_lowercase());
    out
}

enum Lit {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Now(Now),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Now {
    Timestamp,
    Date,
    Time,
}

/// 转换默认值，无法转换时返回 None，没有默认值时返回空字符串。
pub fn convert_default(
    from: DbKind,
    to: DbKind,
    default: &str,
    target_type: &str,
) -> Option<String> {
    render_default(to, parse_default(from, default)?, target_type)
}

fn parse_default(from: DbKind, s: &str) -> Option<Lit> {
    let mut t = s.trim();
    loop {
        let before = t;
        t = strip_parens(t);
        if from == DbKind::Postgres {
            t = strip_cast(t);
        }
        if t == before {
            break;
        }
    }
    // 带类型的日期字面量：`DATE '2024-01-02'`。
    if from.plsql() {
        for ty in ["DATE", "TIMESTAMP", "TIME"] {
            if let Some(head) = t.get(..ty.len())
                && head.eq_ignore_ascii_case(ty)
                && t[ty.len()..].trim_start().starts_with('\'')
            {
                t = t[ty.len()..].trim_start();
                break;
            }
        }
    }
    if from == DbKind::Mssql
        && let Some(rest) = t.strip_prefix(['N', 'n'])
        && rest.starts_with('\'')
    {
        t = rest;
    }
    let upper = t.to_ascii_uppercase();
    if upper == "NULL" {
        return Some(Lit::Null);
    }
    if upper == "TRUE" || upper == "FALSE" {
        return Some(Lit::Bool(upper == "TRUE"));
    }
    let num = t.strip_prefix('+').unwrap_or(t);
    if is_number(num) {
        return Some(Lit::Num(num.to_string()));
    }
    if from == DbKind::Mysql && upper.starts_with("B'") && t.ends_with('\'') && t.len() >= 3 {
        return u64::from_str_radix(&t[2..t.len() - 1], 2)
            .ok()
            .map(|n| Lit::Num(n.to_string()));
    }
    if let Some(s) = unquote(from, t) {
        // PostgreSQL 的 'now'::timestamp 在建表时求值，这里按当前时间处理。
        if from == DbKind::Postgres && s.eq_ignore_ascii_case("now") {
            return Some(Lit::Now(Now::Timestamp));
        }
        return Some(Lit::Str(s));
    }
    let (name, rest) = match upper.find('(') {
        Some(i) => (upper[..i].trim(), &upper[i..]),
        None => (upper.as_str(), ""),
    };
    let args_ok = rest.is_empty()
        || (rest.starts_with('(')
            && rest.ends_with(')')
            && rest[1..rest.len() - 1]
                .trim()
                .bytes()
                .all(|b| b.is_ascii_digit()));
    if !args_ok {
        return None;
    }
    let now = match name {
        "CURRENT_TIMESTAMP"
        | "NOW"
        | "LOCALTIMESTAMP"
        | "TRANSACTION_TIMESTAMP"
        | "STATEMENT_TIMESTAMP" => Now::Timestamp,
        "SYSDATE" | "SYSTIMESTAMP" if from.plsql() => Now::Timestamp,
        "GETDATE" if matches!(from, DbKind::Dameng | DbKind::Mssql) => Now::Timestamp,
        "SYSDATETIME" | "SYSDATETIMEOFFSET" | "GETUTCDATE" | "SYSUTCDATETIME"
            if from == DbKind::Mssql =>
        {
            Now::Timestamp
        }
        "CURDATE" | "CURTIME" if from == DbKind::Oracle => return None,
        "LOCALTIME" if from == DbKind::Mysql => Now::Timestamp,
        "CURRENT_DATE" | "CURDATE" => Now::Date,
        "CURRENT_TIME" | "CURTIME" | "LOCALTIME" => Now::Time,
        _ => return None,
    };
    Some(Lit::Now(now))
}

/// 去掉 PostgreSQL 末尾的类型转换：`'a'::character varying` → `'a'`。
fn strip_cast(s: &str) -> &str {
    let mut quote = false;
    let mut last = None;
    let b = s.as_bytes();
    for i in 0..b.len() {
        match b[i] {
            b'\'' => quote = !quote,
            b':' if !quote && b.get(i + 1) == Some(&b':') => last = Some(i),
            _ => {}
        }
    }
    match last {
        Some(i)
            if s[i + 2..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" _\"()[],.".contains(&c)) =>
        {
            s[..i].trim()
        }
        _ => s,
    }
}

/// 字符串字面量的内容。MySQL 可能带字符集前缀（`_utf8mb4'a'`）和反斜杠转义。
fn unquote(from: DbKind, s: &str) -> Option<String> {
    let s = if from == DbKind::Mysql && s.starts_with('_') {
        &s[s.find('\'')?..]
    } else {
        s
    };
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                if chars.next() != Some('\'') {
                    return None;
                }
                out.push('\'');
            }
            '\\' if from == DbKind::Mysql => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0' => out.push('\0'),
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    Some(out)
}

fn render_default(to: DbKind, lit: Lit, ty: &str) -> Option<String> {
    let fam = family(to, ty);
    let bool_lit = |b: bool| -> String {
        match (to, fam) {
            (DbKind::Postgres, Family::Bool) => if b { "true" } else { "false" }.into(),
            _ => if b { "1" } else { "0" }.into(),
        }
    };
    // MySQL 的 TEXT、BLOB、JSON 列只能用表达式作默认值。
    let quote = |s: &str| {
        let l = text_literal(to, s, true);
        if to == DbKind::Mysql && mysql_unindexable(ty) {
            format!("({l})")
        } else {
            l
        }
    };
    Some(match lit {
        Lit::Null => String::new(),
        Lit::Bool(b) => match fam {
            Family::Text => quote(if b { "1" } else { "0" }),
            _ => bool_lit(b),
        },
        Lit::Num(n) => match fam {
            Family::Bool => bool_lit(n.parse::<f64>().is_ok_and(|v| v != 0.0)),
            Family::Integer | Family::Numeric => n,
            _ => quote(&n),
        },
        Lit::Str(s) => match fam {
            // 日期的文本格式和会话的设置有关，写成带类型的字面量。
            Family::DateTime if to == DbKind::Oracle => {
                let t = s.trim();
                match t.len() {
                    10 => format!("DATE {}", quote(t)),
                    n if n >= 19 => format!("TIMESTAMP {}", quote(t)),
                    _ => return None,
                }
            }
            Family::Bool => match s.to_ascii_lowercase().as_str() {
                "1" | "t" | "true" | "y" | "yes" | "on" => bool_lit(true),
                "0" | "f" | "false" | "n" | "no" | "off" => bool_lit(false),
                _ => return None,
            },
            Family::Integer | Family::Numeric if is_number(&s) => s,
            Family::Integer | Family::Numeric => return None,
            // 文本不能隐式转换成二进制。
            Family::Binary if to == DbKind::Mssql => return None,
            _ => quote(&s),
        },
        Lit::Now(now) => {
            if fam != Family::DateTime {
                return None;
            }
            let base = base_name(ty);
            match to {
                // 没有 CURRENT_DATE。
                DbKind::Mssql => match base.as_str() {
                    "date" | "time" => format!("CAST(SYSDATETIME() AS {base})"),
                    _ if now != Now::Timestamp => return None,
                    "datetimeoffset" => "SYSDATETIMEOFFSET()".into(),
                    "datetime2" => "SYSDATETIME()".into(),
                    _ => "GETDATE()".into(),
                },
                DbKind::Oracle if now == Now::Time => return None,
                DbKind::Oracle if base == "date" && now == Now::Timestamp => "SYSDATE".into(),
                DbKind::Oracle if now == Now::Date => "TRUNC(SYSDATE)".into(),
                DbKind::Oracle => "SYSTIMESTAMP".into(),
                DbKind::Mysql => match base.as_str() {
                    "datetime" | "timestamp" => match precision(ty) {
                        Some(p) if p > 0 => format!("CURRENT_TIMESTAMP({p})"),
                        _ => "CURRENT_TIMESTAMP".into(),
                    },
                    "date" => "(CURRENT_DATE)".into(),
                    "time" => "(CURRENT_TIME)".into(),
                    _ => return None,
                },
                _ => match (now, base.as_str()) {
                    (_, "date") => "CURRENT_DATE".into(),
                    (_, "time") => "CURRENT_TIME".into(),
                    (Now::Date, _) => "CURRENT_DATE".into(),
                    (Now::Time, _) => "CURRENT_TIME".into(),
                    (Now::Timestamp, _) => "CURRENT_TIMESTAMP".into(),
                },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::schema::{CheckDef, ColumnDef, ForeignKeyDef, IndexDef, IndexPart};
    use DbKind::*;

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    #[test]
    fn lengths_by_chars() {
        assert_eq!(by_chars("VARCHAR(20)").unwrap(), "VARCHAR(20 CHAR)");
        assert_eq!(by_chars("CHAR(3 BYTE)").unwrap(), "CHAR(3 CHAR)");
        for ty in ["VARCHAR(20 CHAR)", "DECIMAL(10,2)", "VARBINARY(20)", "CLOB"] {
            assert_eq!(by_chars(ty), None, "{ty}");
        }
    }

    fn opts() -> ConvertOptions {
        ConvertOptions {
            indexes: true,
            foreign_keys: true,
            ..Default::default()
        }
    }

    fn run(from: DbKind, to: DbKind, t: &TableDef, o: &ConvertOptions) -> Converted {
        convert_table(
            from,
            to,
            t,
            &o.name_case.apply(&t.name),
            o,
            &HashMap::new(),
            &|n| o.name_case.apply(n),
            &mut HashSet::new(),
        )
    }

    #[test]
    fn defaults() {
        assert_eq!(
            convert_default(Postgres, Mysql, "'abc'::character varying", "varchar(10)").as_deref(),
            Some("'abc'")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "'a\\b'::text", "longtext").as_deref(),
            Some("('a\\\\b')")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "(-1)", "int").as_deref(),
            Some("-1")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "true", "tinyint(1)").as_deref(),
            Some("1")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "now()", "datetime(3)").as_deref(),
            Some("CURRENT_TIMESTAMP(3)")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "CURRENT_DATE", "date").as_deref(),
            Some("(CURRENT_DATE)")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "NULL::character varying", "varchar(10)").as_deref(),
            Some("")
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "gen_random_uuid()", "char(36)"),
            None
        );
        assert_eq!(
            convert_default(Postgres, Mysql, "now() + '1 day'::interval", "datetime"),
            None
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "'it''s'", "text").as_deref(),
            Some("'it''s'")
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "'a\\\\b'", "text").as_deref(),
            Some("'a\\b'")
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "1", "boolean").as_deref(),
            Some("true")
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "b'1'", "boolean").as_deref(),
            Some("true")
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "CURRENT_TIMESTAMP(6)", "timestamp(6)").as_deref(),
            Some("CURRENT_TIMESTAMP")
        );
        assert_eq!(
            convert_default(Mysql, Postgres, "(_utf8mb4'x')", "text").as_deref(),
            Some("'x'")
        );
        assert_eq!(
            convert_default(Mysql, Sqlite, "'0.00'", "NUMERIC(10,2)").as_deref(),
            Some("0.00")
        );
        assert_eq!(
            convert_default(Sqlite, Postgres, "'abc'", "text").as_deref(),
            Some("'abc'")
        );
        assert_eq!(
            convert_default(Sqlite, Postgres, "CURRENT_TIMESTAMP", "timestamp").as_deref(),
            Some("CURRENT_TIMESTAMP")
        );
        assert_eq!(
            convert_default(Sqlite, Mysql, "datetime('now')", "datetime"),
            None
        );
        assert_eq!(convert_default(Sqlite, Mysql, "'x'", "int"), None);
    }

    #[test]
    fn oracle_rules() {
        let fk = |on_update: &str, on_delete: &str| TableDef {
            name: "c".into(),
            columns: vec![col("pid", "int")],
            foreign_keys: vec![ForeignKeyDef {
                name: "fk".into(),
                columns: vec!["pid".into()],
                ref_table: "p".into(),
                ref_columns: vec!["id".into()],
                on_update: on_update.into(),
                on_delete: on_delete.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        // Oracle 没有 ON UPDATE，ON DELETE 只有 CASCADE 和 SET NULL；NO ACTION 本来就是默认行为，不提醒。
        let r = run(Mysql, Oracle, &fk("CASCADE", "CASCADE"), &opts());
        let k = &r.table.foreign_keys[0];
        assert_eq!(
            (k.on_update.as_str(), k.on_delete.as_str()),
            ("", "CASCADE")
        );
        let rules = |r: &Converted| {
            r.warnings
                .iter()
                .filter(|w| w.i18n == "transfer.warn.fkRule")
                .count()
        };
        assert_eq!(rules(&r), 1);
        let r = run(Postgres, Oracle, &fk("NO ACTION", "RESTRICT"), &opts());
        let k = &r.table.foreign_keys[0];
        assert_eq!((k.on_update.as_str(), k.on_delete.as_str()), ("", ""));
        assert_eq!(rules(&r), 0);

        // DEFAULT ON NULL 传到其他数据库时只留下默认值。
        let t = TableDef {
            name: "T".into(),
            columns: vec![ColumnDef {
                default: "ON NULL 'x'".into(),
                ..col("A", "VARCHAR2(10)")
            }],
            ..Default::default()
        };
        let r = run(Oracle, Postgres, &t, &opts());
        assert_eq!(r.table.columns[0].default, "'x'");
        let r = run(Oracle, Oracle, &t, &opts());
        assert_eq!(r.table.columns[0].default, "ON NULL 'x'");
    }

    #[test]
    fn mssql_rules() {
        let d = |from, to, s: &str, ty: &str| convert_default(from, to, s, ty);
        assert_eq!(d(Mssql, Mysql, "N'a''b'", "varchar(10)").unwrap(), "'a''b'");
        assert_eq!(
            d(Mssql, Postgres, "getdate()", "timestamp").unwrap(),
            "CURRENT_TIMESTAMP"
        );
        assert_eq!(d(Mssql, Mysql, "newid()", "char(36)"), None);
        assert_eq!(
            d(Mysql, Mssql, "CURRENT_TIMESTAMP(6)", "datetime2(6)").unwrap(),
            "SYSDATETIME()"
        );
        assert_eq!(
            d(Postgres, Mssql, "CURRENT_DATE", "date").unwrap(),
            "CAST(SYSDATETIME() AS date)"
        );
        assert_eq!(d(Postgres, Mssql, "true", "bit").unwrap(), "1");
        assert_eq!(d(Mysql, Mssql, "'x'", "varbinary(10)"), None);

        let t = TableDef {
            name: "t".into(),
            columns: vec![
                ColumnDef {
                    auto_increment: true,
                    ..col("id", "integer")
                },
                col("code", "text"),
            ],
            primary_key: vec!["id".into()],
            indexes: vec![IndexDef {
                name: "t_code".into(),
                unique: true,
                constraint: true,
                columns: vec![IndexPart {
                    column: "code".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let r = run(Postgres, Mssql, &t, &opts());
        assert!(r.table.columns[0].auto_increment && r.table.columns[0].not_null);
        assert_eq!(r.table.columns[1].data_type, "nvarchar(255)");
        let i = &r.table.indexes[0];
        assert!(!i.constraint && i.sql.ends_with("WHERE [code] IS NOT NULL"));
    }

    #[test]
    fn mssql_spaces() {
        let at = |sql: &str| space_clause(sql).map(|n| sql[..n].to_string());
        assert_eq!(
            at("CREATE INDEX [i] ON [dbo].[t] ([a]) WHERE ([a]=(1)) ON [FG]").unwrap(),
            "CREATE INDEX [i] ON [dbo].[t] ([a]) WHERE ([a]=(1))"
        );
        assert_eq!(
            at("CREATE CLUSTERED COLUMNSTORE INDEX [i] ON [dbo].[t] ON [ps]([d])").unwrap(),
            "CREATE CLUSTERED COLUMNSTORE INDEX [i] ON [dbo].[t]"
        );
        assert_eq!(at("CREATE INDEX [i] ON [dbo].[t] ([a])"), None);
    }

    fn sample() -> TableDef {
        TableDef {
            name: "Orders".into(),
            columns: vec![
                ColumnDef {
                    auto_increment: true,
                    not_null: true,
                    ..col("Id", "int unsigned")
                },
                ColumnDef {
                    default: "'new'".into(),
                    charset: "utf8mb4".into(),
                    ..col("Status", "enum('new','paid')")
                },
                col("Note", "text"),
                ColumnDef {
                    generated: "`Id` * 2".into(),
                    ..col("Twice", "bigint")
                },
                col("CustomerId", "int"),
            ],
            primary_key: vec!["Id".into()],
            indexes: vec![
                IndexDef {
                    name: "idx_note".into(),
                    columns: vec![IndexPart {
                        column: "Note".into(),
                        length: Some(20),
                        ..Default::default()
                    }],
                    method: "BTREE".into(),
                    ..Default::default()
                },
                IndexDef {
                    name: "ft".into(),
                    kind: "FULLTEXT".into(),
                    columns: vec![IndexPart {
                        column: "Note".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            foreign_keys: vec![ForeignKeyDef {
                name: "fk_customer".into(),
                columns: vec!["CustomerId".into()],
                ref_table: "Customer".into(),
                ref_columns: vec!["Id".into()],
                on_delete: "CASCADE".into(),
                ..Default::default()
            }],
            checks: vec![CheckDef {
                name: "ck".into(),
                expr: "`Id` > 0".into(),
            }],
            engine: "InnoDB".into(),
            charset: "utf8mb4".into(),
            ..Default::default()
        }
    }

    #[test]
    fn mysql_to_postgres() {
        let o = ConvertOptions {
            name_case: NameCase::Lower,
            ..opts()
        };
        let c = run(Mysql, Postgres, &sample(), &o);
        let t = &c.table;
        assert_eq!(t.name, "orders");
        let types: Vec<&str> = t.columns.iter().map(|c| c.data_type.as_str()).collect();
        assert_eq!(
            types,
            [
                "bigint",
                "character varying(4)",
                "text",
                "bigint",
                "integer"
            ]
        );
        assert!(t.columns[0].auto_increment);
        assert_eq!(t.columns[1].default, "'new'");
        assert!(t.columns[1].charset.is_empty());
        assert!(t.columns[3].generated.is_empty() && c.columns[3].copy);
        assert_eq!(t.primary_key, ["id"]);
        assert_eq!(t.indexes.len(), 1);
        assert_eq!(t.indexes[0].columns[0].column, "note");
        assert_eq!(t.indexes[0].columns[0].length, None);
        assert!(t.indexes[0].method.is_empty());
        assert_eq!(t.foreign_keys[0].ref_table, "customer");
        assert_eq!(t.foreign_keys[0].ref_columns, ["id"]);
        assert!(t.checks.is_empty() && t.engine.is_empty());
        assert!(!c.columns[1].exact);
        assert_eq!(c.columns[1].name, "Status");
        assert_eq!(c.columns[1].target, "status");
        // 生成列、FULLTEXT 索引、检查约束各一条提示。
        assert_eq!(c.warnings.len(), 3);
    }

    #[test]
    fn postgres_to_mysql() {
        let t = TableDef {
            name: "t".into(),
            columns: vec![
                ColumnDef {
                    default: "nextval('t_id_seq'::regclass)".into(),
                    not_null: true,
                    ..col("id", "integer")
                },
                col("code", "text"),
                col("data", "jsonb"),
                ColumnDef {
                    default: "gen_random_uuid()".into(),
                    ..col("u", "uuid")
                },
            ],
            primary_key: vec!["id".into()],
            primary_key_name: "t_pkey".into(),
            indexes: vec![
                IndexDef {
                    name: "t_code_key".into(),
                    unique: true,
                    constraint: true,
                    columns: vec![IndexPart {
                        column: "code".into(),
                        ..Default::default()
                    }],
                    sql: "CREATE UNIQUE INDEX t_code_key ON public.t USING btree (code)".into(),
                    ..Default::default()
                },
                IndexDef {
                    name: "t_data_idx".into(),
                    columns: vec![IndexPart {
                        column: "data".into(),
                        ..Default::default()
                    }],
                    method: "gin".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let c = run(Postgres, Mysql, &t, &opts());
        let t = &c.table;
        assert!(t.columns[0].auto_increment && t.columns[0].default.is_empty());
        assert_eq!(t.columns[0].data_type, "int");
        assert_eq!(t.columns[1].data_type, "varchar(255)");
        assert!(!c.columns[1].exact);
        assert_eq!(t.columns[2].data_type, "json");
        assert!(t.columns[3].default.is_empty());
        assert!(t.primary_key_name.is_empty());
        assert_eq!(t.indexes.len(), 1);
        assert!(t.indexes[0].sql.is_empty());
        assert_eq!(c.warnings.len(), 2);
    }

    #[test]
    fn to_sqlite() {
        let c = run(Mysql, Sqlite, &sample(), &opts());
        let t = &c.table;
        assert_eq!(t.columns[0].data_type, "INTEGER");
        assert!(t.columns[0].auto_increment);
        let mut s = sample();
        s.primary_key = vec!["Id".into(), "Note".into()];
        let c = run(Mysql, Sqlite, &s, &opts());
        assert!(!c.table.columns[0].auto_increment);
    }

    #[test]
    fn same_kind_keeps_definitions() {
        let mut used = HashSet::from(["idx_note".to_string()]);
        let s = sample();
        let c = convert_table(
            Mysql,
            Mysql,
            &s,
            "Orders",
            &opts(),
            &HashMap::new(),
            &|n| n.to_string(),
            &mut used,
        );
        assert_eq!(
            c.table.columns,
            s.columns
                .iter()
                .map(|c| ColumnDef {
                    orig: String::new(),
                    ..c.clone()
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(c.table.indexes.len(), 2);
        // MySQL 的索引名在表内唯一，外键名在库内唯一。
        assert_eq!(c.table.indexes[0].name, "idx_note");
        assert_eq!(c.table.checks.len(), 1);
        assert!(c.warnings.is_empty());

        let pg = TableDef {
            name: "t".into(),
            columns: vec![col("a", "integer")],
            indexes: vec![IndexDef {
                name: "t_a_idx".into(),
                columns: vec![IndexPart {
                    column: "a".into(),
                    ..Default::default()
                }],
                sql: "CREATE INDEX t_a_idx ON public.t USING btree (a) WHERE (a > 0)".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let keep = ConvertOptions {
            keep_index_sql: true,
            ..opts()
        };
        let mut used = HashSet::new();
        let c = convert_table(
            Postgres,
            Postgres,
            &pg,
            "t",
            &keep,
            &HashMap::new(),
            &|n| n.to_string(),
            &mut used,
        );
        assert!(!c.table.indexes[0].sql.is_empty());
        let c = convert_table(
            Postgres,
            Postgres,
            &pg,
            "t",
            &keep,
            &HashMap::new(),
            &|n| n.to_string(),
            &mut used,
        );
        assert_eq!(c.table.indexes[0].name, "t_a_idx_2");
        // 改名后仍保留定义，建索引时换成新的索引名和表名。
        assert_eq!(
            crate::core::sql::design::pg_index_sql(
                &c.table.indexes[0].sql,
                false,
                "\"t_a_idx_2\"",
                "\"public\".\"t2\""
            )
            .unwrap(),
            "CREATE INDEX \"t_a_idx_2\" ON \"public\".\"t2\" USING btree (a) WHERE (a > 0)"
        );
    }

    #[test]
    fn type_overrides() {
        let overrides = HashMap::from([("Note".to_string(), "varchar(500)".to_string())]);
        let s = sample();
        let c = convert_table(
            Mysql,
            Postgres,
            &s,
            "Orders",
            &opts(),
            &overrides,
            &|n| n.to_string(),
            &mut HashSet::new(),
        );
        assert_eq!(c.table.columns[2].data_type, "varchar(500)");
        assert!(c.columns[2].exact);
    }
}
