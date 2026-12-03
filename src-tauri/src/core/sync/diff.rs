//! 结构比较：比较源和目标两侧的结构模型，得出每个对象将创建、删除、修改还是相同，并生成部署语句。
//! 只比较同类型的数据库。表按 [`TableDef`] 比较，用表设计器的 ALTER 生成语句；视图、例程、触发器、事件、序列
//! 解析成结构化模型（[`ObjModel`]）逐项比较，忽略默认选项和选项顺序，序列按模型生成 ALTER SEQUENCE；
//! 解析不了的定义退回比较规范化后的原文。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::model::{self, ObjModel};
use super::schema::{ObjectDef, SchemaDef, table_order};
use crate::core::db::{DbKind, ObjRef, ObjectKind};
use crate::core::dump::{drop_if_exists, mentions, sort_views};
use crate::core::schema::{ForeignKeyDef, IndexDef, TableDef};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design;
use crate::core::sql::lexer::Lexer;
use crate::core::sql::split::split;
use crate::i18n::Msg;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompareOptions {
    /// 比较注释。
    pub comments: bool,
    /// 比较字符集和排序规则。
    pub charset: bool,
    /// 比较自增值（MySQL 的 AUTO_INCREMENT）。
    pub auto_increment: bool,
    /// 比较表选项：存储引擎、行格式、PostgreSQL 的表空间、存储参数和 UNLOGGED、SQLite 的 WITHOUT ROWID 和 STRICT。
    /// 分区和继承总是比较。
    pub table_options: bool,
    /// 名称不区分大小写。
    pub ignore_case: bool,
    /// 忽略定义里空白和注释的差异。
    pub ignore_whitespace: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        CompareOptions {
            comments: true,
            charset: true,
            auto_increment: false,
            table_options: true,
            ignore_case: false,
            ignore_whitespace: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffStatus {
    Create,
    Drop,
    Alter,
    Same,
}

// 部署语句的阶段：先删除依赖别人的对象，再按被依赖的先建的顺序创建和修改。
const DROP_TRIGGER: u8 = 1;
const DROP_VIEW: u8 = 2;
const DROP_ROUTINE: u8 = 3;
const DROP_FK: u8 = 4;
const DROP_TABLE: u8 = 5;
const DROP_SEQUENCE: u8 = 6;
const SEQUENCE: u8 = 7;
const ROUTINE: u8 = 8;
const TABLE: u8 = 9;
const ADD_FK: u8 = 10;
/// SQLite 重建表时按旧定义重建表上的触发器，要删除或修改的触发器在重建之后再删。
const LATE_DROP_TRIGGER: u8 = 11;
const VIEW: u8 = 12;
const TRIGGER: u8 = 13;

/// 部署脚本里的一段：一条或几条带结束符的语句，按 (phase, order) 排序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub phase: u8,
    pub order: u32,
    pub sql: String,
}

/// 一个对象的比较结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDiff {
    pub kind: ObjectKind,
    pub name: String,
    pub table: String,
    pub args: String,
    pub status: DiffStatus,
    /// 两侧的定义，用于并排显示；不带库名或模式名。
    pub source_ddl: String,
    pub target_ddl: String,
    /// 同步时顺带发生的变化，如列改名、重建依赖它的视图。
    pub notes: Vec<Msg>,
    /// 会丢失数据的修改。
    pub data_loss: Vec<Msg>,
    /// 无法生成语句的原因。
    pub error: Option<Msg>,
    pub steps: Vec<Step>,
}

impl ObjectDiff {
    fn new(kind: ObjectKind, name: &str, status: DiffStatus) -> Self {
        ObjectDiff {
            kind,
            name: name.to_string(),
            table: String::new(),
            args: String::new(),
            status,
            source_ddl: String::new(),
            target_ddl: String::new(),
            notes: Vec::new(),
            data_loss: Vec::new(),
            error: None,
            steps: Vec::new(),
        }
    }

    fn of(o: &ObjectDef, status: DiffStatus) -> Self {
        ObjectDiff {
            table: o.table.clone(),
            args: o.args.clone(),
            ..ObjectDiff::new(o.kind, &o.name, status)
        }
    }

    fn step(&mut self, phase: u8, order: u32, sql: &str) {
        self.steps.push(Step { phase, order, sql: terminate(sql) });
    }
}

/// 比较的一侧：结构模型和它所在的数据库、模式。
pub struct Side<'a> {
    pub def: &'a SchemaDef,
    pub database: &'a str,
    pub schema: &'a str,
}

impl Side<'_> {
    fn scope(&self, kind: DbKind) -> Scope<'_> {
        Scope { kind, database: self.database, schema: self.schema }
    }

    /// 定义里引用本库（模式）对象时的前缀名。
    fn qualifier(&self, kind: DbKind) -> &str {
        match kind {
            DbKind::Mysql => self.database,
            DbKind::Postgres => self.schema,
            DbKind::Sqlite | DbKind::Redis => "",
        }
    }
}

/// 比较两侧的结构。kinds 是要比较的对象类型；不比较的对象不出现在结果里。
pub fn compare(kind: DbKind, source: &Side, target: &Side, opts: &CompareOptions, kinds: &[ObjectKind]) -> Vec<ObjectDiff> {
    let cx = Ctx { kind, o: opts, src: source, tgt: target, kinds };
    let views = cx.view_orders();
    let mut out = Vec::new();
    // 修改后依赖它的视图要重建的对象（PostgreSQL）：结果下标和目标里的名称。
    let mut roots: Vec<(usize, String)> = Vec::new();
    if kinds.contains(&ObjectKind::Table) {
        cx.tables(&mut out, &mut roots);
    }
    cx.objects(&views, &mut out, &mut roots);
    if kind == DbKind::Postgres {
        cx.rebuild_views(&views, &mut out, &roots);
    }
    out.sort_by_cached_key(|d| (kind_rank(d.kind), cx.key(&d.name), cx.key(&d.table)));
    out
}

/// 把一条语句收成一行。引号里的换行保留；DELIMITER 脚本的换行是语法的一部分，保持原样。
fn one_line(sql: &str) -> String {
    if sql.lines().any(|l| l.trim_start().get(..9).is_some_and(|s| s.eq_ignore_ascii_case("DELIMITER"))) {
        return sql.to_string();
    }
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut quote: Option<char> = None;
    let mut spaced = false;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && q == '\'' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == q {
                if chars.peek() == Some(&q) {
                    out.push(chars.next().unwrap());
                } else {
                    quote = None;
                }
            }
            continue;
        }
        // 行注释吃到行尾，去掉换行会把后面的语句注释掉，这种语句保持原样。
        if c == '-' && chars.peek() == Some(&'-') {
            return sql.to_string();
        }
        if c == '\'' || c == '"' || c == '`' {
            if spaced && !out.is_empty() {
                out.push(' ');
                spaced = false;
            }
            quote = Some(c);
            out.push(c);
            continue;
        }
        if c.is_whitespace() {
            spaced = !out.is_empty();
            continue;
        }
        if spaced {
            out.push(' ');
            spaced = false;
        }
        out.push(c);
    }
    out
}

