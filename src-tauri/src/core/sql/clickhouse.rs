//! ClickHouse 的建表语句：拆出 `system.tables.create_table_query` 里的各个部分，以及生成 CREATE、ALTER。

use crate::core::db::DbKind;
use crate::core::schema::{CheckDef, ColumnDef, IndexDef, IndexPart, MergeTree, TableDef};

const K: DbKind = DbKind::Clickhouse;

/// 字符串字面量，反斜杠是转义字符。
pub fn lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// 标识符，写法和服务器输出的一样。
pub fn ident(s: &str) -> String {
    format!("`{}`", s.replace('\\', "\\\\").replace('`', "\\`"))
}

/// 一个记号：单词、带引号的整段，或单个符号。
#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    start: usize,
    end: usize,
    text: &'a str,
    /// 所在的括号层数，括号本身算外面一层。
    depth: usize,
}

impl Tok<'_> {
    fn is(&self, kw: &str) -> bool {
        self.text.eq_ignore_ascii_case(kw)
    }
}

fn tokens(sql: &str) -> Vec<Tok<'_>> {
    let b = sql.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let (mut i, mut depth) = (0, 0usize);
    let mut out = Vec::new();
    while i < b.len() {
        let start = i;
        let mut level = depth;
        match b[i] {
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            q @ (b'\'' | b'`' | b'"') => {
                i += 1;
                while i < b.len() {
                    match b[i] {
                        b'\\' => i += 2,
                        c if c == q && b.get(i + 1) == Some(&q) => i += 2,
                        c if c == q => break,
                        _ => i += 1,
                    }
                }
                i = (i + 1).min(b.len());
            }
            c if word(c) => {
                while i < b.len() && word(b[i]) {
                    i += 1;
                }
            }
            c => {
                match c {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => {
                        depth = depth.saturating_sub(1);
                        level = depth;
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        out.push(Tok {
            start,
            end: i,
            text: &sql[start..i],
            depth: level,
        });
    }
    out
}

/// 去掉标识符的引号。
fn unquote(s: &str) -> String {
    let Some(q) = s.chars().next().filter(|c| matches!(c, '`' | '"')) else {
        return s.to_string();
    };
    let body = &s[1..s.len().max(2) - 1];
    let mut out = String::new();
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if (c == '\\' || c == q) && it.peek().is_some() {
            out.extend(it.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// 去掉对本库对象的引用前面的库名，转储的文件才能还原到别的库。objects 是本库的对象名。
pub fn strip_database(
    sql: &str,
    database: &str,
    objects: &std::collections::HashSet<String>,
) -> String {
    let toks = tokens(sql);
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    for (i, w) in toks.windows(3).enumerate() {
        let [db, dot, name] = w else { continue };
        if dot.text == "."
            && (i == 0 || toks[i - 1].text != ".")
            && !db.text.starts_with('\'')
            && unquote(db.text) == database
            && objects.contains(&unquote(name.text))
        {
            out.push_str(&sql[at..db.start]);
            at = name.start;
        }
    }
    out.push_str(&sql[at..]);
    out
}

/// 建表语句里数据字典没有给出的部分。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Create {
    /// 引擎和参数，如 `ReplacingMergeTree(ver)`。
    pub engine: String,
    pub partition_by: String,
    pub merge_tree: MergeTree,
    pub indexes: Vec<IndexDef>,
    pub checks: Vec<CheckDef>,
    /// 各列的 TTL：（列名，表达式）。
    pub ttls: Vec<(String, String)>,
}

/// 右括号后面的各个子句。
const CLAUSES: [(&str, Option<&str>); 8] = [
    ("ENGINE", None),
    ("PARTITION", Some("BY")),
    ("PRIMARY", Some("KEY")),
    ("ORDER", Some("BY")),
    ("SAMPLE", Some("BY")),
    ("TTL", None),
    ("SETTINGS", None),
    ("COMMENT", None),
];

/// 解析 `CREATE TABLE 库.表 (列…) ENGINE = …`，没有列清单时返回 None。
pub fn parse_create(sql: &str) -> Option<Create> {
    let toks = tokens(sql);
    let open = toks.iter().position(|t| t.depth == 0 && t.text == "(")?;
    let close = open + 1 + toks[open + 1..].iter().position(|t| t.depth == 0)?;
    let mut out = Create::default();
    for item in toks[open + 1..close].split(|t| t.depth == 1 && t.text == ",") {
        element(sql, item, &mut out);
    }

    let rest = &toks[close + 1..];
    let mut marks: Vec<(usize, usize, &str)> = Vec::new();
    for (i, t) in rest.iter().enumerate() {
        // ENGINE 之前可能有 UUID 等，之后的子句按出现的顺序。
        let hit = CLAUSES.iter().find(|(a, b)| {
            t.depth == 0 && t.is(a) && b.is_none_or(|b| rest.get(i + 1).is_some_and(|n| n.is(b)))
        });
        if let Some((name, second)) = hit {
            // TTL 表达式里的 GROUP BY … SET 之类不会和这些子句重名。
            marks.push((i, i + 1 + usize::from(second.is_some()), name));
        }
    }
    for (n, &(_, from, name)) in marks.iter().enumerate() {
        let to = marks.get(n + 1).map_or(rest.len(), |m| m.0);
        let mut part = &rest[from..to];
        if name == "ENGINE" && part.first().is_some_and(|t| t.text == "=") {
            part = &part[1..];
        }
        let text = slice(sql, part);
        match name {
            "ENGINE" => out.engine = text,
            "PARTITION" => out.partition_by = text,
            "PRIMARY" => out.merge_tree.primary_key = text,
            "ORDER" => out.merge_tree.order_by = text,
            "SAMPLE" => out.merge_tree.sample_by = text,
            "TTL" => out.merge_tree.ttl = text,
            "SETTINGS" => out.merge_tree.settings = text,
            _ => {}
        }
    }
    Some(out)
}

fn slice(sql: &str, toks: &[Tok]) -> String {
    match (toks.first(), toks.last()) {
        (Some(a), Some(b)) => sql[a.start..b.end].trim().to_string(),
        _ => String::new(),
    }
}

/// 列清单里的一项：列、跳数索引、约束或投影。
fn element(sql: &str, item: &[Tok], out: &mut Create) {
    let [first, rest @ ..] = item else { return };
    let named = rest.first().map(|t| unquote(t.text)).unwrap_or_default();
    let find = |kw: &str| rest.iter().position(|t| t.depth == 1 && t.is(kw));
    if first.is("INDEX") && find("TYPE").is_some() {
        let ty = find("TYPE").unwrap_or_default();
        let gran = find("GRANULARITY").unwrap_or(rest.len());
        out.indexes.push(IndexDef {
            name: named,
            columns: vec![IndexPart {
                expr: slice(sql, &rest[1..ty]),
                ..Default::default()
            }],
            kind: slice(sql, &rest[(ty + 1).min(gran)..gran]),
            granularity: rest.get(gran + 1).and_then(|t| t.text.parse().ok()),
            ..Default::default()
        });
    } else if first.is("CONSTRAINT") && find("CHECK").is_some() {
        let at = find("CHECK").unwrap_or_default();
        out.checks.push(CheckDef {
            name: named,
            expr: slice(sql, &rest[at + 1..]),
        });
    } else if first.is("PROJECTION") && rest.get(1).is_some_and(|t| t.text == "(") {
        out.merge_tree.projections.push(CheckDef {
            name: named,
            expr: slice(sql, &rest[2..rest.len() - 1]),
        });
    } else if let Some(at) = find("TTL") {
        let end = find("SETTINGS").filter(|e| *e > at).unwrap_or(rest.len());
        out.ttls
            .push((unquote(first.text), slice(sql, &rest[at + 1..end])));
    }
}

/// 列的写法，从名称开始。
fn column_spec(c: &ColumnDef) -> String {
    let mut s = format!("{} {}", ident(&c.name), c.data_type.trim());
    if let Some((kind, expr)) = default_of(c) {
        s.push_str(&format!(" {kind} {expr}"));
        s.truncate(s.trim_end().len());
    }
    if !c.comment.is_empty() {
        s.push_str(&format!(" COMMENT {}", lit(&c.comment)));
    }
    if !c.codec.trim().is_empty() {
        s.push_str(&format!(" CODEC({})", c.codec.trim()));
    }
    if !c.ttl.trim().is_empty() {
        s.push_str(&format!(" TTL {}", c.ttl.trim()));
    }
    s
}

/// 默认值的种类和表达式。
fn default_of(c: &ColumnDef) -> Option<(&'static str, &str)> {
    let (generated, default) = (c.generated.trim(), c.default.trim());
    if !generated.is_empty() {
        Some((if c.stored { "MATERIALIZED" } else { "ALIAS" }, generated))
    } else if c.ephemeral {
        Some(("EPHEMERAL", default))
    } else {
        (!default.is_empty()).then_some(("DEFAULT", default))
    }
}

fn index_spec(i: &IndexDef) -> String {
    let expr: Vec<String> = i
        .columns
        .iter()
        .map(|p| {
            if p.expr.is_empty() {
                ident(&p.column)
            } else {
                p.expr.clone()
            }
        })
        .collect();
    let expr = match expr.as_slice() {
        [one] => one.clone(),
        many => format!("({})", many.join(", ")),
    };
    let mut s = format!("INDEX {} {expr} TYPE {}", ident(&i.name), i.kind.trim());
    if let Some(g) = i.granularity {
        s.push_str(&format!(" GRANULARITY {g}"));
    }
    s
}

fn check_spec(c: &CheckDef) -> String {
    format!("CONSTRAINT {} CHECK {}", ident(&c.name), c.expr.trim())
}

fn projection_spec(p: &CheckDef) -> String {
    format!("PROJECTION {} ({})", ident(&p.name), p.expr.trim())
}

pub fn create_table(database: &str, t: &TableDef) -> String {
    let mut items: Vec<String> = t.columns.iter().map(column_spec).collect();
    items.extend(t.indexes.iter().map(index_spec));
    items.extend(t.checks.iter().map(check_spec));
    items.extend(t.merge_tree.projections.iter().map(projection_spec));
    let engine = match t.engine.trim() {
        "" => "MergeTree",
        e => e,
    };
    let mut s = format!(
        "CREATE TABLE {}\n(\n    {}\n)\nENGINE = {engine}",
        K.qualified(database, "", &t.name),
        items.join(",\n    ")
    );
    let m = &t.merge_tree;
    let mut order = m.order_by.trim();
    // MergeTree 系列必须有 ORDER BY，没有填写时不排序。
    if order.is_empty() && m.primary_key.trim().is_empty() && is_merge_tree(engine) {
        order = "tuple()";
    }
    for (kw, v) in [
        ("PARTITION BY", t.partition_by.trim()),
        ("PRIMARY KEY", m.primary_key.trim()),
        ("ORDER BY", order),
        ("SAMPLE BY", m.sample_by.trim()),
        ("TTL", m.ttl.trim()),
        ("SETTINGS", m.settings.trim()),
    ] {
        if !v.is_empty() {
            s.push_str(&format!("\n{kw} {v}"));
        }
    }
    if !t.comment.is_empty() {
        s.push_str(&format!("\nCOMMENT {}", lit(&t.comment)));
    }
    s
}

/// MergeTree 系列的引擎，engine 可以带参数。
pub fn is_merge_tree(engine: &str) -> bool {
    engine
        .split('(')
        .next()
        .is_some_and(|e| e.trim().ends_with("MergeTree"))
}

/// 建好之后不能改的项里，哪一项改过。
pub fn fixed_changed(old: &TableDef, new: &TableDef) -> Option<&'static str> {
    let (a, b) = (&old.merge_tree, &new.merge_tree);
    [
        ("ENGINE", &old.engine, &new.engine),
        ("PARTITION BY", &old.partition_by, &new.partition_by),
        ("PRIMARY KEY", &a.primary_key, &b.primary_key),
        ("ORDER BY", &a.order_by, &b.order_by),
        ("SAMPLE BY", &a.sample_by, &b.sample_by),
    ]
    .into_iter()
    .find(|(_, a, b)| a.trim() != b.trim())
    .map(|(n, ..)| n)
}

/// 修改表的语句，不含建好之后不能改的项，见 [`fixed_changed`]。
pub fn alter_table(database: &str, old: &TableDef, new: &TableDef) -> Vec<String> {
    let table = K.qualified(database, "", &old.name);
    let mut out = Vec::new();
    let mut add = |s: String| out.push(format!("ALTER TABLE {table} {s}"));

    // 先去掉依赖列的索引、约束和投影。
    let gone = |a: &IndexDef| !new.indexes.iter().any(|b| index_spec(b) == index_spec(a));
    for i in old.indexes.iter().filter(|i| gone(i)) {
        add(format!("DROP INDEX {}", ident(&i.name)));
    }
    for c in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        add(format!("DROP CONSTRAINT {}", ident(&c.name)));
    }
    let (op, np) = (&old.merge_tree.projections, &new.merge_tree.projections);
    for p in op.iter().filter(|p| !np.contains(p)) {
        add(format!("DROP PROJECTION {}", ident(&p.name)));
    }

    let kept = |o: &ColumnDef| new.columns.iter().any(|c| c.orig == o.name);
    for o in old.columns.iter().filter(|o| !kept(o)) {
        add(format!("DROP COLUMN {}", ident(&o.name)));
    }
    // 跟着各列现在的先后走，位置没变的列不写 AFTER。
    let mut order: Vec<&str> = old
        .columns
        .iter()
        .filter(|o| kept(o))
        .map(|o| o.name.as_str())
        .collect();
    for (i, c) in new.columns.iter().enumerate() {
        let place = match i.checked_sub(1).map(|p| &new.columns[p].name) {
            Some(prev) => format!(" AFTER {}", ident(prev)),
            None => " FIRST".into(),
        };
        let Some(o) = old.columns.iter().find(|o| o.name == c.orig) else {
            add(format!("ADD COLUMN {}{place}", column_spec(c)));
            order.insert(i.min(order.len()), &c.name);
            continue;
        };
        if o.name != c.name {
            add(format!(
                "RENAME COLUMN {} TO {}",
                ident(&o.name),
                ident(&c.name)
            ));
        }
        let at = order.iter().position(|n| *n == o.name).unwrap_or(i);
        let moved = at != i;
        order.remove(at);
        order.insert(i.min(order.len()), &c.name);

        // 去掉的项要单独写，MODIFY COLUMN 里不写表示保持原样。
        let id = ident(&c.name);
        let (before, after) = (default_of(o), default_of(c));
        if let (Some((kind, _)), None) = (before, after) {
            add(format!("MODIFY COLUMN {id} REMOVE {kind}"));
        }
        for (kw, a, b) in [("CODEC", &o.codec, &c.codec), ("TTL", &o.ttl, &c.ttl)] {
            if !a.trim().is_empty() && b.trim().is_empty() {
                add(format!("MODIFY COLUMN {id} REMOVE {kw}"));
            }
        }
        if !o.comment.is_empty() && c.comment.is_empty() {
            add(format!("COMMENT COLUMN {id} ''"));
        }
        let changed = o.data_type.trim() != c.data_type.trim()
            || (after.is_some() && before != after)
            || (!c.codec.trim().is_empty() && o.codec.trim() != c.codec.trim())
            || (!c.ttl.trim().is_empty() && o.ttl.trim() != c.ttl.trim())
            || (!c.comment.is_empty() && o.comment != c.comment);
        if changed || moved {
            let place = if moved { place.as_str() } else { "" };
            add(format!("MODIFY COLUMN {}{place}", column_spec(c)));
        }
    }

    for i in &new.indexes {
        if !old.indexes.iter().any(|o| index_spec(o) == index_spec(i)) {
            add(format!("ADD {}", index_spec(i)));
            // 不加这一句时，已有的数据不会建索引。
            add(format!("MATERIALIZE INDEX {}", ident(&i.name)));
        }
    }
    for c in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        add(format!("ADD {}", check_spec(c)));
    }
    for p in np.iter().filter(|p| !op.contains(p)) {
        add(format!("ADD {}", projection_spec(p)));
        add(format!("MATERIALIZE PROJECTION {}", ident(&p.name)));
    }

    let (a, b) = (old.merge_tree.ttl.trim(), new.merge_tree.ttl.trim());
    if a != b {
        add(if b.is_empty() {
            "REMOVE TTL".into()
        } else {
            format!("MODIFY TTL {b}")
        });
    }
    let (a, b) = (
        settings(&old.merge_tree.settings),
        settings(&new.merge_tree.settings),
    );
    let set: Vec<String> = b
        .iter()
        .filter(|s| !a.contains(s))
        .map(|(k, v)| format!("{k} = {v}"))
        .collect();
    if !set.is_empty() {
        add(format!("MODIFY SETTING {}", set.join(", ")));
    }
    let reset: Vec<&str> = a
        .iter()
        .filter(|(k, _)| !b.iter().any(|(n, _)| n == k))
        .map(|(k, _)| k.as_str())
        .collect();
    if !reset.is_empty() {
        add(format!("RESET SETTING {}", reset.join(", ")));
    }
    if old.comment != new.comment {
        add(format!("MODIFY COMMENT {}", lit(&new.comment)));
    }
    if old.name != new.name {
        out.push(format!(
            "RENAME TABLE {table} TO {}",
            K.qualified(database, "", &new.name)
        ));
    }
    out
}

/// `a = 1, b = 'x'` 拆成名称和值。
fn settings(s: &str) -> Vec<(String, String)> {
    let toks = tokens(s);
    toks.split(|t| t.depth == 0 && t.text == ",")
        .filter_map(|p| match p {
            [name, eq, value @ ..] if eq.text == "=" && !value.is_empty() => {
                Some((name.text.to_string(), slice(s, value)))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQL: &str = "CREATE TABLE spk.t (`id` UInt64 COMMENT '编号', `na\\`me` LowCardinality(String) DEFAULT 'x,)' CODEC(ZSTD(3)), \
        `at` DateTime64(3, 'UTC'), `note` Nullable(String) TTL toDateTime(at) + toIntervalYear(1), `m` UInt64 MATERIALIZED id * 2, \
        INDEX ix_name (`na\\`me`, id) TYPE bloom_filter(0.01) GRANULARITY 4, CONSTRAINT ck CHECK id > 0, \
        PROJECTION pr (SELECT id ORDER BY at)) ENGINE = ReplacingMergeTree(id) PARTITION BY toYYYYMM(at) PRIMARY KEY id \
        ORDER BY (id, at) TTL toDateTime(at) + toIntervalYear(20) SETTINGS index_granularity = 4096, storage_policy = 'a, b' COMMENT '表\\'注释'";

    #[test]
    fn parse() {
        let c = parse_create(SQL).unwrap();
        assert_eq!(c.engine, "ReplacingMergeTree(id)");
        assert_eq!(c.partition_by, "toYYYYMM(at)");
        let m = &c.merge_tree;
        assert_eq!(
            (m.primary_key.as_str(), m.order_by.as_str()),
            ("id", "(id, at)")
        );
        assert_eq!(m.ttl, "toDateTime(at) + toIntervalYear(20)");
        assert_eq!(
            settings(&m.settings),
            [
                ("index_granularity".to_string(), "4096".to_string()),
                ("storage_policy".into(), "'a, b'".into())
            ]
        );
        assert_eq!(m.projections[0].expr, "SELECT id ORDER BY at");
        assert_eq!(c.checks[0].expr, "id > 0");
        let i = &c.indexes[0];
        assert_eq!(
            (i.name.as_str(), i.kind.as_str(), i.granularity),
            ("ix_name", "bloom_filter(0.01)", Some(4))
        );
        assert_eq!(i.columns[0].expr, "(`na\\`me`, id)");
        assert_eq!(
            c.ttls,
            [(
                "note".to_string(),
                "toDateTime(at) + toIntervalYear(1)".to_string()
            )]
        );
    }

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            orig: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    fn table() -> TableDef {
        TableDef {
            name: "t".into(),
            engine: "MergeTree".into(),
            columns: vec![col("id", "UInt64"), col("a", "String"), col("b", "String")],
            merge_tree: MergeTree {
                order_by: "id".into(),
                settings: "index_granularity = 8192".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn create_round_trip() {
        let mut t = table();
        t.comment = "it's".into();
        t.columns[1].default = "'x'".into();
        t.columns[1].codec = "ZSTD(3)".into();
        t.columns[2].generated = "upper(a)".into();
        t.columns[2].stored = true;
        t.merge_tree.projections.push(CheckDef {
            name: "p".into(),
            expr: "SELECT id".into(),
        });
        let sql = create_table("d", &t);
        assert_eq!(
            sql,
            "CREATE TABLE `d`.`t`\n(\n    `id` UInt64,\n    `a` String DEFAULT 'x' CODEC(ZSTD(3)),\n    \
             `b` String MATERIALIZED upper(a),\n    PROJECTION `p` (SELECT id)\n)\nENGINE = MergeTree\nORDER BY id\n\
             SETTINGS index_granularity = 8192\nCOMMENT 'it\\'s'"
        );
        let c = parse_create(&sql).unwrap();
        assert_eq!(c.merge_tree, t.merge_tree);
        t.merge_tree = MergeTree::default();
        assert!(create_table("d", &t).contains("ORDER BY tuple()"));
    }

    #[test]
    fn alter() {
        let old = table();
        assert!(alter_table("d", &old, &old).is_empty());
        let mut new = old.clone();
        new.name = "t2".into();
        new.columns.remove(2);
        new.columns[1].name = "aa".into();
        new.columns[1].data_type = "Nullable(String)".into();
        new.columns.insert(
            1,
            ColumnDef {
                orig: String::new(),
                ..col("c", "Int8")
            },
        );
        new.merge_tree.ttl = "at + 1".into();
        new.merge_tree.settings = "merge_with_ttl_timeout = 1".into();
        let want = [
            "ALTER TABLE `d`.`t` DROP COLUMN `b`",
            "ALTER TABLE `d`.`t` ADD COLUMN `c` Int8 AFTER `id`",
            "ALTER TABLE `d`.`t` RENAME COLUMN `a` TO `aa`",
            "ALTER TABLE `d`.`t` MODIFY COLUMN `aa` Nullable(String)",
            "ALTER TABLE `d`.`t` MODIFY TTL at + 1",
            "ALTER TABLE `d`.`t` MODIFY SETTING merge_with_ttl_timeout = 1",
            "ALTER TABLE `d`.`t` RESET SETTING index_granularity",
            "RENAME TABLE `d`.`t` TO `d`.`t2`",
        ];
        assert_eq!(alter_table("d", &old, &new), want);
        // 换位置、去掉默认值。
        let mut old = old;
        old.columns[1].default = "'x'".into();
        let mut new = old.clone();
        new.columns[1].default.clear();
        new.columns.swap(1, 2);
        assert_eq!(
            alter_table("d", &old, &new),
            [
                "ALTER TABLE `d`.`t` MODIFY COLUMN `b` String AFTER `id`",
                "ALTER TABLE `d`.`t` MODIFY COLUMN `a` REMOVE DEFAULT",
            ]
        );
        assert_eq!(fixed_changed(&old, &new), None);
        new.merge_tree.order_by = "(id, a)".into();
        assert_eq!(fixed_changed(&old, &new), Some("ORDER BY"));
    }

    #[test]
    fn strip() {
        let objects = ["t", "v", "to"].map(String::from).into();
        let f = |s: &str| strip_database(s, "d", &objects);
        assert_eq!(
            f(
                "CREATE MATERIALIZED VIEW d.v TO `d`.`to` AS SELECT d.x, 'd.t' FROM d.t JOIN e.t ON e.d.t = 1"
            ),
            "CREATE MATERIALIZED VIEW v TO `to` AS SELECT d.x, 'd.t' FROM t JOIN e.t ON e.d.t = 1"
        );
        assert_eq!(f("SELECT 1"), "SELECT 1");
    }

    #[test]
    fn quoting() {
        assert_eq!(lit("a'b\\c"), "'a\\'b\\\\c'");
        assert_eq!(ident("a`b"), "`a\\`b`");
        assert_eq!(unquote("`a\\`b`"), "a`b");
        assert_eq!(unquote("\"a\"\"b\""), "a\"b");
        assert_eq!(unquote("a"), "a");
    }
}