/// 把选中的部署语句排好顺序、去掉重复，拼成可以执行的脚本；没有语句时返回空字符串。每条语句占一行。
pub fn script(kind: DbKind, database: &str, schema: &str, steps: &[Step]) -> String {
    let mut steps: Vec<&Step> = steps.iter().collect();
    steps.sort_by_key(|s| (s.phase, s.order));
    let mut seen = HashSet::new();
    let body: Vec<String> = steps
        .into_iter()
        .filter(|s| seen.insert((s.phase, s.sql.as_str())))
        .map(|s| one_line(&s.sql))
        .collect();
    if body.is_empty() {
        return String::new();
    }
    let q = |n: &str| kind.quote_ident(n);
    let (head, foot) = match kind {
        DbKind::Mysql => (
            format!("USE {};\nSET FOREIGN_KEY_CHECKS = 0;\n\n", q(database)),
            "\n\nSET FOREIGN_KEY_CHECKS = 1;\n".to_string(),
        ),
        DbKind::Postgres => (
            format!("SET search_path TO {}, public;\nSET check_function_bodies = false;\n\n", q(schema)),
            "\n".to_string(),
        ),
        DbKind::Sqlite | DbKind::Redis => ("PRAGMA foreign_keys = OFF;\n\n".to_string(), "\n\nPRAGMA foreign_keys = ON;\n".to_string()),
    };
    format!("{head}{}{foot}", body.join("\n"))
}

fn kind_rank(k: ObjectKind) -> u8 {
    match k {
        ObjectKind::Table => 0,
        ObjectKind::View => 1,
        ObjectKind::MaterializedView => 2,
        ObjectKind::Function => 3,
        ObjectKind::Procedure => 4,
        ObjectKind::Trigger => 5,
        ObjectKind::Event => 6,
        ObjectKind::Sequence => 7,
    }
}

fn is_view(k: ObjectKind) -> bool {
    matches!(k, ObjectKind::View | ObjectKind::MaterializedView)
}

/// 语句末尾补上分号；最后一行有行注释时分号另起一行。
fn terminate(sql: &str) -> String {
    let s = sql.trim();
    if s.ends_with(';') {
        s.to_string()
    } else if s.lines().last().is_some_and(|l| l.contains("--")) {
        format!("{s}\n;")
    } else {
        format!("{s};")
    }
}

fn join_statements(stmts: &[String]) -> String {
    stmts.iter().map(|s| terminate(s)).collect::<Vec<_>>().join("\n")
}

/// 下标在排序结果里的位置。
fn positions(order: &[usize]) -> Vec<u32> {
    let mut pos = vec![0; order.len()];
    for (p, &i) in order.iter().enumerate() {
        pos[i] = p as u32;
    }
    pos
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 视图的创建和删除顺序，按名称（键）查。
struct ViewOrders {
    create: HashMap<String, u32>,
    drop: HashMap<String, u32>,
}

struct Ctx<'a> {
    kind: DbKind,
    o: &'a CompareOptions,
    src: &'a Side<'a>,
    tgt: &'a Side<'a>,
    kinds: &'a [ObjectKind],
}

impl Ctx<'_> {
    fn key(&self, s: &str) -> String {
        if self.o.ignore_case { s.to_lowercase() } else { s.to_string() }
    }

    fn same_name(&self, a: &str, b: &str) -> bool {
        if self.o.ignore_case { a.to_lowercase() == b.to_lowercase() } else { a == b }
    }

    fn compared(&self, k: ObjectKind) -> bool {
        k != ObjectKind::Table && self.kinds.contains(&k)
    }

    fn tscope(&self) -> Scope<'_> {
        self.tgt.scope(self.kind)
    }

    fn display_scope(&self) -> Scope<'static> {
        Scope { kind: self.kind, database: "", schema: "" }
    }

    /// 比较用的规范形式：按选项去掉空白和注释差异、统一大小写（字符串字面量不变）。
    fn canonical(&self, text: &str) -> String {
        let (ws, case) = (self.o.ignore_whitespace, self.o.ignore_case);
        let text = text.trim();
        if !ws && !case {
            return text.to_string();
        }
        let piece = |p: &str| if case && !p.starts_with('\'') { p.to_lowercase() } else { p.to_string() };
        let mut out = String::new();
        let mut lx = Lexer::new(text);
        let mut last = 0;
        while let Some((s, e, _)) = lx.next() {
            if ws {
                if !out.is_empty() {
                    out.push(' ');
                }
            } else {
                out.push_str(&text[last..s]);
            }
            out.push_str(&piece(&text[s..e]));
            last = e;
        }
        // 引号没有闭合时记号切分提前结束，剩下的部分原样比较。
        let rest = if ws { collapse(&text[lx.i.max(last)..]) } else { text[last..].to_string() };
        if !rest.is_empty() {
            if ws && !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&piece(&rest));
        }
        out
    }

    fn eq_expr(&self, a: &str, b: &str) -> bool {
        a == b || self.canonical(a) == self.canonical(b)
    }

    fn eq_type(&self, a: &str, b: &str) -> bool {
        collapse(a).eq_ignore_ascii_case(&collapse(b))
    }

    // ---------------- 表 ---------------- //

    fn tables(&self, out: &mut Vec<ObjectDiff>, roots: &mut Vec<(usize, String)>) {
        let src = &self.src.def.tables;
        let tgt = &self.tgt.def.tables;
        let create_order = positions(&table_order(src));
        let drop_order = positions(&table_order(tgt));
        for (i, s) in src.iter().enumerate() {
            match tgt.iter().find(|t| self.same_name(&t.name, &s.name)) {
                None => out.push(self.create_table(s, create_order[i])),
                Some(t) => {
                    let (d, destructive) = self.alter_table(s, t, create_order[i]);
                    if destructive {
                        roots.push((out.len(), t.name.clone()));
                    }
                    out.push(d);
                }
            }
        }
        let ts = self.tscope();
        for (i, t) in tgt.iter().enumerate() {
            if src.iter().any(|s| self.same_name(&s.name, &t.name)) {
                continue;
            }
            let mut d = ObjectDiff::new(ObjectKind::Table, &t.name, DiffStatus::Drop);
            d.target_ddl = self.table_ddl(t);
            d.data_loss.push(msg!("sync.loss.dropTable", "删除表 {name} 及其全部数据", name = &t.name));
            let r = ObjRef { kind: ObjectKind::Table, name: t.name.clone(), table: String::new(), args: String::new() };
            d.step(DROP_TABLE, tgt.len() as u32 - drop_order[i], &drop_if_exists(self.kind, &r, &|n| ts.name(n), false));
            out.push(d);
        }
    }

    /// 用于显示的建表语句。PostgreSQL 读到的索引定义带着模式名，生成时换成 scope 里的表名。
    fn table_ddl(&self, t: &TableDef) -> String {
        design::create_table_synced(self.display_scope(), t).map(|s| join_statements(&s)).unwrap_or_default()
    }

    fn create_table(&self, s: &TableDef, order: u32) -> ObjectDiff {
        let mut d = ObjectDiff::new(ObjectKind::Table, &s.name, DiffStatus::Create);
        d.source_ddl = self.table_ddl(s);
        let ts = self.tscope();
        let mut def = s.clone();
        if !self.o.auto_increment {
            def.auto_increment = None;
        }
        match design::create_table_parts(ts, &def) {
            Ok(p) => {
                for sql in p.create.iter().chain(&p.indexes) {
                    d.step(TABLE, order, sql);
                }
                for sql in &p.foreign_keys {
                    d.step(ADD_FK, order, sql);
                }
            }
            Err(e) => d.error = Some(e),
        }
        d
    }

    /// 修改表；第二个值表示是否删除了列或改了列的类型（PostgreSQL 依赖它的视图要重建）。
    fn alter_table(&self, s: &TableDef, t: &TableDef, order: u32) -> (ObjectDiff, bool) {
        let mut d = ObjectDiff::new(ObjectKind::Table, &s.name, DiffStatus::Same);
        d.source_ddl = self.table_ddl(s);
        d.target_ddl = self.table_ddl(t);
        let ts = self.tscope();
        let (new, notes, map) = self.merge(s, t);
        d.notes = notes;
        let old = t;
        let mapc = |n: &String| map.get(n).cloned().unwrap_or_else(|| n.clone());

        // MySQL、PostgreSQL 的外键单独删除和添加，排在所有表修改的前后，避免引用顺序的问题。
        let split_fk = self.kind != DbKind::Sqlite;
        let old_fks: Vec<ForeignKeyDef> = old
            .foreign_keys
            .iter()
            .map(|f| ForeignKeyDef { columns: f.columns.iter().map(mapc).collect(), ..f.clone() })
            .collect();
        let mut alter_new = new.clone();
        if split_fk {
            alter_new.foreign_keys = old_fks.clone();
        }
        let triggers: Vec<String> = if self.kind == DbKind::Sqlite {
            self.tgt
                .def
                .objects
                .iter()
                .filter(|o| o.kind == ObjectKind::Trigger && self.same_name(&o.table, &t.name))
                .map(|o| o.ddl.trim().to_string())
                .collect()
        } else {
            Vec::new()
        };
        let stmts = match design::alter_table_synced(ts, old, &alter_new, &triggers) {
            Ok(s) => s,
            Err(e) => {
                d.status = DiffStatus::Alter;
                d.error = Some(e);
                return (d, false);
            }
        };
        if split_fk {
            for f in old_fks.iter().zip(&old.foreign_keys).filter(|(m, _)| !new.foreign_keys.contains(m)) {
                d.step(DROP_FK, order, &design::drop_foreign_key(ts, &old.name, f.1));
            }
        }
        for sql in &stmts {
            d.step(TABLE, order, sql);
        }
        if split_fk {
            for f in new.foreign_keys.iter().filter(|f| !old_fks.contains(f)) {
                d.step(ADD_FK, order, &design::add_foreign_key(ts, &new.name, f));
            }
        }
        if d.steps.is_empty() {
            return (d, false);
        }
        d.status = DiffStatus::Alter;
        let mut destructive = false;
        for c in &old.columns {
            match new.columns.iter().find(|n| n.orig == c.name) {
                None => {
                    destructive = true;
                    d.data_loss.push(msg!(
                        "sync.loss.dropColumn",
                        "删除列 {column}，这一列的数据会丢失",
                        column = &c.name
                    ));
                }
                Some(n) => {
                    if n.data_type != c.data_type || n.collation != c.collation || n.generated != c.generated {
                        destructive = true;
                    }
                    if n.generated.is_empty() && type_narrows(self.kind, &c.data_type, &n.data_type) {
                        d.data_loss.push(msg!(
                            "sync.loss.changeType",
                            "列 {column} 的类型从 {from} 改为 {to}，可能截断或丢失数据",
                            column = &n.name,
                            from = &c.data_type,
                            to = &n.data_type
                        ));
                    }
                }
            }
        }
        (d, destructive && !stmts.is_empty())
    }

    /// 以源表为准、按比较选项向目标表看齐的定义：可以忽略的差异都取目标的值，
    /// 列的 orig 指向目标表的列。返回定义、提示和目标列名到新列名的对应。
    fn merge(&self, s: &TableDef, t: &TableDef) -> (TableDef, Vec<Msg>, HashMap<String, String>) {
        let o = self.o;
        let mut new = s.clone();
        new.name = t.name.clone();
        let mut notes = Vec::new();
        let mut used = vec![false; t.columns.len()];
        let mut matched: Vec<Option<usize>> = Vec::with_capacity(s.columns.len());
        for c in &s.columns {
            let j = t.columns.iter().position(|tc| self.same_name(&tc.name, &c.name));
            if let Some(j) = j {
                used[j] = true;
            }
            matched.push(j);
        }
        // 同一位置上一边少了一列、另一边多了一列，并且类型相同：当作改名，保留数据。
        for i in 0..matched.len() {
            if matched[i].is_none()
                && i < t.columns.len()
                && !used[i]
                && self.eq_type(&s.columns[i].data_type, &t.columns[i].data_type)
            {
                matched[i] = Some(i);
                used[i] = true;
                notes.push(msg!(
                    "sync.note.renameColumn",
                    "列 {from} 改名为 {to}",
                    from = &t.columns[i].name,
                    to = &s.columns[i].name
                ));
            }
        }
        let mut map = HashMap::new();
        for (c, m) in new.columns.iter_mut().zip(&matched) {
            let Some(j) = *m else {
                c.orig = String::new();
                continue;
            };
            let tc = &t.columns[j];
            c.orig = tc.name.clone();
            if self.same_name(&c.name, &tc.name) {
                c.name = tc.name.clone();
            }
            map.insert(tc.name.clone(), c.name.clone());
            if !o.comments {
                c.comment = tc.comment.clone();
            }
            if !o.charset || c.charset.eq_ignore_ascii_case(&tc.charset) {
                c.charset = tc.charset.clone();
            }
            if !o.charset || c.collation.eq_ignore_ascii_case(&tc.collation) {
                c.collation = tc.collation.clone();
            }
            if self.eq_type(&c.data_type, &tc.data_type) {
                c.data_type = tc.data_type.clone();
            }
            if self.eq_expr(&c.default, &tc.default) {
                c.default = tc.default.clone();
            }
            if self.eq_expr(&c.generated, &tc.generated) {
                c.generated = tc.generated.clone();
            }
            if self.eq_expr(&c.on_update, &tc.on_update) {
                c.on_update = tc.on_update.clone();
            }
        }
        let mapc = |n: &String| map.get(n).cloned().unwrap_or_else(|| n.clone());
        let same_cols = |a: &[String], b: &[String]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.same_name(x, &mapc(y)));

        if same_cols(&s.primary_key, &t.primary_key) {
            new.primary_key = t.primary_key.iter().map(mapc).collect();
            new.primary_key_name = t.primary_key_name.clone();
        }
        new.indexes = s
            .indexes
            .iter()
            .map(|si| {
                t.indexes
                    .iter()
                    .find(|ti| self.same_name(&ti.name, &si.name) && self.same_index(si, ti, &mapc))
                    .map_or_else(
                        || si.clone(),
                        |ti| {
                            let mut x = ti.clone();
                            for p in x.columns.iter_mut().filter(|p| p.expr.is_empty()) {
                                p.column = mapc(&p.column);
                            }
                            x
                        },
                    )
            })
            .collect();
        let rule = |r: &str| if r.is_empty() { "NO ACTION".to_string() } else { r.to_ascii_uppercase() };
        new.foreign_keys = s
            .foreign_keys
            .iter()
            .map(|sf| {
                t.foreign_keys
                    .iter()
                    .find(|tf| {
                        self.same_name(&tf.name, &sf.name)
                            && same_cols(&sf.columns, &tf.columns)
                            && self.same_name(&sf.ref_schema, &tf.ref_schema)
                            && self.same_name(&sf.ref_table, &tf.ref_table)
                            && sf.ref_columns.len() == tf.ref_columns.len()
                            && sf.ref_columns.iter().zip(&tf.ref_columns).all(|(a, b)| self.same_name(a, b))
                            && rule(&sf.on_update) == rule(&tf.on_update)
                            && rule(&sf.on_delete) == rule(&tf.on_delete)
                    })
                    .map_or_else(|| sf.clone(), |tf| ForeignKeyDef { columns: tf.columns.iter().map(mapc).collect(), ..tf.clone() })
            })
            .collect();
        new.checks = s
            .checks
            .iter()
            .map(|sc| {
                t.checks
                    .iter()
                    .find(|tc| self.same_name(&tc.name, &sc.name) && self.eq_expr(&sc.expr, &tc.expr))
                    .unwrap_or(sc)
                    .clone()
            })
            .collect();

        if !o.comments {
            new.comment = t.comment.clone();
        }
        if !o.charset || new.charset.eq_ignore_ascii_case(&t.charset) {
            new.charset = t.charset.clone();
        }
        if !o.charset || new.collation.eq_ignore_ascii_case(&t.collation) {
            new.collation = t.collation.clone();
        }
        if !o.auto_increment {
            new.auto_increment = t.auto_increment;
        }
        if !o.table_options || new.engine.eq_ignore_ascii_case(&t.engine) {
            new.engine = t.engine.clone();
        }
        if !o.table_options || collapse(&new.options).eq_ignore_ascii_case(&collapse(&t.options)) {
            new.options = t.options.clone();
        }
        if !o.table_options || new.row_format.eq_ignore_ascii_case(&t.row_format) {
            new.row_format = t.row_format.clone();
        }
        if !o.table_options {
            new.key_block_size = t.key_block_size;
            new.unlogged = t.unlogged;
            new.tablespace = t.tablespace.clone();
            new.storage = t.storage.clone();
        }
        // 分区和继承是结构的一部分，总是比较；写法上的空白差异不算。
        if collapse(&new.partition_by) == collapse(&t.partition_by) {
            new.partition_by = t.partition_by.clone();
        }
        if collapse(&new.partition_bound) == collapse(&t.partition_bound) {
            new.partition_bound = t.partition_bound.clone();
        }
        if self.same_name(&new.partition_of, &t.partition_of) {
            new.partition_of = t.partition_of.clone();
        }
        if new.inherits.len() == t.inherits.len() && new.inherits.iter().zip(&t.inherits).all(|(a, b)| self.same_name(a, b)) {
            new.inherits = t.inherits.clone();
        }
        new.exclusions = s
            .exclusions
            .iter()
            .map(|sx| {
                t.exclusions
                    .iter()
                    .find(|tx| self.same_name(&tx.name, &sx.name) && self.eq_expr(&sx.expr, &tx.expr))
                    .unwrap_or(sx)
                    .clone()
            })
            .collect();
        (new, notes, map)
    }

    fn same_index(&self, si: &IndexDef, ti: &IndexDef, mapc: &dyn Fn(&String) -> String) -> bool {
        si.unique == ti.unique
            && si.kind.eq_ignore_ascii_case(&ti.kind)
            && si.method.eq_ignore_ascii_case(&ti.method)
            && si.columns.len() == ti.columns.len()
            && si.columns.iter().zip(&ti.columns).all(|(a, b)| {
                self.same_name(&a.column, &mapc(&b.column)) && self.eq_expr(&a.expr, &b.expr) && a.length == b.length && a.desc == b.desc
            })
            && self.canonical(&design::index_tail(self.kind, &si.sql)) == self.canonical(&design::index_tail(self.kind, &ti.sql))
            && design::index_only(&si.sql) == design::index_only(&ti.sql)
            && self.same_name(&si.attach_to, &ti.attach_to)
    }

    // ---------------- 其他对象 ---------------- //

    /// 按结构化模型比较：名称、参数、触发时机等逐项比较，主体和表达式按比较选项规范化后比较。
    fn same_model(&self, a: &ObjModel, b: &ObjModel) -> bool {
        let list = |x: &[String], y: &[String], eq: &dyn Fn(&str, &str) -> bool| {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| eq(p, q))
        };
        self.same_name(&a.table, &b.table)
            && list(&a.columns, &b.columns, &|p, q| self.same_name(p, q))
            && a.params.len() == b.params.len()
            && a.params.iter().zip(&b.params).all(|(p, q)| {
                p.mode == q.mode && self.eq_expr(&p.def, &q.def) && self.eq_expr(&p.default, &q.default)
            })
            && self.eq_expr(&a.returns, &b.returns)
            && a.timing == b.timing
            && list(&a.events, &b.events, &|p, q| self.eq_expr(p, q))
            && a.row_level == b.row_level
            && self.eq_expr(&a.schedule, &b.schedule)
            && list(&a.options, &b.options, &|p, q| self.eq_expr(p, q))
            && self.eq_expr(&a.body, &b.body)
            && (!self.o.comments || a.comment == b.comment)
            && a.sequence == b.sequence
    }

    fn same_obj(&self, a: &ObjectDef, b: &ObjectDef) -> bool {
        a.kind == b.kind && self.same_name(&a.name, &b.name) && self.same_name(&a.table, &b.table) && collapse(&a.args) == collapse(&b.args)
    }

    fn target_views(&self) -> Vec<&ObjectDef> {
        self.tgt.def.objects.iter().filter(|o| is_view(o.kind)).collect()
    }

    fn source_views(&self) -> Vec<&ObjectDef> {
        self.src.def.objects.iter().filter(|o| is_view(o.kind) && self.compared(o.kind)).collect()
    }

    fn view_orders(&self) -> ViewOrders {
        let tviews = self.target_views();
        let mut all: Vec<&ObjectDef> = self.source_views();
        for t in &tviews {
            if !all.iter().any(|s| self.same_obj(s, t)) {
                all.push(t);
            }
        }
        let rank = |list: &[&ObjectDef]| -> Vec<String> {
            sort_views(list.iter().map(|o| (o.obj_ref(), o.ddl.clone())).collect()).into_iter().map(|(r, _)| self.key(&r.name)).collect()
        };
        let create = rank(&all).into_iter().enumerate().map(|(i, k)| (k, i as u32)).collect();
        let dropped = rank(&tviews);
        let n = dropped.len() as u32;
        let drop = dropped.into_iter().enumerate().map(|(i, k)| (k, n - i as u32)).collect();
        ViewOrders { create, drop }
    }

    /// 显示用的定义：去掉本库（模式）的前缀和 MySQL 的 DEFINER。
    fn display(&self, o: &ObjectDef, side: &Side) -> String {
        let s = requalify(self.kind, &o.ddl, side.qualifier(self.kind), "");
        let s = if self.kind == DbKind::Mysql { strip_definer(&s) } else { s };
        s.trim().to_string()
    }

    fn normalized(&self, o: &ObjectDef, side: &Side) -> String {
        let s = self.display(o, side);
        let s = if self.kind == DbKind::Postgres && !self.o.comments { without_comment_on(self.kind, &s).0 } else { s };
        self.canonical(&s)
    }

    /// 在目标中创建源对象的语句。
    fn create_sql(&self, s: &ObjectDef) -> String {
        let sql = requalify(self.kind, &s.ddl, self.src.qualifier(self.kind), self.tgt.qualifier(self.kind));
        let sql = if self.kind == DbKind::Mysql { strip_definer(&sql) } else { sql };
        terminate(&sql)
    }

    fn drop_sql(&self, t: &ObjectDef) -> String {
        let ts = self.tscope();
        drop_if_exists(self.kind, &t.obj_ref(), &|n| ts.name(n), false)
    }

    fn drop_phase(&self, k: ObjectKind) -> u8 {
        match k {
            ObjectKind::Trigger if self.kind == DbKind::Sqlite => LATE_DROP_TRIGGER,
            ObjectKind::Trigger => DROP_TRIGGER,
            ObjectKind::View | ObjectKind::MaterializedView => DROP_VIEW,
            ObjectKind::Sequence => DROP_SEQUENCE,
            ObjectKind::Table => DROP_TABLE,
            ObjectKind::Function | ObjectKind::Procedure | ObjectKind::Event => DROP_ROUTINE,
        }
    }

    fn create_phase(k: ObjectKind) -> u8 {
        match k {
            ObjectKind::Trigger | ObjectKind::Event => TRIGGER,
            ObjectKind::View | ObjectKind::MaterializedView => VIEW,
            ObjectKind::Sequence => SEQUENCE,
            ObjectKind::Table => TABLE,
            ObjectKind::Function | ObjectKind::Procedure => ROUTINE,
        }
    }

    fn objects(&self, views: &ViewOrders, out: &mut Vec<ObjectDiff>, roots: &mut Vec<(usize, String)>) {
        let src: Vec<&ObjectDef> = self.src.def.objects.iter().filter(|o| self.compared(o.kind)).collect();
        let tgt: Vec<&ObjectDef> = self.tgt.def.objects.iter().filter(|o| self.compared(o.kind)).collect();
        let create_order = |o: &ObjectDef| if is_view(o.kind) { views.create.get(&self.key(&o.name)).copied().unwrap_or(0) } else { 0 };
        let drop_order = |o: &ObjectDef| if is_view(o.kind) { views.drop.get(&self.key(&o.name)).copied().unwrap_or(0) } else { 0 };
        for s in &src {
            let Some(t) = tgt.iter().find(|t| self.same_obj(s, t)) else {
                let mut d = ObjectDiff::of(s, DiffStatus::Create);
                d.source_ddl = self.display(s, self.src);
                d.step(Self::create_phase(s.kind), create_order(s), &self.create_sql(s));
                out.push(d);
                continue;
            };
            let mut d = ObjectDiff::of(s, DiffStatus::Same);
            d.source_ddl = self.display(s, self.src);
            d.target_ddl = self.display(t, self.tgt);
            let models = model::parse(self.kind, s.kind, &d.source_ddl).zip(model::parse(self.kind, t.kind, &d.target_ddl));
            let same = match &models {
                Some((a, b)) => self.same_model(a, b),
                None => self.normalized(s, self.src) == self.normalized(t, self.tgt),
            };
            if same {
                out.push(d);
                continue;
            }
            d.status = DiffStatus::Alter;
            let create = self.create_sql(s);
            let pg = self.kind == DbKind::Postgres;
            // 序列按模型只改变了的选项，保留当前值。
            let seq_alter = models.as_ref().and_then(|(a, b)| {
                let (sa, sb) = (a.sequence.as_ref()?, b.sequence.as_ref()?);
                let name = self.tscope().name(&t.name);
                let mut stmts = Vec::new();
                let clauses = sa.alter_clauses(sb);
                if !clauses.is_empty() {
                    stmts.push(format!("ALTER SEQUENCE {name} {}", clauses.join(" ")));
                }
                if pg && self.o.comments && a.comment != b.comment {
                    let value = if a.comment.is_empty() { "NULL".to_string() } else { format!("'{}'", a.comment.replace('\'', "''")) };
                    stmts.push(format!("COMMENT ON SEQUENCE {name} IS {value}"));
                }
                Some(stmts)
            });
            match s.kind {
                ObjectKind::Sequence if seq_alter.is_some() => {
                    for sql in seq_alter.unwrap_or_default() {
                        d.step(SEQUENCE, 0, &sql);
                    }
                }
                ObjectKind::Function | ObjectKind::Procedure if pg => {
                    d.step(ROUTINE, 0, &create);
                    // CREATE OR REPLACE 不会去掉原来的注释。
                    if self.o.comments && !without_comment_on(self.kind, &s.ddl).1 && without_comment_on(self.kind, &t.ddl).1 {
                        let what = if s.kind == ObjectKind::Procedure { "PROCEDURE" } else { "FUNCTION" };
                        d.step(ROUTINE, 0, &format!("COMMENT ON {what} {}({}) IS NULL", self.tscope().name(&t.name), t.args));
                    }
                }
                ObjectKind::Sequence if pg && create.starts_with("CREATE SEQUENCE ") => {
                    d.step(SEQUENCE, 0, &create.replacen("CREATE SEQUENCE ", "ALTER SEQUENCE ", 1));
                }
                k => {
                    d.step(self.drop_phase(k), drop_order(t), &self.drop_sql(t));
                    d.step(Self::create_phase(k), create_order(s), &create);
                    if pg && is_view(k) {
                        roots.push((out.len(), t.name.clone()));
                    }
                }
            }
            out.push(d);
        }
        for t in &tgt {
            if src.iter().any(|s| self.same_obj(s, t)) {
                continue;
            }
            let mut d = ObjectDiff::of(t, DiffStatus::Drop);
            d.target_ddl = self.display(t, self.tgt);
            d.step(self.drop_phase(t.kind), drop_order(t), &self.drop_sql(t));
            out.push(d);
        }
    }

    /// PostgreSQL 删除列、改列类型或重建视图时，依赖它的视图会阻止修改：先删除这些视图，修改后再按定义重建。
    fn rebuild_views(&self, views: &ViewOrders, out: &mut [ObjectDiff], roots: &[(usize, String)]) {
        let tviews = self.target_views();
        let sviews = self.source_views();
        for (di, root) in roots {
            let mut found: Vec<usize> = Vec::new();
            let mut frontier = vec![root.clone()];
            while let Some(name) = frontier.pop() {
                for (vi, v) in tviews.iter().enumerate() {
                    if found.contains(&vi) || self.same_name(&v.name, root) || self.same_name(&v.name, &name) {
                        continue;
                    }
                    if mentions(&v.ddl, &name) {
                        found.push(vi);
                        frontier.push(v.name.clone());
                    }
                }
            }
            let d = &mut out[*di];
            for vi in found {
                let v = tviews[vi];
                let k = self.key(&v.name);
                let create = match sviews.iter().find(|s| self.same_obj(s, v)) {
                    Some(s) => self.create_sql(s),
                    None => terminate(&v.ddl),
                };
                d.step(DROP_VIEW, views.drop.get(&k).copied().unwrap_or(0), &self.drop_sql(v));
                d.step(VIEW, views.create.get(&k).copied().unwrap_or(0), &create);
                d.notes.push(msg!("sync.note.rebuildView", "重建依赖它的视图 {name}", name = &v.name));
            }
        }
    }
}

/// 把定义里 from 库（模式）的前缀换成 to；to 为空时去掉前缀。
/// 识别带引号的写法，PostgreSQL 还识别不带引号的小写名称。
pub fn requalify(kind: DbKind, text: &str, from: &str, to: &str) -> String {
    if from.is_empty() || from == to {
        return text.to_string();
    }
    let quoted = format!("{}.", kind.quote_ident(from));
    let simple = from.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && from.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$');
    let plain = (kind == DbKind::Postgres && simple).then(|| format!("{from}."));
    let repl = if to.is_empty() { String::new() } else { format!("{}.", kind.quote_ident(to)) };
    let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '"' | '`' | '.');
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if !text[..i].chars().next_back().is_some_and(ident) {
            let hit = [Some(quoted.as_str()), plain.as_deref()].into_iter().flatten().find(|p| rest.starts_with(p));
            if let Some(p) = hit {
                out.push_str(&repl);
                i += p.len();
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 去掉 MySQL 定义开头的 DEFINER=用户@主机：同步时由执行脚本的用户成为定义者。
pub fn strip_definer(text: &str) -> String {
    let upper = text.to_ascii_uppercase();
    let Some(i) = upper.find("DEFINER=") else {
        return text.to_string();
    };
    let Some(c) = upper[..i].find("CREATE") else {
        return text.to_string();
    };
    let header = upper[c + "CREATE".len()..i]
        .split(|ch: char| ch.is_ascii_whitespace() || ch == '=')
        .all(|w| matches!(w, "" | "OR" | "REPLACE" | "ALGORITHM" | "UNDEFINED" | "MERGE" | "TEMPTABLE"));
    if !header {
        return text.to_string();
    }
    let b = text.as_bytes();
    let mut j = i + "DEFINER=".len();
    let mut quote: Option<u8> = None;
    while j < b.len() {
        let c = b[j];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, b'`' | b'\'' | b'"') => quote = Some(c),
            None if c.is_ascii_whitespace() => break,
            None => {}
        }
        j += 1;
    }
    while j < b.len() && b[j].is_ascii_whitespace() {
        j += 1;
    }
    format!("{}{}", &text[..i], &text[j..])
}

/// 去掉 PostgreSQL 定义里的 COMMENT ON 语句；第二个值表示原来有没有。
fn without_comment_on(kind: DbKind, ddl: &str) -> (String, bool) {
    let mut had = false;
    let kept: Vec<&str> = split(ddl, kind)
        .iter()
        .map(|s| s.text(ddl))
        .filter(|t| {
            let c = t.trim_start().get(..10).is_some_and(|h| h.eq_ignore_ascii_case("COMMENT ON"));
            had |= c;
            !c
        })
        .collect();
    (kept.join("\n"), had)
}

/// 列类型从 from 改成 to 时是否可能截断或丢失数据。判断不了时按会丢失处理。
pub fn type_narrows(kind: DbKind, from: &str, to: &str) -> bool {
    let (a, b) = (collapse(from).to_ascii_lowercase(), collapse(to).to_ascii_lowercase());
    if a == b {
        return false;
    }
    if kind == DbKind::Sqlite {
        let (x, y) = (affinity(&a), affinity(&b));
        return x != y && !matches!((x, y), (Affinity::Integer, Affinity::Real | Affinity::Numeric) | (_, Affinity::Text | Affinity::Blob));
    }
    if a.contains("unsigned") != b.contains("unsigned") {
        return true;
    }
    let (ba, pa) = split_type(&a);
    let (bb, pb) = split_type(&b);
    if let (Some(x), Some(y)) = (int_digits(&ba), int_digits(&bb)) {
        return y < x;
    }
    if let Some(x) = int_digits(&ba) {
        if is_decimal(&bb) {
            let p = num(&pb, 0).unwrap_or(if kind == DbKind::Mysql { 10 } else { u64::MAX });
            return p.saturating_sub(num(&pb, 1).unwrap_or(0)) < x;
        }
        if let Some(y) = float_rank(&bb) {
            return x > 10 || y == 0 && x > 5;
        }
        if let Some(cap) = text_cap(kind, &bb, &pb) {
            return cap < x + 1;
        }
        return true;
    }
    if is_decimal(&ba) && is_decimal(&bb) {
        let (p1, s1) = (num(&pa, 0).unwrap_or(u64::MAX), num(&pa, 1).unwrap_or(0));
        let (p2, s2) = (num(&pb, 0).unwrap_or(u64::MAX), num(&pb, 1).unwrap_or(0));
        return s2 < s1 || p2.saturating_sub(s2) < p1.saturating_sub(s1);
    }
    if let (Some(x), Some(y)) = (float_rank(&ba), float_rank(&bb)) {
        return y < x;
    }
    if let (Some(x), Some(y)) = (text_cap(kind, &ba, &pa), text_cap(kind, &bb, &pb)) {
        return y < x;
    }
    if ba == bb {
        if pb.is_empty() {
            return false;
        }
        if pa.is_empty() {
            return true;
        }
        let nums = |p: &[String]| p.iter().map(|x| x.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
        return match (nums(&pa), nums(&pb)) {
            (Some(x), Some(y)) => y.len() < x.len() || x.iter().zip(&y).any(|(o, n)| n < o),
            // enum、set：新的取值要包含原来的全部取值。
            _ => !pa.iter().all(|v| pb.contains(v)),
        };
    }
    true
}

/// 类型的名称（去掉括号里的参数和 unsigned、zerofill）和参数。
fn split_type(t: &str) -> (String, Vec<String>) {
    let (base, params) = match (t.find('('), t.rfind(')')) {
        (Some(l), Some(r)) if l < r => {
            let params = t[l + 1..r].split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
            (format!("{} {}", &t[..l], &t[r + 1..]), params)
        }
        _ => (t.to_string(), Vec::new()),
    };
    let base = base.split_whitespace().filter(|w| !matches!(*w, "unsigned" | "zerofill")).collect::<Vec<_>>().join(" ");
    (base, params)
}

fn num(p: &[String], i: usize) -> Option<u64> {
    p.get(i).and_then(|x| x.parse().ok())
}

/// 整数类型能表示的十进制位数。
fn int_digits(base: &str) -> Option<u64> {
    Some(match base {
        "tinyint" => 3,
        "smallint" | "int2" | "smallserial" => 5,
        "mediumint" => 8,
        "int" | "integer" | "int4" | "serial" => 10,
        "bigint" | "int8" | "bigserial" => 19,
        _ => return None,
    })
}

fn is_decimal(base: &str) -> bool {
    matches!(base, "decimal" | "numeric" | "dec" | "fixed")
}

fn float_rank(base: &str) -> Option<u8> {
    match base {
        "real" | "float4" | "float" => Some(0),
        "double" | "double precision" | "float8" => Some(1),
        _ => None,
    }
}

/// 文本和二进制类型能存的最大长度。
fn text_cap(kind: DbKind, base: &str, p: &[String]) -> Option<u64> {
    let n = num(p, 0);
    Some(match base {
        "char" | "character" | "nchar" | "binary" | "bpchar" => n.unwrap_or(1),
        "varchar" | "character varying" | "nvarchar" | "varbinary" => n.unwrap_or(u64::MAX),
        "tinytext" | "tinyblob" => 255,
        "text" | "blob" if kind == DbKind::Mysql => 65_535,
        "mediumtext" | "mediumblob" => 16_777_215,
        "text" | "blob" | "bytea" | "longtext" | "longblob" | "clob" => u64::MAX,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

/// SQLite 按类型名确定的亲和类型。
fn affinity(t: &str) -> Affinity {
    let u = t.to_ascii_uppercase();
    if u.contains("INT") {
        Affinity::Integer
    } else if u.contains("CHAR") || u.contains("CLOB") || u.contains("TEXT") {
        Affinity::Text
    } else if u.contains("BLOB") || u.is_empty() {
        Affinity::Blob
    } else if u.contains("REAL") || u.contains("FLOA") || u.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::schema::{CheckDef, ColumnDef, IndexPart};

    #[test]
    fn script_statement_is_one_line() {
        let flat = one_line("ALTER TABLE `db`.`t`\n  ADD COLUMN `a` int,\n  ADD COLUMN `b` int COMMENT 'a\nb';");
        assert_eq!(flat, "ALTER TABLE `db`.`t` ADD COLUMN `a` int, ADD COLUMN `b` int COMMENT 'a\nb';");
        assert!(one_line("DELIMITER $$\nCREATE PROCEDURE `p`()\nBEGIN SELECT 1; END$$\nDELIMITER ;").contains('\n'));
        assert_eq!(one_line("SELECT 1 -- keep\nFROM t"), "SELECT 1 -- keep\nFROM t");
    }

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef { name: name.into(), data_type: ty.into(), orig: name.into(), ..Default::default() }
    }

    fn table(name: &str, cols: &[(&str, &str)]) -> TableDef {
        TableDef {
            name: name.into(),
            columns: cols.iter().map(|(n, t)| col(n, t)).collect(),
            primary_key: vec![cols[0].0.into()],
            ..Default::default()
        }
    }

    fn index(name: &str, cols: &[&str]) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: cols.iter().map(|c| IndexPart { column: c.to_string(), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    fn obj(kind: ObjectKind, name: &str, ddl: &str) -> ObjectDef {
        ObjectDef { kind, name: name.into(), table: String::new(), args: String::new(), ddl: ddl.into() }
    }

    fn all_kinds() -> Vec<ObjectKind> {
        use ObjectKind::*;
        vec![Table, View, MaterializedView, Function, Procedure, Trigger, Event, Sequence]
    }

    fn run(kind: DbKind, src: &SchemaDef, tgt: &SchemaDef, o: &CompareOptions) -> Vec<ObjectDiff> {
        let (sdb, tdb) = match kind {
            DbKind::Mysql => ("shop", "shop2"),
            _ => ("main", "main"),
        };
        let (ss, ts) = if kind == DbKind::Postgres { ("public", "tgt") } else { ("", "") };
        let source = Side { def: src, database: sdb, schema: ss };
        let target = Side { def: tgt, database: tdb, schema: ts };
        compare(kind, &source, &target, o, &all_kinds())
    }

    fn find<'a>(d: &'a [ObjectDiff], name: &str) -> &'a ObjectDiff {
        d.iter().find(|x| x.name == name).unwrap()
    }

    fn all_steps(d: &[ObjectDiff]) -> Vec<Step> {
        d.iter().flat_map(|x| x.steps.clone()).collect()
    }

    #[test]
    fn identical_schemas_are_same() {
        let mut t = table("t", &[("id", "int"), ("name", "varchar(20)")]);
        t.indexes.push(index("idx_name", &["name"]));
        let def = SchemaDef { tables: vec![t], objects: vec![obj(ObjectKind::View, "v", "CREATE VIEW `shop`.`v` AS select 1")] };
        let mut tgt = def.clone();
        tgt.objects[0].ddl = "CREATE  VIEW `shop2`.`v`\nAS select 1".into();
        let d = run(DbKind::Mysql, &def, &tgt, &CompareOptions::default());
        assert!(d.iter().all(|x| x.status == DiffStatus::Same), "{d:#?}");
        assert!(script(DbKind::Mysql, "shop2", "", &all_steps(&d)).is_empty());
    }

    #[test]
    fn mysql_alter_with_foreign_keys_and_ordering() {
        let mut orders = table("orders", &[("id", "int"), ("customer_id", "int"), ("note", "varchar(50)")]);
        orders.foreign_keys.push(ForeignKeyDef {
            name: "fk_customer".into(),
            columns: vec!["customer_id".into()],
            ref_table: "customer".into(),
            ref_columns: vec!["id".into()],
            ..Default::default()
        });
        let customer = table("customer", &[("id", "int")]);
        let src = SchemaDef { tables: vec![orders.clone(), customer], objects: Vec::new() };
        let mut old = orders.clone();
        old.foreign_keys.clear();
        old.columns[2].data_type = "varchar(100)".into();
        old.columns.push(col("legacy", "int"));
        old.comment = "旧".into();
        let tgt = SchemaDef { tables: vec![old, table("gone", &[("id", "int")])], objects: Vec::new() };

        let d = run(DbKind::Mysql, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "customer").status, DiffStatus::Create);
        assert_eq!(find(&d, "gone").status, DiffStatus::Drop);
        let orders = find(&d, "orders");
        assert_eq!(orders.status, DiffStatus::Alter);
        assert_eq!(orders.data_loss.len(), 2, "{:?}", orders.data_loss);
        let sql = script(DbKind::Mysql, "shop2", "", &all_steps(&d));
        let pos = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s} not in {sql}"));
        assert!(sql.starts_with("USE `shop2`;\nSET FOREIGN_KEY_CHECKS = 0;"));
        assert!(pos("DROP TABLE IF EXISTS `shop2`.`gone`;") < pos("CREATE TABLE `shop2`.`customer`"));
        assert!(pos("CREATE TABLE `shop2`.`customer`") < pos("ADD CONSTRAINT `fk_customer`"));
        assert!(pos("DROP COLUMN `legacy`") < pos("ADD CONSTRAINT `fk_customer`"));
        assert!(sql.contains("COMMENT=''"));

        // 不比较注释时不改注释。
        let o = CompareOptions { comments: false, ..Default::default() };
        let d = run(DbKind::Mysql, &src, &tgt, &o);
        assert!(!script(DbKind::Mysql, "shop2", "", &all_steps(&d)).contains("COMMENT="));
    }

    #[test]
    fn rename_detection_and_case() {
        let src = SchemaDef { tables: vec![table("t", &[("id", "int"), ("title", "text")])], objects: Vec::new() };
        let tgt = SchemaDef { tables: vec![table("T", &[("ID", "INT"), ("name", "text")])], objects: Vec::new() };
        let o = CompareOptions { ignore_case: true, ..Default::default() };
        let d = run(DbKind::Postgres, &src, &tgt, &o);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].notes.len(), 1);
        assert!(d[0].data_loss.is_empty());
        assert_eq!(
            d[0].steps.iter().map(|s| s.sql.as_str()).collect::<Vec<_>>(),
            ["ALTER TABLE \"tgt\".\"T\" RENAME COLUMN \"name\" TO \"title\";"]
        );
    }

    #[test]
    fn sqlite_rebuild_keeps_triggers() {
        let mut s = table("t", &[("id", "integer"), ("a", "text")]);
        s.checks.push(CheckDef { name: "ck".into(), expr: "a <> ''".into() });
        let trg = ObjectDef { table: "t".into(), ..obj(ObjectKind::Trigger, "trg", "CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END") };
        let src = SchemaDef { tables: vec![s], objects: vec![trg.clone()] };
        let tgt = SchemaDef { tables: vec![table("t", &[("id", "integer"), ("a", "text")])], objects: vec![trg] };
        let d = run(DbKind::Sqlite, &src, &tgt, &CompareOptions::default());
        let sql = script(DbKind::Sqlite, "main", "", &all_steps(&d));
        assert!(sql.starts_with("PRAGMA foreign_keys = OFF;"));
        assert!(sql.contains("CONSTRAINT \"ck\" CHECK (a <> '')"));
        assert!(sql.contains("CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END;"));
        assert_eq!(find(&d, "trg").status, DiffStatus::Same);
    }

    #[test]
    fn postgres_rebuilds_dependent_views() {
        let src = SchemaDef {
            tables: vec![table("t", &[("id", "integer")])],
            objects: vec![
                obj(ObjectKind::View, "v1", "CREATE OR REPLACE VIEW public.v1 AS\n SELECT t.id FROM t;"),
                obj(ObjectKind::View, "v2", "CREATE OR REPLACE VIEW public.v2 AS\n SELECT v1.id FROM v1;"),
            ],
        };
        let tgt = SchemaDef {
            tables: vec![table("t", &[("id", "integer"), ("extra", "text")])],
            objects: vec![
                obj(ObjectKind::View, "v1", "CREATE OR REPLACE VIEW tgt.v1 AS\n SELECT t.id FROM t;"),
                obj(ObjectKind::View, "v2", "CREATE OR REPLACE VIEW tgt.v2 AS\n SELECT v1.id FROM v1;"),
            ],
        };
        let d = run(DbKind::Postgres, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "v1").status, DiffStatus::Same);
        let t = find(&d, "t");
        assert_eq!(t.notes.len(), 2);
        let sql = script(DbKind::Postgres, "", "tgt", &t.steps);
        let pos = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s} not in {sql}"));
        assert!(sql.starts_with("SET search_path TO \"tgt\", public;"));
        assert!(pos("DROP VIEW IF EXISTS \"tgt\".\"v2\"") < pos("DROP VIEW IF EXISTS \"tgt\".\"v1\""));
        assert!(pos("DROP VIEW IF EXISTS \"tgt\".\"v1\"") < pos("DROP COLUMN \"extra\""));
        assert!(pos("DROP COLUMN \"extra\"") < pos("CREATE OR REPLACE VIEW \"tgt\".v1"));
        assert!(pos("CREATE OR REPLACE VIEW \"tgt\".v1") < pos("CREATE OR REPLACE VIEW \"tgt\".v2"));
    }

    #[test]
    fn objects_alter_create_drop() {
        let src = SchemaDef {
            tables: Vec::new(),
            objects: vec![
                obj(ObjectKind::Procedure, "p", "DELIMITER $$\nCREATE DEFINER=`root`@`%` PROCEDURE `p`()\nBEGIN SELECT 2; END$$\nDELIMITER ;"),
                obj(ObjectKind::Function, "f", "DELIMITER $$\nCREATE DEFINER=`a`@`localhost` FUNCTION `f`() RETURNS int\nRETURN 1$$\nDELIMITER ;"),
            ],
        };
        let tgt = SchemaDef {
            tables: Vec::new(),
            objects: vec![
                obj(ObjectKind::Procedure, "p", "DELIMITER $$\nCREATE DEFINER=`root`@`%` PROCEDURE `p`()\nBEGIN SELECT 1; END$$\nDELIMITER ;"),
                obj(ObjectKind::Function, "f", "DELIMITER $$\nCREATE DEFINER=`b`@`%` FUNCTION `f`() RETURNS int\n  RETURN 1$$\nDELIMITER ;"),
                obj(ObjectKind::Event, "e", "DELIMITER $$\nCREATE EVENT `e` ON SCHEDULE EVERY 1 DAY DO SELECT 1$$\nDELIMITER ;"),
            ],
        };
        let d = run(DbKind::Mysql, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "f").status, DiffStatus::Same);
        assert_eq!(find(&d, "e").status, DiffStatus::Drop);
        let p = find(&d, "p");
        assert_eq!(p.status, DiffStatus::Alter);
        assert_eq!(p.steps[0].sql, "DROP PROCEDURE IF EXISTS `shop2`.`p`;");
        assert_eq!(p.steps[1].sql, "DELIMITER $$\nCREATE PROCEDURE `p`()\nBEGIN SELECT 2; END$$\nDELIMITER ;");
        assert!(!p.source_ddl.contains("DEFINER="));
    }

    #[test]
    fn requalify_names() {
        assert_eq!(
            requalify(DbKind::Postgres, "CREATE FUNCTION public.f() ... \"public\".t, xpublic.t, a.public.t", "public", "tgt"),
            "CREATE FUNCTION \"tgt\".f() ... \"tgt\".t, xpublic.t, a.public.t"
        );
        assert_eq!(requalify(DbKind::Mysql, "select `shop`.`t`.`id` from `shop`.`t`", "shop", ""), "select `t`.`id` from `t`");
        assert_eq!(requalify(DbKind::Mysql, "shop.t", "shop", "x"), "shop.t");
    }

    #[test]
    fn definer_and_canonical() {
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`ro ot`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(strip_definer("CREATE VIEW v AS SELECT 'DEFINER=x'"), "CREATE VIEW v AS SELECT 'DEFINER=x'");
        let o = CompareOptions { ignore_case: true, ..Default::default() };
        let src = SchemaDef::default();
        let side = Side { def: &src, database: "", schema: "" };
        let cx = Ctx { kind: DbKind::Postgres, o: &o, src: &side, tgt: &side, kinds: &[] };
        assert_eq!(cx.canonical("SELECT  A -- note\n FROM \"T\" WHERE x = 'Ab'"), "select a from \"t\" where x = 'Ab'");
        assert_eq!(cx.canonical("SELECT 'open"), "select 'open");
    }

    #[test]
    fn narrowing() {
        let m = DbKind::Mysql;
        assert!(type_narrows(m, "varchar(50)", "varchar(20)"));
        assert!(!type_narrows(m, "varchar(20)", "varchar(50)"));
        assert!(!type_narrows(m, "varchar(255)", "text"));
        assert!(type_narrows(m, "text", "varchar(100)"));
        assert!(type_narrows(m, "bigint", "int"));
        assert!(!type_narrows(m, "int(11)", "bigint"));
        assert!(type_narrows(m, "int", "int unsigned"));
        assert!(type_narrows(m, "decimal(10,2)", "decimal(10,4)"));
        assert!(!type_narrows(m, "decimal(10,2)", "decimal(12,2)"));
        assert!(!type_narrows(m, "enum('a','b')", "enum('a','b','c')"));
        assert!(type_narrows(m, "enum('a','b')", "enum('a')"));
        assert!(type_narrows(m, "datetime", "date"));
        assert!(!type_narrows(DbKind::Postgres, "timestamp(3) without time zone", "timestamp(6) without time zone"));
        assert!(!type_narrows(DbKind::Postgres, "integer", "numeric"));
        assert!(!type_narrows(DbKind::Sqlite, "INTEGER", "TEXT"));
        assert!(type_narrows(DbKind::Sqlite, "TEXT", "INTEGER"));
    }
}
