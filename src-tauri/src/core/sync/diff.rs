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
use crate::core::schema::{CheckDef, ColumnDef, ForeignKeyDef, IndexDef, IndexPart, TableDef};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design;
use crate::core::sql::lexer::Lexer;
use crate::core::sql::split::{finish, split};
use crate::core::sql::{partition, plsql, tsql_objects};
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
    pub table_options: bool,
    /// 比较主键。
    pub primary_key: bool,
    /// 比较索引和唯一约束。
    pub indexes: bool,
    /// 比较外键。
    pub foreign_keys: bool,
    /// 比较检查约束和排除约束。
    pub checks: bool,
    /// 比较分区和继承。
    pub partitions: bool,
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
            primary_key: true,
            indexes: true,
            foreign_keys: true,
            checks: true,
            partitions: true,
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

/// 表内可单独选择同步的细项分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TableItemKind {
    Column,
    PrimaryKey,
    Index,
    ForeignKey,
    Check,
    Option,
}

/// 单个细项内某一项属性的具体变化（“改动了什么”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemChange {
    pub field: String,
    pub source: String,
    pub target: String,
}

/// 表内一项可单独勾选的差异（字段、主键、索引、外键、检查/排除约束、表属性）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableItemDiff {
    pub id: String,
    pub kind: TableItemKind,
    pub name: String,
    pub source_name: String,
    pub target_name: String,
    pub status: DiffStatus,
    pub source_def: String,
    pub target_def: String,
    pub changes: Vec<ItemChange>,
    pub data_loss: Option<Msg>,
    pub requires: Vec<String>,
}

// 部署语句的阶段：先删除依赖别人的对象，再按被依赖的先建的顺序创建和修改。
const DROP_TRIGGER: u8 = 1;
const DROP_VIEW: u8 = 2;
const DROP_ROUTINE: u8 = 3;
const DROP_FK: u8 = 4;
const DROP_TABLE: u8 = 5;
const DROP_TYPE: u8 = 6;
const DROP_SEQUENCE: u8 = 7;
const SEQUENCE: u8 = 8;
/// 表的列和例程的参数可能用到自定义类型。
const TYPE: u8 = 9;
const ROUTINE: u8 = 10;
const TABLE: u8 = 11;
const ADD_FK: u8 = 12;
/// SQLite 重建表时按旧定义重建表上的触发器，要删除或修改的触发器在重建之后再删。
const LATE_DROP_TRIGGER: u8 = 13;
const VIEW: u8 = 14;
const TRIGGER: u8 = 15;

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
    /// 表内可单独勾选同步的细项；非表对象、相同或整表删除时为空。
    pub items: Vec<TableItemDiff>,
}

/// 前端勾选的一个对象：items 为 None 表示同步该对象的全部变更，为 Some 时只同步选中的表内细项 ID。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ObjectSelection {
    pub kind: ObjectKind,
    pub name: String,
    pub table: String,
    pub args: String,
    pub items: Option<Vec<String>>,
}

impl Default for ObjectSelection {
    fn default() -> Self {
        ObjectSelection {
            kind: ObjectKind::Table,
            name: String::new(),
            table: String::new(),
            args: String::new(),
            items: None,
        }
    }
}

/// 按选中项生成的同步计划与脚本。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanOut {
    pub script: String,
    /// 不含库切换与外键开关头尾的语句预览（保留多行可读排版，用于单对象预览）。
    pub preview: String,
    pub statements: usize,
    pub notes: Vec<Msg>,
    pub data_loss: Vec<Msg>,
    pub error: Option<Msg>,
    pub drops: usize,
    pub losses: usize,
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
            items: Vec::new(),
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
        self.steps.push(Step {
            phase,
            order,
            sql: terminate(sql),
        });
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
        Scope {
            kind,
            database: self.database,
            schema: self.schema,
        }
    }

    /// 定义里引用本库（模式）对象时的前缀名。
    fn qualifier(&self, kind: DbKind) -> &str {
        match kind {
            DbKind::Mysql | DbKind::Oracle | DbKind::Dameng => self.database,
            DbKind::Postgres | DbKind::Mssql => self.schema,
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => "",
        }
    }
}

/// 比较两侧的结构。kinds 是要比较的对象类型；不比较的对象不出现在结果里。
pub fn compare(
    kind: DbKind,
    source: &Side,
    target: &Side,
    opts: &CompareOptions,
    kinds: &[ObjectKind],
) -> Vec<ObjectDiff> {
    let cx = Ctx {
        kind,
        o: opts,
        src: source,
        tgt: target,
        kinds,
    };
    let views = cx.view_orders();
    let mut out = Vec::new();
    // 修改后依赖它的视图要重建的对象（PostgreSQL）：结果下标和目标里的名称。
    let mut roots: Vec<(usize, String)> = Vec::new();
    if kinds.contains(&ObjectKind::Table) {
        cx.tables(&mut out, &mut roots);
    }
    cx.objects(&views, &mut out, &mut roots);
    if kind == DbKind::Postgres {
        cx.rebuild_views(&views, &mut out, &roots, &|_| true);
    }
    out.sort_by_cached_key(|d| (kind_rank(d.kind), cx.key(&d.name), cx.key(&d.table)));
    out
}

/// 按前端选中的对象和表内细项生成部署脚本与提示信息。
pub fn plan(
    kind: DbKind,
    source: &Side,
    target: &Side,
    opts: &CompareOptions,
    kinds: &[ObjectKind],
    selections: &[ObjectSelection],
) -> PlanOut {
    let cx = Ctx {
        kind,
        o: opts,
        src: source,
        tgt: target,
        kinds,
    };
    let views = cx.view_orders();
    let mut out = Vec::new();
    let mut roots: Vec<(usize, String)> = Vec::new();
    let find_table = |name: &str| -> Option<&ObjectSelection> {
        selections
            .iter()
            .find(|s| s.kind == ObjectKind::Table && cx.same_name(&s.name, name))
    };
    let find_obj = |o: &ObjectDef| -> Option<&ObjectSelection> {
        selections.iter().find(|s| {
            s.kind == o.kind
                && cx.same_name(&s.name, &o.name)
                && cx.same_name(&s.table, &o.table)
                && collapse(&s.args) == collapse(&o.args)
        })
    };

    if kinds.contains(&ObjectKind::Table) {
        let src = &source.def.tables;
        let tgt = &target.def.tables;
        let create_order = positions(&table_order(src));
        let drop_order = positions(&table_order(tgt));
        for (i, s) in src.iter().enumerate() {
            let t_opt = tgt.iter().find(|t| cx.same_name(&t.name, &s.name));
            let name = t_opt.map_or(s.name.as_str(), |t| t.name.as_str());
            let Some(sel) = find_table(name).or_else(|| find_table(&s.name)) else {
                continue;
            };
            let pick: Option<HashSet<&str>> = sel
                .items
                .as_ref()
                .map(|v| v.iter().map(String::as_str).collect());
            match t_opt {
                None => out.push(cx.create_table_picked(s, create_order[i], pick.as_ref())),
                Some(t) => {
                    let (d, destructive) =
                        cx.alter_table_picked(s, t, create_order[i], pick.as_ref());
                    if destructive {
                        roots.push((out.len(), t.name.clone()));
                    }
                    out.push(d);
                }
            }
        }
        let ts = cx.tscope();
        for (i, t) in tgt.iter().enumerate() {
            if src.iter().any(|s| cx.same_name(&s.name, &t.name)) || find_table(&t.name).is_none() {
                continue;
            }
            let mut d = ObjectDiff::new(ObjectKind::Table, &t.name, DiffStatus::Drop);
            d.data_loss.push(msg!(
                "sync.loss.dropTable",
                "删除表 {name} 及其全部数据",
                name = &t.name
            ));
            let r = ObjRef {
                kind: ObjectKind::Table,
                name: t.name.clone(),
                table: String::new(),
                args: String::new(),
            };
            d.step(
                DROP_TABLE,
                tgt.len() as u32 - drop_order[i],
                &drop_if_exists(kind, &r, &|n| ts.name(n), false),
            );
            out.push(d);
        }
    }

    cx.objects_filtered(&views, &mut out, &mut roots, &|o| find_obj(o).is_some());
    if kind == DbKind::Postgres {
        cx.rebuild_views(&views, &mut out, &roots, &|v| find_obj(v).is_some());
    }

    let mut steps = Vec::new();
    let mut notes = Vec::new();
    let mut data_loss = Vec::new();
    let mut error = None;
    let mut drops = 0;
    for d in out {
        if d.status == DiffStatus::Drop && !d.steps.is_empty() {
            drops += 1;
        }
        if error.is_none() && d.error.is_some() {
            error = d.error;
        }
        steps.extend(d.steps);
        notes.extend(d.notes);
        data_loss.extend(d.data_loss);
    }
    let losses = data_loss.len();
    let (preview, statements) = preview_steps(&steps);
    let script = script(kind, target.database, target.schema, &steps);
    PlanOut {
        script,
        preview,
        statements,
        notes,
        data_loss,
        error,
        drops,
        losses,
    }
}

/// 把一条语句收成一行。引号里的换行保留；DELIMITER 脚本的换行是语法的一部分，保持原样。
fn one_line(sql: &str) -> String {
    // 单独一行的 / 不能并到前一行。
    if sql.lines().any(|l| l.trim_end() == "/") {
        return sql.to_string();
    }
    if sql.lines().any(|l| {
        l.trim_start()
            .get(..9)
            .is_some_and(|s| s.eq_ignore_ascii_case("DELIMITER"))
    }) {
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

/// 按部署顺序去重后的多行可读预览，并返回去重后的段数。
fn preview_steps(steps: &[Step]) -> (String, usize) {
    let mut steps: Vec<&Step> = steps.iter().collect();
    steps.sort_by_key(|s| (s.phase, s.order));
    let mut seen = HashSet::new();
    let body: Vec<&str> = steps
        .into_iter()
        .filter(|s| seen.insert((s.phase, s.sql.as_str())))
        .map(|s| s.sql.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let n = body.len();
    (body.join("\n\n"), n)
}

/// 把选中的部署语句排好顺序、去掉重复，拼成可以执行的脚本；没有语句时返回空字符串。每条语句占一行。
pub fn script(kind: DbKind, database: &str, schema: &str, steps: &[Step]) -> String {
    let mut steps: Vec<&Step> = steps.iter().collect();
    steps.sort_by_key(|s| (s.phase, s.order));
    let mut seen = HashSet::new();
    let body: Vec<String> = steps
        .into_iter()
        .filter(|s| seen.insert((s.phase, s.sql.as_str())))
        .map(|s| match kind {
            // 每条语句单独一个批次，语句保持原样：方括号里可能有引号，过程的定义要保留换行。
            DbKind::Mssql => finish(&s.sql, kind),
            _ => one_line(&s.sql),
        })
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
            format!(
                "SET search_path TO {}, public;\nSET check_function_bodies = false;\n\n",
                q(schema)
            ),
            "\n".to_string(),
        ),
        DbKind::Oracle => (
            format!("ALTER SESSION SET CURRENT_SCHEMA = {};\n\n", q(database)),
            "\n".to_string(),
        ),
        DbKind::Dameng => (format!("SET SCHEMA {};\n\n", q(database)), "\n".to_string()),
        // 过滤索引和计算列要求这两项都打开。
        DbKind::Mssql => (
            "SET ANSI_NULLS ON;\nSET QUOTED_IDENTIFIER ON;\nGO\n\n".to_string(),
            "\n".to_string(),
        ),
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => (
            "PRAGMA foreign_keys = OFF;\n\n".to_string(),
            "\n\nPRAGMA foreign_keys = ON;\n".to_string(),
        ),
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
        ObjectKind::Package => 8,
        ObjectKind::Type => 9,
        ObjectKind::Synonym => 10,
        ObjectKind::Dictionary => 11,
    }
}

fn is_view(k: ObjectKind) -> bool {
    matches!(k, ObjectKind::View | ObjectKind::MaterializedView)
}

/// 语句末尾补上分号；最后一行有行注释时分号另起一行。
fn terminate(sql: &str) -> String {
    let s = sql.trim();
    // Oracle 的 PL/SQL 用单独一行的 / 结束，由 split::finish 加上。
    if s.ends_with(';') || s.ends_with("\n/") {
        s.to_string()
    } else if s.lines().last().is_some_and(|l| l.contains("--")) {
        format!("{s}\n;")
    } else {
        format!("{s};")
    }
}

fn join_statements(stmts: &[String]) -> String {
    stmts
        .iter()
        .map(|s| terminate(s))
        .collect::<Vec<_>>()
        .join("\n")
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
        if self.o.ignore_case {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    }

    fn same_name(&self, a: &str, b: &str) -> bool {
        if self.o.ignore_case {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    }

    /// 约束的名称相同；SQL Server 两边都由数据库命名时，名称里的随机部分不算差异。
    fn same_constraint(&self, a: &str, b: &str) -> bool {
        self.same_name(a, b)
            || self.kind == DbKind::Mssql
                && design::mssql_generated_name(a)
                && design::mssql_generated_name(b)
    }

    fn compared(&self, k: ObjectKind) -> bool {
        k != ObjectKind::Table && self.kinds.contains(&k)
    }

    fn tscope(&self) -> Scope<'_> {
        self.tgt.scope(self.kind)
    }

    fn display_scope(&self) -> Scope<'static> {
        Scope {
            kind: self.kind,
            database: "",
            schema: "",
        }
    }

    /// 比较用的规范形式：按选项去掉空白和注释差异、统一大小写（字符串字面量不变）。
    fn canonical(&self, text: &str) -> String {
        let (ws, case) = (self.o.ignore_whitespace, self.o.ignore_case);
        let text = text.trim();
        if !ws && !case {
            return text.to_string();
        }
        let piece = |p: &str| {
            if case && !p.starts_with('\'') {
                p.to_lowercase()
            } else {
                p.to_string()
            }
        };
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
        let rest = if ws {
            collapse(&text[lx.i.max(last)..])
        } else {
            text[last..].to_string()
        };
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
                None => out.push(self.create_table_picked(s, create_order[i], None)),
                Some(t) => {
                    let (d, destructive) = self.alter_table_picked(s, t, create_order[i], None);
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
            d.data_loss.push(msg!(
                "sync.loss.dropTable",
                "删除表 {name} 及其全部数据",
                name = &t.name
            ));
            let r = ObjRef {
                kind: ObjectKind::Table,
                name: t.name.clone(),
                table: String::new(),
                args: String::new(),
            };
            d.step(
                DROP_TABLE,
                tgt.len() as u32 - drop_order[i],
                &drop_if_exists(self.kind, &r, &|n| ts.name(n), false),
            );
            out.push(d);
        }
    }

    /// 用于显示的建表语句。PostgreSQL 读到的索引定义带着模式名，生成时换成 scope 里的表名。
    fn table_ddl(&self, t: &TableDef) -> String {
        design::create_table_synced(self.display_scope(), t)
            .map(|s| join_statements(&s))
            .unwrap_or_default()
    }

    /// 按比较选项裁剪新建表的定义。
    fn filtered_create_def(&self, s: &TableDef) -> TableDef {
        let o = self.o;
        let mut def = s.clone();
        if !o.comments {
            def.comment.clear();
            for c in &mut def.columns {
                c.comment.clear();
            }
        }
        if !o.charset {
            def.charset.clear();
            def.collation.clear();
            for c in &mut def.columns {
                c.charset.clear();
                c.collation.clear();
            }
        }
        if !o.auto_increment {
            def.auto_increment = None;
        }
        if !o.table_options {
            def.engine.clear();
            def.options.clear();
            def.row_format.clear();
            def.key_block_size = None;
            def.unlogged = false;
            def.tablespace.clear();
            def.storage.clear();
        }
        if !o.primary_key {
            def.primary_key.clear();
            def.primary_key_name.clear();
        }
        if !o.indexes {
            def.indexes.clear();
        }
        if !o.foreign_keys {
            def.foreign_keys.clear();
        }
        if !o.checks {
            def.checks.clear();
            def.exclusions.clear();
        }
        if !o.partitions {
            def.partition_by.clear();
            if def.partition_of.is_empty() {
                def.inherits.clear();
            }
        }
        def
    }

    fn create_table_picked(
        &self,
        s: &TableDef,
        order: u32,
        pick: Option<&HashSet<&str>>,
    ) -> ObjectDiff {
        let mut d = ObjectDiff::new(ObjectKind::Table, &s.name, DiffStatus::Create);
        d.source_ddl = self.table_ddl(s);
        let base = self.filtered_create_def(s);
        let items = self.collect_create_items(&base);
        let on = |id: &str| pick.is_none_or(|p| p.contains(id));

        let mut def = base.clone();
        def.columns.retain(|c| {
            (self.kind == DbKind::Postgres && c.inherited && base.has_parent())
                || on(&format!("col:+:{}", c.name))
        });
        if def.columns.is_empty() {
            d.items = items;
            return d;
        }
        let col_keys: HashSet<String> = def.columns.iter().map(|c| self.key(&c.name)).collect();
        let has_col = |n: &str| col_keys.contains(&self.key(n));
        let dropped_new: Vec<&str> = base
            .columns
            .iter()
            .filter(|c| !has_col(&c.name))
            .map(|c| c.name.as_str())
            .collect();
        let mentions_missing = |expr: &str| dropped_new.iter().any(|dc| mentions(expr, dc));

        if !def.primary_key.is_empty() && (!on("pk") || !def.primary_key.iter().all(|c| has_col(c)))
        {
            def.primary_key.clear();
            def.primary_key_name.clear();
        }
        def.indexes = base
            .indexes
            .iter()
            .enumerate()
            .filter(|(i, idx)| {
                on(&format!("idx:+:{i}:{}", idx.name))
                    && idx.columns.iter().all(|p| {
                        if p.expr.is_empty() {
                            has_col(&p.column)
                        } else {
                            !mentions_missing(&p.expr)
                        }
                    })
                    && !mentions_missing(&design::index_tail(self.kind, &idx.sql))
            })
            .map(|(_, idx)| idx.clone())
            .collect();
        def.foreign_keys = base
            .foreign_keys
            .iter()
            .enumerate()
            .filter(|(i, fk)| {
                on(&format!("fk:+:{i}:{}", fk.name)) && fk.columns.iter().all(|c| has_col(c))
            })
            .map(|(_, fk)| fk.clone())
            .collect();
        def.checks = base
            .checks
            .iter()
            .enumerate()
            .filter(|(i, ck)| on(&format!("chk:+:{i}:{}", ck.name)) && !mentions_missing(&ck.expr))
            .map(|(_, ck)| ck.clone())
            .collect();
        def.exclusions = base
            .exclusions
            .iter()
            .enumerate()
            .filter(|(i, x)| on(&format!("excl:+:{i}:{}", x.name)) && !mentions_missing(&x.expr))
            .map(|(_, x)| x.clone())
            .collect();
        if !on("opt:comment") {
            def.comment.clear();
        }
        if !on("opt:engine") {
            def.engine.clear();
        }
        if !on("opt:charset") {
            def.charset.clear();
            def.collation.clear();
        }
        if !on("opt:autoIncrement") {
            def.auto_increment = None;
        }
        if !on("opt:rowFormat") {
            def.row_format.clear();
            def.key_block_size = None;
        }
        if !on("opt:options") {
            def.options.clear();
        }
        if !on("opt:unlogged") {
            def.unlogged = false;
        }
        if !on("opt:tablespace") {
            def.tablespace.clear();
        }
        if !on("opt:storage") {
            def.storage.clear();
        }
        if !on("opt:partition") || mentions_missing(&def.partition_by) {
            def.partition_by.clear();
        }
        if !on("opt:inherits") {
            def.inherits.clear();
        }
        if !on("opt:temporary") {
            def.temporary.clear();
        }

        let ts = self.tscope();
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
        d.items = items;
        d
    }

    fn collect_create_items(&self, def: &TableDef) -> Vec<TableItemDiff> {
        let mut items = Vec::new();
        let inline_pk = self.kind == DbKind::Sqlite
            && def.primary_key.len() == 1
            && def
                .columns
                .iter()
                .any(|c| c.name == def.primary_key[0] && c.auto_increment);
        let mut col_ids: Vec<(String, String)> = Vec::new();
        for c in &def.columns {
            if self.kind == DbKind::Postgres && c.inherited && def.has_parent() {
                continue;
            }
            let id = format!("col:+:{}", c.name);
            col_ids.push((c.name.clone(), id.clone()));
            items.push(item_create(
                id,
                TableItemKind::Column,
                c.name.clone(),
                design::column_spec(self.kind, c, inline_pk && c.name == def.primary_key[0]),
                Vec::new(),
            ));
        }
        let col_req = |names: &[String]| -> Vec<String> {
            let mut r = Vec::new();
            for n in names {
                if let Some((_, id)) = col_ids.iter().find(|(cn, _)| self.same_name(cn, n)) {
                    dedup_push(&mut r, id.clone());
                }
            }
            r
        };
        let expr_req = |expr: &str| -> Vec<String> {
            let mut r = Vec::new();
            for (cn, id) in &col_ids {
                if mentions(expr, cn) {
                    dedup_push(&mut r, id.clone());
                }
            }
            r
        };

        if !def.primary_key.is_empty() {
            items.push(item_create(
                "pk".into(),
                TableItemKind::PrimaryKey,
                pk_label(self.kind, def),
                design::pk_spec(self.kind, def),
                col_req(&def.primary_key),
            ));
        }
        for (i, idx) in def.indexes.iter().enumerate() {
            let mut req = Vec::new();
            for p in &idx.columns {
                if p.expr.is_empty() {
                    for id in col_req(std::slice::from_ref(&p.column)) {
                        dedup_push(&mut req, id);
                    }
                } else {
                    for id in expr_req(&p.expr) {
                        dedup_push(&mut req, id);
                    }
                }
            }
            for id in expr_req(&design::index_tail(self.kind, &idx.sql)) {
                dedup_push(&mut req, id);
            }
            items.push(item_create(
                format!("idx:+:{i}:{}", idx.name),
                TableItemKind::Index,
                index_label(idx),
                design::index_spec(self.kind, &def.name, idx),
                req,
            ));
        }
        for (i, fk) in def.foreign_keys.iter().enumerate() {
            items.push(item_create(
                format!("fk:+:{i}:{}", fk.name),
                TableItemKind::ForeignKey,
                fk_label(fk),
                design::fk_spec(self.kind, fk),
                col_req(&fk.columns),
            ));
        }
        for (i, ck) in def.checks.iter().enumerate() {
            items.push(item_create(
                format!("chk:+:{i}:{}", ck.name),
                TableItemKind::Check,
                check_label("CHECK", ck),
                design::check_spec(self.kind, ck),
                expr_req(&ck.expr),
            ));
        }
        for (i, x) in def.exclusions.iter().enumerate() {
            items.push(item_create(
                format!("excl:+:{i}:{}", x.name),
                TableItemKind::Check,
                check_label("EXCLUDE", x),
                design::exclusion_spec(self.kind, x),
                expr_req(&x.expr),
            ));
        }
        if !def.comment.is_empty() {
            items.push(opt_item(
                "opt:comment",
                "COMMENT",
                DiffStatus::Create,
                def.comment.clone(),
                String::new(),
                Vec::new(),
            ));
        }
        if !def.engine.is_empty() {
            items.push(opt_item(
                "opt:engine",
                "ENGINE",
                DiffStatus::Create,
                def.engine.clone(),
                String::new(),
                Vec::new(),
            ));
        }
        let cs = charset_text(&def.charset, &def.collation);
        if !cs.is_empty() {
            items.push(opt_item(
                "opt:charset",
                "CHARSET",
                DiffStatus::Create,
                cs,
                String::new(),
                Vec::new(),
            ));
        }
        if let Some(n) = def.auto_increment {
            items.push(opt_item(
                "opt:autoIncrement",
                "AUTO_INCREMENT",
                DiffStatus::Create,
                n.to_string(),
                String::new(),
                Vec::new(),
            ));
        }
        let rf = row_format_text(&def.row_format, def.key_block_size);
        if !rf.is_empty() {
            items.push(opt_item(
                "opt:rowFormat",
                "ROW_FORMAT",
                DiffStatus::Create,
                rf,
                String::new(),
                Vec::new(),
            ));
        }
        if !def.options.trim().is_empty() {
            items.push(opt_item(
                "opt:options",
                "OPTIONS",
                DiffStatus::Create,
                def.options.trim().to_string(),
                String::new(),
                Vec::new(),
            ));
        }
        if def.unlogged {
            items.push(opt_item(
                "opt:unlogged",
                "UNLOGGED",
                DiffStatus::Create,
                "UNLOGGED".into(),
                String::new(),
                Vec::new(),
            ));
        }
        if !def.tablespace.is_empty() {
            items.push(opt_item(
                "opt:tablespace",
                "TABLESPACE",
                DiffStatus::Create,
                def.tablespace.clone(),
                String::new(),
                Vec::new(),
            ));
        }
        if !def.storage.is_empty() {
            items.push(opt_item(
                "opt:storage",
                "STORAGE",
                DiffStatus::Create,
                def.storage.join(", "),
                String::new(),
                Vec::new(),
            ));
        }
        if def.partition_of.is_empty() && !def.partition_by.trim().is_empty() {
            let mut requires = expr_req(&def.partition_by);
            // 引用分区离不开它的外键。
            if let Some(name) = partition::reference(&def.partition_by) {
                requires.extend(
                    def.foreign_keys
                        .iter()
                        .enumerate()
                        .filter(|(_, fk)| fk.name == name)
                        .map(|(i, fk)| format!("fk:+:{i}:{}", fk.name)),
                );
            }
            items.push(opt_item(
                "opt:partition",
                "PARTITION",
                DiffStatus::Create,
                format!("PARTITION BY {}", def.partition_by.trim()),
                String::new(),
                requires,
            ));
        }
        if !def.temporary.is_empty() {
            items.push(opt_item(
                "opt:temporary",
                "TEMPORARY",
                DiffStatus::Create,
                temporary_text(&def.temporary),
                String::new(),
                Vec::new(),
            ));
        }
        if !def.inherits.is_empty() {
            items.push(opt_item(
                "opt:inherits",
                "INHERITS",
                DiffStatus::Create,
                def.inherits.join(", "),
                String::new(),
                Vec::new(),
            ));
        }
        items
    }

    /// 修改表；第二个值表示是否删除了列或改了列的类型（PostgreSQL 依赖它的视图要重建）。
    fn alter_table_picked(
        &self,
        s: &TableDef,
        t: &TableDef,
        order: u32,
        pick: Option<&HashSet<&str>>,
    ) -> (ObjectDiff, bool) {
        let mut d = ObjectDiff::new(ObjectKind::Table, &s.name, DiffStatus::Same);
        d.source_ddl = self.table_ddl(s);
        d.target_ddl = self.table_ddl(t);
        let ts = self.tscope();
        let (merged, _, full_map) = self.merge(s, t);
        let old = t;
        let full_mapc = |n: &String| full_map.get(n).cloned().unwrap_or_else(|| n.clone());

        let analysis = self.analyze_alter(old, &merged, &full_mapc);
        let on = |id: &str| pick.is_none_or(|p| p.contains(id));

        let (new, notes) = if pick.is_none() {
            let notes = analysis
                .renamed_cols
                .iter()
                .map(|(_, from, to)| {
                    msg!("sync.note.renameColumn", "列 {from} 改名为 {to}", from, to)
                })
                .collect();
            (merged.clone(), notes)
        } else {
            self.build_selective_new(old, &merged, &analysis, &on)
        };
        d.items = analysis.items;
        d.notes = notes;

        let active_map: HashMap<String, String> = new
            .columns
            .iter()
            .filter(|c| !c.orig.is_empty())
            .map(|c| (c.orig.clone(), c.name.clone()))
            .collect();
        let mapc = |n: &String| active_map.get(n).cloned().unwrap_or_else(|| n.clone());

        // MySQL、PostgreSQL 的外键单独删除和添加，排在所有表修改的前后，避免引用顺序的问题。
        let split_fk = self.kind != DbKind::Sqlite;
        let old_fks: Vec<ForeignKeyDef> = old
            .foreign_keys
            .iter()
            .map(|f| ForeignKeyDef {
                columns: f.columns.iter().map(mapc).collect(),
                ..f.clone()
            })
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
            for f in old_fks
                .iter()
                .zip(&old.foreign_keys)
                .filter(|(m, _)| !new.foreign_keys.contains(m))
            {
                d.step(
                    DROP_FK,
                    order,
                    &design::drop_foreign_key(ts, &old.name, f.1),
                );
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
        if d.steps.is_empty() && pick.is_none() {
            d.items.clear();
            return (d, false);
        }
        if !d.steps.is_empty() || !d.items.is_empty() {
            d.status = DiffStatus::Alter;
        }
        if d.steps.is_empty() {
            return (d, false);
        }
        let mut destructive = false;
        for c in &old.columns {
            if self.kind == DbKind::Postgres && c.inherited {
                continue;
            }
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
                    if n.data_type != c.data_type
                        || n.collation != c.collation
                        || n.generated != c.generated
                    {
                        destructive = true;
                    }
                    if n.generated.is_empty() && type_narrows(self.kind, &c.data_type, &n.data_type)
                    {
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

    fn analyze_alter(
        &self,
        old: &TableDef,
        merged: &TableDef,
        full_mapc: &dyn Fn(&String) -> String,
    ) -> AlterAnalysis {
        let pg = self.kind == DbKind::Postgres;
        let inline_old = self.kind == DbKind::Sqlite
            && old.primary_key.len() == 1
            && old
                .columns
                .iter()
                .any(|c| c.name == old.primary_key[0] && c.auto_increment);
        let inline_new = self.kind == DbKind::Sqlite
            && merged.primary_key.len() == 1
            && merged
                .columns
                .iter()
                .any(|c| c.name == merged.primary_key[0] && c.auto_increment);

        // 模拟列的相对顺序，找出位置变动的已有列（PostgreSQL、Oracle、达梦、SQL Server 不能调整列顺序）。
        let mut moved_origs: HashSet<String> = HashSet::new();
        if !pg && !self.kind.plsql() && self.kind != DbKind::Mssql {
            let mut order: Vec<String> = old
                .columns
                .iter()
                .filter(|c| merged.columns.iter().any(|n| n.orig == c.name))
                .map(|c| c.name.clone())
                .collect();
            for (i, c) in merged.columns.iter().enumerate() {
                if c.orig.is_empty() {
                    order.insert(i.min(order.len()), format!("\0{i}"));
                } else if order.get(i) != Some(&c.orig) {
                    moved_origs.insert(c.orig.clone());
                    order.retain(|x| x != &c.orig);
                    order.insert(i.min(order.len()), c.orig.clone());
                }
            }
        }

        let mut items = Vec::new();
        let mut created_cols: Vec<(String, String)> = Vec::new();
        let mut dropped_cols: Vec<(String, String)> = Vec::new();
        let mut renamed_cols: Vec<(String, String, String)> = Vec::new();
        let mut altered_origs: HashSet<String> = HashSet::new();

        for (mi, mc) in merged.columns.iter().enumerate() {
            if mc.orig.is_empty() {
                if pg && mc.inherited && merged.has_parent() {
                    continue;
                }
                let id = format!("col:+:{}", mc.name);
                created_cols.push((mc.name.clone(), id.clone()));
                items.push(item_create(
                    id,
                    TableItemKind::Column,
                    mc.name.clone(),
                    design::column_spec(
                        self.kind,
                        mc,
                        inline_new && mc.name == merged.primary_key[0],
                    ),
                    Vec::new(),
                ));
                continue;
            }
            let Some(oi) = old.columns.iter().position(|o| o.name == mc.orig) else {
                continue;
            };
            let oc = &old.columns[oi];
            let moved = moved_origs.contains(&oc.name);
            let def_changed = if pg && oc.inherited && mc.inherited {
                let adjusted = ColumnDef {
                    data_type: oc.data_type.clone(),
                    collation: oc.collation.clone(),
                    ..mc.clone()
                };
                oc.name != mc.name || design::column_changed(oc, &adjusted)
            } else {
                oc.name != mc.name || design::column_changed(oc, mc)
            };
            if !def_changed && !moved {
                continue;
            }
            let id = format!("col:~:{}", oc.name);
            altered_origs.insert(oc.name.clone());
            let renamed = !self.same_name(&oc.name, &mc.name);
            if renamed {
                renamed_cols.push((id.clone(), oc.name.clone(), mc.name.clone()));
            }
            let loss = if !(pg && oc.inherited && mc.inherited)
                && mc.generated.is_empty()
                && type_narrows(self.kind, &oc.data_type, &mc.data_type)
            {
                Some(msg!(
                    "sync.loss.changeType",
                    "列 {column} 的类型从 {from} 改为 {to}，可能截断或丢失数据",
                    column = &mc.name,
                    from = &oc.data_type,
                    to = &mc.data_type
                ))
            } else {
                None
            };
            let old_prev = oi.checked_sub(1).map(|k| old.columns[k].name.as_str());
            let new_prev = mi.checked_sub(1).map(|k| merged.columns[k].name.as_str());
            let label = if renamed {
                format!("{} → {}", oc.name, mc.name)
            } else {
                mc.name.clone()
            };
            items.push(TableItemDiff {
                id,
                kind: TableItemKind::Column,
                name: label,
                source_name: mc.name.clone(),
                target_name: oc.name.clone(),
                status: DiffStatus::Alter,
                source_def: design::column_spec(
                    self.kind,
                    mc,
                    inline_new && mc.name == merged.primary_key[0],
                ),
                target_def: design::column_spec(
                    self.kind,
                    oc,
                    inline_old && oc.name == old.primary_key[0],
                ),
                changes: column_changes(self.kind, oc, mc, old_prev, new_prev, moved),
                data_loss: loss,
                requires: Vec::new(),
            });
        }
        for oc in &old.columns {
            if pg && oc.inherited {
                continue;
            }
            if merged.columns.iter().any(|n| n.orig == oc.name) {
                continue;
            }
            let id = format!("col:-:{}", oc.name);
            dropped_cols.push((oc.name.clone(), id.clone()));
            items.push(item_drop(
                id,
                TableItemKind::Column,
                oc.name.clone(),
                design::column_spec(self.kind, oc, inline_old && oc.name == old.primary_key[0]),
                Some(msg!(
                    "sync.loss.dropColumn",
                    "删除列 {column}，这一列的数据会丢失",
                    column = &oc.name
                )),
            ));
        }

        let new_col_req = |names: &[String]| -> Vec<String> {
            let mut r = Vec::new();
            for n in names {
                if let Some((_, id)) = created_cols.iter().find(|(cn, _)| self.same_name(cn, n)) {
                    dedup_push(&mut r, id.clone());
                }
            }
            r
        };
        let expr_req = |expr: &str| -> Vec<String> {
            let mut r = Vec::new();
            for (cn, id) in &created_cols {
                if mentions(expr, cn) {
                    dedup_push(&mut r, id.clone());
                }
            }
            for (id, _, to) in &renamed_cols {
                if mentions(expr, to) {
                    dedup_push(&mut r, id.clone());
                }
            }
            r
        };
        let mut drop_col_reqs: HashMap<String, Vec<String>> = HashMap::new();
        let mut add_drop_req = |col_id: &str, dep_id: &str| {
            dedup_push(
                drop_col_reqs.entry(col_id.to_string()).or_default(),
                dep_id.to_string(),
            );
        };

        // 主键
        let old_pk_mapped: Vec<String> = old.primary_key.iter().map(full_mapc).collect();
        let pk_changed = old_pk_mapped != merged.primary_key
            || !design::same_text(&old.primary_key_partition, &merged.primary_key_partition)
            || old.primary_key_cluster != merged.primary_key_cluster
            || (pg && old.primary_key_name != merged.primary_key_name);
        if pk_changed {
            let status = match (old.primary_key.is_empty(), merged.primary_key.is_empty()) {
                (true, false) => DiffStatus::Create,
                (false, true) => DiffStatus::Drop,
                _ => DiffStatus::Alter,
            };
            for (oc_name, oc_id) in &dropped_cols {
                if old.primary_key.iter().any(|p| self.same_name(p, oc_name)) {
                    add_drop_req(oc_id, "pk");
                }
            }
            let s_name = if merged.primary_key.is_empty() {
                String::new()
            } else {
                pk_label(self.kind, merged)
            };
            let t_name = if old.primary_key.is_empty() {
                String::new()
            } else {
                pk_label(self.kind, old)
            };
            items.push(TableItemDiff {
                id: "pk".into(),
                kind: TableItemKind::PrimaryKey,
                name: if !s_name.is_empty() {
                    s_name.clone()
                } else {
                    t_name.clone()
                },
                source_name: s_name,
                target_name: t_name,
                status,
                source_def: design::pk_spec(self.kind, merged),
                target_def: design::pk_spec(self.kind, old),
                changes: if status == DiffStatus::Alter {
                    pk_changes(self.kind, old, merged)
                } else {
                    Vec::new()
                },
                data_loss: None,
                requires: new_col_req(&merged.primary_key),
            });
        }

        // 索引
        let idx_pairs = self.pair_indexes(old, merged, full_mapc);
        for p in &idx_pairs {
            match p {
                ItemPair::Same(..) => {}
                ItemPair::Create { id, ni } => {
                    let si = &merged.indexes[*ni];
                    items.push(item_create(
                        id.clone(),
                        TableItemKind::Index,
                        index_label(si),
                        design::index_spec(self.kind, &merged.name, si),
                        self.index_reqs(si, &new_col_req, &expr_req),
                    ));
                }
                ItemPair::Alter { id, oj, ni } => {
                    let ti = &old.indexes[*oj];
                    let si = &merged.indexes[*ni];
                    for (oc_name, oc_id) in &dropped_cols {
                        if self.index_uses_col(ti, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    let s_def = design::index_spec(self.kind, &merged.name, si);
                    let t_def = design::index_spec(self.kind, &old.name, ti);
                    let s_name = index_label(si);
                    let t_name = index_label(ti);
                    items.push(TableItemDiff {
                        id: id.clone(),
                        kind: TableItemKind::Index,
                        name: s_name.clone(),
                        source_name: s_name,
                        target_name: t_name,
                        status: DiffStatus::Alter,
                        changes: index_changes(self.kind, ti, si, &s_def, &t_def),
                        source_def: s_def,
                        target_def: t_def,
                        data_loss: None,
                        requires: self.index_reqs(si, &new_col_req, &expr_req),
                    });
                }
                ItemPair::Drop { id, oj } => {
                    let ti = &old.indexes[*oj];
                    for (oc_name, oc_id) in &dropped_cols {
                        if self.index_uses_col(ti, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    items.push(item_drop(
                        id.clone(),
                        TableItemKind::Index,
                        index_label(ti),
                        design::index_spec(self.kind, &old.name, ti),
                        None,
                    ));
                }
            }
        }

        // 外键
        let fk_pairs = self.pair_fks(old, merged, full_mapc);
        for p in &fk_pairs {
            match p {
                ItemPair::Same(..) => {}
                ItemPair::Create { id, ni } => {
                    let sf = &merged.foreign_keys[*ni];
                    items.push(item_create(
                        id.clone(),
                        TableItemKind::ForeignKey,
                        fk_label(sf),
                        design::fk_spec(self.kind, sf),
                        new_col_req(&sf.columns),
                    ));
                }
                ItemPair::Alter { id, oj, ni } => {
                    let tf = &old.foreign_keys[*oj];
                    let sf = &merged.foreign_keys[*ni];
                    for (oc_name, oc_id) in &dropped_cols {
                        if tf.columns.iter().any(|c| self.same_name(c, oc_name)) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    let s_name = fk_label(sf);
                    let t_name = fk_label(tf);
                    items.push(TableItemDiff {
                        id: id.clone(),
                        kind: TableItemKind::ForeignKey,
                        name: s_name.clone(),
                        source_name: s_name,
                        target_name: t_name,
                        status: DiffStatus::Alter,
                        source_def: design::fk_spec(self.kind, sf),
                        target_def: design::fk_spec(self.kind, tf),
                        changes: fk_changes(tf, sf),
                        data_loss: None,
                        requires: new_col_req(&sf.columns),
                    });
                }
                ItemPair::Drop { id, oj } => {
                    let tf = &old.foreign_keys[*oj];
                    for (oc_name, oc_id) in &dropped_cols {
                        if tf.columns.iter().any(|c| self.same_name(c, oc_name)) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    items.push(item_drop(
                        id.clone(),
                        TableItemKind::ForeignKey,
                        fk_label(tf),
                        design::fk_spec(self.kind, tf),
                        None,
                    ));
                }
            }
        }

        // 检查约束与排除约束
        let chk_pairs = self.pair_checks("chk", &old.checks, &merged.checks);
        for p in &chk_pairs {
            match p {
                ItemPair::Same(..) => {}
                ItemPair::Create { id, ni } => {
                    let sc = &merged.checks[*ni];
                    items.push(item_create(
                        id.clone(),
                        TableItemKind::Check,
                        check_label("CHECK", sc),
                        design::check_spec(self.kind, sc),
                        expr_req(&sc.expr),
                    ));
                }
                ItemPair::Alter { id, oj, ni } => {
                    let tc = &old.checks[*oj];
                    let sc = &merged.checks[*ni];
                    for (oc_name, oc_id) in &dropped_cols {
                        if mentions(&tc.expr, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    let s_name = check_label("CHECK", sc);
                    let t_name = check_label("CHECK", tc);
                    items.push(TableItemDiff {
                        id: id.clone(),
                        kind: TableItemKind::Check,
                        name: s_name.clone(),
                        source_name: s_name,
                        target_name: t_name,
                        status: DiffStatus::Alter,
                        source_def: design::check_spec(self.kind, sc),
                        target_def: design::check_spec(self.kind, tc),
                        changes: check_changes(tc, sc),
                        data_loss: None,
                        requires: expr_req(&sc.expr),
                    });
                }
                ItemPair::Drop { id, oj } => {
                    let tc = &old.checks[*oj];
                    for (oc_name, oc_id) in &dropped_cols {
                        if mentions(&tc.expr, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    items.push(item_drop(
                        id.clone(),
                        TableItemKind::Check,
                        check_label("CHECK", tc),
                        design::check_spec(self.kind, tc),
                        None,
                    ));
                }
            }
        }

        let excl_pairs = self.pair_checks("excl", &old.exclusions, &merged.exclusions);
        for p in &excl_pairs {
            match p {
                ItemPair::Same(..) => {}
                ItemPair::Create { id, ni } => {
                    let sx = &merged.exclusions[*ni];
                    items.push(item_create(
                        id.clone(),
                        TableItemKind::Check,
                        check_label("EXCLUDE", sx),
                        design::exclusion_spec(self.kind, sx),
                        expr_req(&sx.expr),
                    ));
                }
                ItemPair::Alter { id, oj, ni } => {
                    let tx = &old.exclusions[*oj];
                    let sx = &merged.exclusions[*ni];
                    for (oc_name, oc_id) in &dropped_cols {
                        if mentions(&tx.expr, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    let s_name = check_label("EXCLUDE", sx);
                    let t_name = check_label("EXCLUDE", tx);
                    items.push(TableItemDiff {
                        id: id.clone(),
                        kind: TableItemKind::Check,
                        name: s_name.clone(),
                        source_name: s_name,
                        target_name: t_name,
                        status: DiffStatus::Alter,
                        source_def: design::exclusion_spec(self.kind, sx),
                        target_def: design::exclusion_spec(self.kind, tx),
                        changes: check_changes(tx, sx),
                        data_loss: None,
                        requires: expr_req(&sx.expr),
                    });
                }
                ItemPair::Drop { id, oj } => {
                    let tx = &old.exclusions[*oj];
                    for (oc_name, oc_id) in &dropped_cols {
                        if mentions(&tx.expr, oc_name) {
                            add_drop_req(oc_id, id);
                        }
                    }
                    items.push(item_drop(
                        id.clone(),
                        TableItemKind::Check,
                        check_label("EXCLUDE", tx),
                        design::exclusion_spec(self.kind, tx),
                        None,
                    ));
                }
            }
        }

        // 表属性与选项
        if old.comment != merged.comment {
            items.push(opt_item(
                "opt:comment",
                "COMMENT",
                prop_status(&old.comment, &merged.comment),
                merged.comment.clone(),
                old.comment.clone(),
                Vec::new(),
            ));
        }
        if old.engine != merged.engine && !merged.engine.is_empty() {
            items.push(opt_item(
                "opt:engine",
                "ENGINE",
                DiffStatus::Alter,
                merged.engine.clone(),
                old.engine.clone(),
                Vec::new(),
            ));
        }
        let charset_changed = (old.charset != merged.charset && !merged.charset.is_empty())
            || (old.collation != merged.collation && !merged.collation.is_empty());
        if charset_changed {
            items.push(opt_item(
                "opt:charset",
                "CHARSET",
                DiffStatus::Alter,
                charset_text(&merged.charset, &merged.collation),
                charset_text(&old.charset, &old.collation),
                Vec::new(),
            ));
        }
        if merged.auto_increment.is_some() && merged.auto_increment != old.auto_increment {
            items.push(opt_item(
                "opt:autoIncrement",
                "AUTO_INCREMENT",
                DiffStatus::Alter,
                merged
                    .auto_increment
                    .map_or(String::new(), |n| n.to_string()),
                old.auto_increment.map_or(String::new(), |n| n.to_string()),
                Vec::new(),
            ));
        }
        if !old.row_format.eq_ignore_ascii_case(&merged.row_format)
            || design::positive_key_block(old.key_block_size)
                != design::positive_key_block(merged.key_block_size)
        {
            let s_rf = row_format_text(&merged.row_format, merged.key_block_size);
            let t_rf = row_format_text(&old.row_format, old.key_block_size);
            items.push(opt_item(
                "opt:rowFormat",
                "ROW_FORMAT",
                prop_status(&t_rf, &s_rf),
                s_rf,
                t_rf,
                Vec::new(),
            ));
        }
        if design::sqlite_options(&old.options) != design::sqlite_options(&merged.options) {
            items.push(opt_item(
                "opt:options",
                "OPTIONS",
                prop_status(&old.options, &merged.options),
                merged.options.trim().to_string(),
                old.options.trim().to_string(),
                Vec::new(),
            ));
        }
        if old.unlogged != merged.unlogged {
            items.push(opt_item(
                "opt:unlogged",
                "LOGGED",
                DiffStatus::Alter,
                if merged.unlogged {
                    "UNLOGGED"
                } else {
                    "LOGGED"
                }
                .into(),
                if old.unlogged { "UNLOGGED" } else { "LOGGED" }.into(),
                Vec::new(),
            ));
        }
        if old.tablespace != merged.tablespace {
            items.push(opt_item(
                "opt:tablespace",
                "TABLESPACE",
                DiffStatus::Alter,
                if merged.tablespace.is_empty() {
                    "pg_default".into()
                } else {
                    merged.tablespace.clone()
                },
                if old.tablespace.is_empty() {
                    "pg_default".into()
                } else {
                    old.tablespace.clone()
                },
                Vec::new(),
            ));
        }
        if old.storage != merged.storage {
            let s_st = merged.storage.join(", ");
            let t_st = old.storage.join(", ");
            items.push(opt_item(
                "opt:storage",
                "STORAGE",
                prop_status(&t_st, &s_st),
                s_st,
                t_st,
                Vec::new(),
            ));
        }
        let part_changed = !design::same_text(&old.partition_by, &merged.partition_by)
            || old.partition_of != merged.partition_of
            || (!merged.partition_of.is_empty()
                && !design::same_text(&old.partition_bound, &merged.partition_bound));
        if part_changed {
            for (oc_name, oc_id) in &dropped_cols {
                if mentions(&old.partition_by, oc_name) {
                    add_drop_req(oc_id, "opt:partition");
                }
            }
            let s_p = partition_text(merged);
            let t_p = partition_text(old);
            items.push(opt_item(
                "opt:partition",
                "PARTITION",
                prop_status(&t_p, &s_p),
                s_p,
                t_p,
                expr_req(&merged.partition_by),
            ));
        }
        if old.temporary != merged.temporary {
            let s_t = temporary_text(&merged.temporary);
            let t_t = temporary_text(&old.temporary);
            items.push(opt_item(
                "opt:temporary",
                "TEMPORARY",
                prop_status(&t_t, &s_t),
                s_t,
                t_t,
                Vec::new(),
            ));
        }
        if old.inherits != merged.inherits {
            let s_in = merged.inherits.join(", ");
            let t_in = old.inherits.join(", ");
            items.push(opt_item(
                "opt:inherits",
                "INHERITS",
                prop_status(&t_in, &s_in),
                s_in,
                t_in,
                Vec::new(),
            ));
        }

        for it in &mut items {
            if let Some(reqs) = drop_col_reqs.remove(&it.id) {
                it.requires = reqs;
            }
        }

        AlterAnalysis {
            items,
            moved_origs,
            altered_origs,
            renamed_cols,
            pk_changed,
            idx_pairs,
            fk_pairs,
            chk_pairs,
            excl_pairs,
            part_changed,
        }
    }

    fn build_selective_new(
        &self,
        old: &TableDef,
        merged: &TableDef,
        a: &AlterAnalysis,
        on: &dyn Fn(&str) -> bool,
    ) -> (TableDef, Vec<Msg>) {
        let mut new = merged.clone();

        // 1. 字段：未选中的删除列保留在原相对位置，未选中的修改列还原为旧定义与原位置，选中的新增列和移动列插入目标相对位置。
        let mut cols: Vec<ColumnDef> = Vec::new();
        for oc in &old.columns {
            match merged.columns.iter().find(|n| n.orig == oc.name) {
                None => {
                    let drop_id = format!("col:-:{}", oc.name);
                    if !on(&drop_id) {
                        cols.push(ColumnDef {
                            orig: oc.name.clone(),
                            ..oc.clone()
                        });
                    }
                }
                Some(mc) => {
                    let alt_id = format!("col:~:{}", oc.name);
                    let is_alt = a.altered_origs.contains(&oc.name);
                    if is_alt && !on(&alt_id) {
                        cols.push(ColumnDef {
                            orig: oc.name.clone(),
                            ..oc.clone()
                        });
                    } else if !(is_alt && on(&alt_id) && a.moved_origs.contains(&oc.name)) {
                        cols.push(mc.clone());
                    }
                }
            }
        }
        for (mi, mc) in merged.columns.iter().enumerate() {
            let should_insert = if mc.orig.is_empty() {
                !(self.kind == DbKind::Postgres && mc.inherited && merged.has_parent())
                    && on(&format!("col:+:{}", mc.name))
            } else {
                a.altered_origs.contains(&mc.orig)
                    && a.moved_origs.contains(&mc.orig)
                    && on(&format!("col:~:{}", mc.orig))
            };
            if !should_insert {
                continue;
            }
            let mut insert_at = 0;
            for prev in merged.columns[..mi].iter().rev() {
                let found = if prev.orig.is_empty() {
                    cols.iter()
                        .position(|c| c.orig.is_empty() && self.same_name(&c.name, &prev.name))
                } else {
                    cols.iter().position(|c| c.orig == prev.orig)
                };
                if let Some(pos) = found {
                    insert_at = pos + 1;
                    break;
                }
            }
            cols.insert(insert_at.min(cols.len()), mc.clone());
        }
        new.columns = cols;

        let notes = a
            .renamed_cols
            .iter()
            .filter(|(id, _, _)| on(id))
            .map(|(_, from, to)| msg!("sync.note.renameColumn", "列 {from} 改名为 {to}", from, to))
            .collect();

        // 目标列名 -> 当前列名；源列名 -> 当前列名（列改名未勾选时回到旧名）。
        let mut old_to_cur: HashMap<String, String> = HashMap::new();
        let mut src_to_cur: HashMap<String, String> = HashMap::new();
        for c in &new.columns {
            if !c.orig.is_empty() {
                old_to_cur.insert(c.orig.clone(), c.name.clone());
                if let Some(mc) = merged.columns.iter().find(|m| m.orig == c.orig) {
                    src_to_cur.insert(mc.name.clone(), c.name.clone());
                }
            }
        }
        let resolve_col = |raw: &str, m: &HashMap<String, String>| -> Option<String> {
            let mapped = m.get(raw).map(String::as_str).unwrap_or(raw);
            new.columns
                .iter()
                .find(|c| self.same_name(&c.name, mapped))
                .map(|c| c.name.clone())
        };
        let missing_cols: Vec<String> = old
            .columns
            .iter()
            .filter(|oc| !new.columns.iter().any(|nc| nc.orig == oc.name))
            .map(|oc| oc.name.clone())
            .chain(
                merged
                    .columns
                    .iter()
                    .filter(|mc| {
                        mc.orig.is_empty()
                            && !new
                                .columns
                                .iter()
                                .any(|nc| self.same_name(&nc.name, &mc.name))
                    })
                    .map(|mc| mc.name.clone()),
            )
            .collect();
        let expr_ok = |expr: &str| !missing_cols.iter().any(|mc| mentions(expr, mc));

        // 2. 主键
        let apply_pk = a.pk_changed && on("pk");
        if apply_pk {
            let mapped: Option<Vec<String>> = merged
                .primary_key
                .iter()
                .map(|c| resolve_col(c, &src_to_cur))
                .collect();
            if let Some(pk) = mapped {
                new.primary_key = pk;
                new.primary_key_name = merged.primary_key_name.clone();
                new.primary_key_partition = merged.primary_key_partition.clone();
                new.primary_key_cluster = merged.primary_key_cluster;
            } else {
                new.primary_key.clear();
                new.primary_key_name.clear();
            }
        } else {
            let mapped: Option<Vec<String>> = old
                .primary_key
                .iter()
                .map(|c| resolve_col(c, &old_to_cur))
                .collect();
            if let Some(pk) = mapped {
                new.primary_key = pk;
                new.primary_key_name = old.primary_key_name.clone();
                new.primary_key_partition = old.primary_key_partition.clone();
                new.primary_key_cluster = old.primary_key_cluster;
            } else {
                new.primary_key.clear();
                new.primary_key_name.clear();
            }
        }

        // 3. 索引
        let adapt_index = |idx: &IndexDef,
                           m: &HashMap<String, String>,
                           unrenamed_src: bool|
         -> Option<IndexDef> {
            let mut out = idx.clone();
            let mut col_renamed_back = false;
            for p in &mut out.columns {
                if p.expr.is_empty() {
                    let resolved = resolve_col(&p.column, m)?;
                    if unrenamed_src && resolved != p.column {
                        col_renamed_back = true;
                    }
                    p.column = resolved;
                } else if !expr_ok(&p.expr) {
                    return None;
                }
            }
            if !expr_ok(&design::index_tail(self.kind, &out.sql)) {
                return None;
            }
            if col_renamed_back
                && design::index_tail(self.kind, &out.sql).is_empty()
                && !design::index_only(&out.sql)
            {
                out.sql.clear();
            }
            Some(out)
        };
        let mut indexes = Vec::new();
        for p in &a.idx_pairs {
            let picked = match p {
                ItemPair::Same(oj) => adapt_index(&old.indexes[*oj], &old_to_cur, false),
                ItemPair::Create { id, ni } => {
                    if on(id) {
                        adapt_index(&merged.indexes[*ni], &src_to_cur, true)
                    } else {
                        None
                    }
                }
                ItemPair::Alter { id, oj, ni } => {
                    if on(id) {
                        adapt_index(&merged.indexes[*ni], &src_to_cur, true)
                    } else {
                        adapt_index(&old.indexes[*oj], &old_to_cur, false)
                    }
                }
                ItemPair::Drop { id, oj } => {
                    if !on(id) {
                        adapt_index(&old.indexes[*oj], &old_to_cur, false)
                    } else {
                        None
                    }
                }
            };
            if let Some(x) = picked {
                indexes.push(x);
            }
        }
        new.indexes = indexes;

        // 4. 外键
        let adapt_fk = |fk: &ForeignKeyDef, m: &HashMap<String, String>| -> Option<ForeignKeyDef> {
            let cols: Option<Vec<String>> = fk.columns.iter().map(|c| resolve_col(c, m)).collect();
            Some(ForeignKeyDef {
                columns: cols?,
                ..fk.clone()
            })
        };
        let mut fks = Vec::new();
        for p in &a.fk_pairs {
            let picked = match p {
                ItemPair::Same(oj) => adapt_fk(&old.foreign_keys[*oj], &old_to_cur),
                ItemPair::Create { id, ni } => {
                    if on(id) {
                        adapt_fk(&merged.foreign_keys[*ni], &src_to_cur)
                    } else {
                        None
                    }
                }
                ItemPair::Alter { id, oj, ni } => {
                    if on(id) {
                        adapt_fk(&merged.foreign_keys[*ni], &src_to_cur)
                    } else {
                        adapt_fk(&old.foreign_keys[*oj], &old_to_cur)
                    }
                }
                ItemPair::Drop { id, oj } => {
                    if !on(id) {
                        adapt_fk(&old.foreign_keys[*oj], &old_to_cur)
                    } else {
                        None
                    }
                }
            };
            if let Some(x) = picked {
                fks.push(x);
            }
        }
        new.foreign_keys = fks;

        // 5. 检查约束与排除约束
        let pick_checks =
            |pairs: &[ItemPair], old_l: &[CheckDef], new_l: &[CheckDef]| -> Vec<CheckDef> {
                let mut out = Vec::new();
                for p in pairs {
                    let picked = match p {
                        ItemPair::Same(oj) => Some(&old_l[*oj]),
                        ItemPair::Create { id, ni } => on(id).then(|| &new_l[*ni]),
                        ItemPair::Alter { id, oj, ni } => {
                            Some(if on(id) { &new_l[*ni] } else { &old_l[*oj] })
                        }
                        ItemPair::Drop { id, oj } => (!on(id)).then(|| &old_l[*oj]),
                    };
                    if let Some(ck) = picked.filter(|ck| expr_ok(&ck.expr)) {
                        out.push(ck.clone());
                    }
                }
                out
            };
        new.checks = pick_checks(&a.chk_pairs, &old.checks, &merged.checks);
        new.exclusions = pick_checks(&a.excl_pairs, &old.exclusions, &merged.exclusions);

        // 6. 表属性与选项
        if !on("opt:comment") {
            new.comment = old.comment.clone();
        }
        if !on("opt:engine") {
            new.engine = old.engine.clone();
        }
        if !on("opt:charset") {
            new.charset = old.charset.clone();
            new.collation = old.collation.clone();
        }
        if !on("opt:autoIncrement") {
            new.auto_increment = old.auto_increment;
        }
        if !on("opt:rowFormat") {
            new.row_format = old.row_format.clone();
            new.key_block_size = old.key_block_size;
        }
        if !on("opt:options") {
            new.options = old.options.clone();
        }
        if !on("opt:unlogged") {
            new.unlogged = old.unlogged;
        }
        if !on("opt:tablespace") {
            new.tablespace = old.tablespace.clone();
        }
        if !on("opt:storage") {
            new.storage = old.storage.clone();
        }
        if a.part_changed && (!on("opt:partition") || !expr_ok(&new.partition_by)) {
            if expr_ok(&old.partition_by) {
                new.partition_by = old.partition_by.clone();
            } else {
                new.partition_by.clear();
            }
            new.partition_of = old.partition_of.clone();
            new.partition_bound = old.partition_bound.clone();
        }
        if !on("opt:inherits") {
            new.inherits = old.inherits.clone();
        }
        if !on("opt:temporary") {
            new.temporary = old.temporary.clone();
        }

        (new, notes)
    }

    fn index_reqs(
        &self,
        idx: &IndexDef,
        new_col_req: &dyn Fn(&[String]) -> Vec<String>,
        expr_req: &dyn Fn(&str) -> Vec<String>,
    ) -> Vec<String> {
        let mut r = Vec::new();
        for p in &idx.columns {
            if p.expr.is_empty() {
                for id in new_col_req(std::slice::from_ref(&p.column)) {
                    dedup_push(&mut r, id);
                }
            } else {
                for id in expr_req(&p.expr) {
                    dedup_push(&mut r, id);
                }
            }
        }
        for id in expr_req(&design::index_tail(self.kind, &idx.sql)) {
            dedup_push(&mut r, id);
        }
        r
    }

    fn index_uses_col(&self, idx: &IndexDef, col: &str) -> bool {
        idx.columns.iter().any(|p| {
            if p.expr.is_empty() {
                self.same_name(&p.column, col)
            } else {
                mentions(&p.expr, col)
            }
        }) || mentions(&design::index_tail(self.kind, &idx.sql), col)
    }

    fn pair_indexes(
        &self,
        old: &TableDef,
        merged: &TableDef,
        full_mapc: &dyn Fn(&String) -> String,
    ) -> Vec<ItemPair> {
        let mut old_used = vec![false; old.indexes.len()];
        let mut new_used = vec![false; merged.indexes.len()];
        let mut out = Vec::new();
        for (ni, si) in merged.indexes.iter().enumerate() {
            if let Some(oj) = (0..old.indexes.len()).find(|&oj| {
                !old_used[oj]
                    && self.same_name(&old.indexes[oj].name, &si.name)
                    && self.same_index(si, &old.indexes[oj], full_mapc)
            }) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Same(oj));
            }
        }
        for (ni, si) in merged.indexes.iter().enumerate() {
            if new_used[ni] || si.name.is_empty() {
                continue;
            }
            if let Some(oj) = (0..old.indexes.len()).find(|&oj| {
                !old_used[oj]
                    && !old.indexes[oj].name.is_empty()
                    && self.same_name(&old.indexes[oj].name, &si.name)
            }) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Alter {
                    id: format!("idx:~:{oj}:{}", old.indexes[oj].name),
                    oj,
                    ni,
                });
            }
        }
        for (oj, ti) in old.indexes.iter().enumerate() {
            if !old_used[oj] {
                out.push(ItemPair::Drop {
                    id: format!("idx:-:{oj}:{}", ti.name),
                    oj,
                });
            }
        }
        for (ni, si) in merged.indexes.iter().enumerate() {
            if !new_used[ni] {
                out.push(ItemPair::Create {
                    id: format!("idx:+:{ni}:{}", si.name),
                    ni,
                });
            }
        }
        out
    }

    fn pair_fks(
        &self,
        old: &TableDef,
        merged: &TableDef,
        full_mapc: &dyn Fn(&String) -> String,
    ) -> Vec<ItemPair> {
        let mut old_used = vec![false; old.foreign_keys.len()];
        let mut new_used = vec![false; merged.foreign_keys.len()];
        let mut out = Vec::new();
        for (ni, sf) in merged.foreign_keys.iter().enumerate() {
            if let Some(oj) = (0..old.foreign_keys.len()).find(|&oj| {
                let tf = &old.foreign_keys[oj];
                !old_used[oj]
                    && ForeignKeyDef {
                        columns: tf.columns.iter().map(full_mapc).collect(),
                        ..tf.clone()
                    } == *sf
            }) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Same(oj));
            }
        }
        for (ni, sf) in merged.foreign_keys.iter().enumerate() {
            if new_used[ni] || sf.name.is_empty() {
                continue;
            }
            if let Some(oj) = (0..old.foreign_keys.len()).find(|&oj| {
                !old_used[oj]
                    && !old.foreign_keys[oj].name.is_empty()
                    && self.same_name(&old.foreign_keys[oj].name, &sf.name)
            }) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Alter {
                    id: format!("fk:~:{oj}:{}", old.foreign_keys[oj].name),
                    oj,
                    ni,
                });
            }
        }
        for (oj, tf) in old.foreign_keys.iter().enumerate() {
            if !old_used[oj] {
                out.push(ItemPair::Drop {
                    id: format!("fk:-:{oj}:{}", tf.name),
                    oj,
                });
            }
        }
        for (ni, sf) in merged.foreign_keys.iter().enumerate() {
            if !new_used[ni] {
                out.push(ItemPair::Create {
                    id: format!("fk:+:{ni}:{}", sf.name),
                    ni,
                });
            }
        }
        out
    }

    fn pair_checks(&self, prefix: &str, old_l: &[CheckDef], new_l: &[CheckDef]) -> Vec<ItemPair> {
        let mut old_used = vec![false; old_l.len()];
        let mut new_used = vec![false; new_l.len()];
        let mut out = Vec::new();
        for (ni, sc) in new_l.iter().enumerate() {
            if let Some(oj) = (0..old_l.len()).find(|&oj| !old_used[oj] && old_l[oj] == *sc) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Same(oj));
            }
        }
        for (ni, sc) in new_l.iter().enumerate() {
            if new_used[ni] || sc.name.is_empty() {
                continue;
            }
            if let Some(oj) = (0..old_l.len()).find(|&oj| {
                !old_used[oj]
                    && !old_l[oj].name.is_empty()
                    && self.same_name(&old_l[oj].name, &sc.name)
            }) {
                old_used[oj] = true;
                new_used[ni] = true;
                out.push(ItemPair::Alter {
                    id: format!("{prefix}:~:{oj}:{}", old_l[oj].name),
                    oj,
                    ni,
                });
            }
        }
        for (oj, tc) in old_l.iter().enumerate() {
            if !old_used[oj] {
                out.push(ItemPair::Drop {
                    id: format!("{prefix}:-:{oj}:{}", tc.name),
                    oj,
                });
            }
        }
        for (ni, sc) in new_l.iter().enumerate() {
            if !new_used[ni] {
                out.push(ItemPair::Create {
                    id: format!("{prefix}:+:{ni}:{}", sc.name),
                    ni,
                });
            }
        }
        out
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
            let j = t
                .columns
                .iter()
                .position(|tc| self.same_name(&tc.name, &c.name));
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
                if !o.comments {
                    c.comment.clear();
                }
                if !o.charset {
                    c.charset.clear();
                    c.collation.clear();
                }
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
            // SQL Server 建好的标识列不能改起始值和增量，两边都是标识列时保留目标的，不算差异。
            if self.kind == DbKind::Mssql && c.auto_increment && tc.auto_increment {
                c.identity = tc.identity.clone();
            }
        }
        let fix_col = |n: &str| -> String {
            new.columns
                .iter()
                .find(|c| self.same_name(&c.name, n))
                .map_or_else(|| n.to_string(), |c| c.name.clone())
        };
        let mapc = |n: &String| map.get(n).cloned().unwrap_or_else(|| fix_col(n));
        let has_new_col = |n: &str| new.columns.iter().any(|c| self.same_name(&c.name, n));
        let dropped_cols: Vec<&str> = t
            .columns
            .iter()
            .filter(|tc| !new.columns.iter().any(|nc| nc.orig == tc.name))
            .map(|tc| tc.name.as_str())
            .collect();
        let mentions_dropped = |expr: &str| dropped_cols.iter().any(|dc| mentions(expr, dc));
        let same_cols = |a: &[String], b: &[String]| {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.same_name(x, &mapc(y)))
        };

        if !o.primary_key {
            let pk: Vec<String> = t.primary_key.iter().map(mapc).collect();
            if pk.iter().all(|c| has_new_col(c)) {
                new.primary_key = pk;
                new.primary_key_name = t.primary_key_name.clone();
            } else {
                new.primary_key.clear();
                new.primary_key_name.clear();
            }
        } else if same_cols(&s.primary_key, &t.primary_key) {
            new.primary_key = t.primary_key.iter().map(mapc).collect();
            new.primary_key_name = t.primary_key_name.clone();
        } else {
            new.primary_key = s.primary_key.iter().map(|c| fix_col(c)).collect();
        }
        if !o.primary_key {
            new.primary_key_cluster = t.primary_key_cluster;
        }
        if !o.primary_key || !o.partitions {
            new.primary_key_partition = t.primary_key_partition.clone();
        }

        if !o.indexes {
            new.indexes = t
                .indexes
                .iter()
                .filter_map(|ti| {
                    let mut x = ti.clone();
                    for p in &mut x.columns {
                        if p.expr.is_empty() {
                            p.column = mapc(&p.column);
                            if !has_new_col(&p.column) {
                                return None;
                            }
                        } else if mentions_dropped(&p.expr) {
                            return None;
                        }
                    }
                    if mentions_dropped(&design::index_tail(self.kind, &x.sql)) {
                        return None;
                    }
                    Some(x)
                })
                .collect();
        } else {
            new.indexes = s
                .indexes
                .iter()
                .map(|si| {
                    t.indexes
                        .iter()
                        .find(|ti| {
                            self.same_constraint(&ti.name, &si.name)
                                && self.same_index(si, ti, &mapc)
                        })
                        .map_or_else(
                            || {
                                let mut x = si.clone();
                                for p in x.columns.iter_mut().filter(|p| p.expr.is_empty()) {
                                    p.column = fix_col(&p.column);
                                }
                                x
                            },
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
        }

        let rule = |r: &str| {
            if r.is_empty() {
                "NO ACTION".to_string()
            } else {
                r.to_ascii_uppercase()
            }
        };
        if !o.foreign_keys {
            new.foreign_keys = t
                .foreign_keys
                .iter()
                .filter_map(|tf| {
                    let cols: Vec<String> = tf.columns.iter().map(mapc).collect();
                    cols.iter().all(|c| has_new_col(c)).then(|| ForeignKeyDef {
                        columns: cols,
                        ..tf.clone()
                    })
                })
                .collect();
        } else {
            new.foreign_keys = s
                .foreign_keys
                .iter()
                .map(|sf| {
                    t.foreign_keys
                        .iter()
                        .find(|tf| {
                            self.same_constraint(&tf.name, &sf.name)
                                && same_cols(&sf.columns, &tf.columns)
                                && self.same_name(&sf.ref_schema, &tf.ref_schema)
                                && self.same_name(&sf.ref_table, &tf.ref_table)
                                && sf.ref_columns.len() == tf.ref_columns.len()
                                && sf
                                    .ref_columns
                                    .iter()
                                    .zip(&tf.ref_columns)
                                    .all(|(a, b)| self.same_name(a, b))
                                && rule(&sf.on_update) == rule(&tf.on_update)
                                && rule(&sf.on_delete) == rule(&tf.on_delete)
                        })
                        .map_or_else(
                            || ForeignKeyDef {
                                columns: sf.columns.iter().map(|c| fix_col(c)).collect(),
                                ..sf.clone()
                            },
                            |tf| ForeignKeyDef {
                                columns: tf.columns.iter().map(mapc).collect(),
                                ..tf.clone()
                            },
                        )
                })
                .collect();
        }

        if !o.checks {
            new.checks = t
                .checks
                .iter()
                .filter(|tc| !mentions_dropped(&tc.expr))
                .cloned()
                .collect();
            new.exclusions = t
                .exclusions
                .iter()
                .filter(|tx| !mentions_dropped(&tx.expr))
                .cloned()
                .collect();
        } else {
            new.checks = s
                .checks
                .iter()
                .map(|sc| {
                    t.checks
                        .iter()
                        .find(|tc| {
                            self.same_constraint(&tc.name, &sc.name)
                                && self.eq_expr(&sc.expr, &tc.expr)
                        })
                        .unwrap_or(sc)
                        .clone()
                })
                .collect();
            new.exclusions = s
                .exclusions
                .iter()
                .map(|sx| {
                    t.exclusions
                        .iter()
                        .find(|tx| {
                            self.same_name(&tx.name, &sx.name) && self.eq_expr(&sx.expr, &tx.expr)
                        })
                        .unwrap_or(sx)
                        .clone()
                })
                .collect();
        }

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
        if !o.table_options
            || design::positive_key_block(new.key_block_size)
                == design::positive_key_block(t.key_block_size)
        {
            new.key_block_size = design::positive_key_block(t.key_block_size);
        } else {
            new.key_block_size = design::positive_key_block(new.key_block_size);
        }
        if !o.table_options {
            new.unlogged = t.unlogged;
            new.tablespace = t.tablespace.clone();
            new.storage = t.storage.clone();
        }
        if !o.partitions {
            if !mentions_dropped(&t.partition_by) {
                new.partition_by = t.partition_by.clone();
            } else {
                new.partition_by.clear();
            }
            new.partition_of = t.partition_of.clone();
            new.partition_bound = t.partition_bound.clone();
            new.inherits = t.inherits.clone();
        } else {
            if collapse(&new.partition_by) == collapse(&t.partition_by) {
                new.partition_by = t.partition_by.clone();
            }
            if collapse(&new.partition_bound) == collapse(&t.partition_bound) {
                new.partition_bound = t.partition_bound.clone();
            }
            if self.same_name(&new.partition_of, &t.partition_of) {
                new.partition_of = t.partition_of.clone();
            }
            if new.inherits.len() == t.inherits.len()
                && new
                    .inherits
                    .iter()
                    .zip(&t.inherits)
                    .all(|(a, b)| self.same_name(a, b))
            {
                new.inherits = t.inherits.clone();
            }
        }
        (new, notes, map)
    }

    fn same_index(&self, si: &IndexDef, ti: &IndexDef, mapc: &dyn Fn(&String) -> String) -> bool {
        si.unique == ti.unique
            && si.kind.eq_ignore_ascii_case(&ti.kind)
            && si.method.eq_ignore_ascii_case(&ti.method)
            && si.columns.len() == ti.columns.len()
            && si.columns.iter().zip(&ti.columns).all(|(a, b)| {
                self.same_name(&a.column, &mapc(&b.column))
                    && self.eq_expr(&a.expr, &b.expr)
                    && a.length == b.length
                    && a.desc == b.desc
            })
            && self.canonical(&design::index_tail(self.kind, &si.sql))
                == self.canonical(&design::index_tail(self.kind, &ti.sql))
            && design::index_only(&si.sql) == design::index_only(&ti.sql)
            && self.same_name(&si.attach_to, &ti.attach_to)
            && (!self.o.partitions || design::same_text(&si.partition, &ti.partition))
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
                p.mode == q.mode
                    && self.eq_expr(&p.def, &q.def)
                    && self.eq_expr(&p.default, &q.default)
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
        a.kind == b.kind
            && self.same_name(&a.name, &b.name)
            && self.same_name(&a.table, &b.table)
            && collapse(&a.args) == collapse(&b.args)
    }

    fn target_views(&self) -> Vec<&ObjectDef> {
        self.tgt
            .def
            .objects
            .iter()
            .filter(|o| is_view(o.kind))
            .collect()
    }

    fn source_views(&self) -> Vec<&ObjectDef> {
        self.src
            .def
            .objects
            .iter()
            .filter(|o| is_view(o.kind) && self.compared(o.kind))
            .collect()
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
            sort_views(list.iter().map(|o| (o.obj_ref(), o.ddl.clone())).collect())
                .into_iter()
                .map(|(r, _)| self.key(&r.name))
                .collect()
        };
        let create = rank(&all)
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i as u32))
            .collect();
        let dropped = rank(&tviews);
        let n = dropped.len() as u32;
        let drop = dropped
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, n - i as u32))
            .collect();
        ViewOrders { create, drop }
    }

    /// 显示用的定义：去掉本库（模式）的前缀和 MySQL 的 DEFINER。
    fn display(&self, o: &ObjectDef, side: &Side) -> String {
        let s = requalify(self.kind, &o.ddl, side.qualifier(self.kind), "");
        let s = if self.kind == DbKind::Mysql {
            strip_definer(&s)
        } else {
            s
        };
        s.trim().to_string()
    }

    fn normalized(&self, o: &ObjectDef, side: &Side) -> String {
        let s = self.display(o, side);
        let s = if self.kind == DbKind::Postgres && !self.o.comments {
            without_comment_on(self.kind, &s).0
        } else {
            s
        };
        // 执行时加上的分号会成为定义的一部分，不算差异。
        if self.kind == DbKind::Mssql {
            return self.canonical(s.trim_end().trim_end_matches(';').trim_end());
        }
        self.canonical(&s)
    }

    /// 在目标中创建源对象的语句。
    fn create_sql(&self, s: &ObjectDef) -> String {
        let sql = requalify(
            self.kind,
            &s.ddl,
            self.src.qualifier(self.kind),
            self.tgt.qualifier(self.kind),
        );
        match self.kind {
            DbKind::Mysql => terminate(&strip_definer(&sql)),
            DbKind::Oracle | DbKind::Dameng => finish(&sql, self.kind),
            _ => terminate(&sql),
        }
    }

    fn drop_sql(&self, t: &ObjectDef) -> String {
        let ts = self.tscope();
        let sql = drop_if_exists(self.kind, &t.obj_ref(), &|n| ts.name(n), false);
        if self.kind == DbKind::Oracle {
            finish(&sql, self.kind)
        } else {
            sql
        }
    }

    fn drop_phase(&self, k: ObjectKind) -> u8 {
        match k {
            ObjectKind::Trigger if self.kind == DbKind::Sqlite => LATE_DROP_TRIGGER,
            ObjectKind::Trigger => DROP_TRIGGER,
            ObjectKind::View | ObjectKind::MaterializedView => DROP_VIEW,
            ObjectKind::Sequence => DROP_SEQUENCE,
            ObjectKind::Table => DROP_TABLE,
            ObjectKind::Type => DROP_TYPE,
            ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Event
            | ObjectKind::Package
            | ObjectKind::Synonym
            | ObjectKind::Dictionary => DROP_ROUTINE,
        }
    }

    fn create_phase(k: ObjectKind) -> u8 {
        match k {
            ObjectKind::Trigger | ObjectKind::Event => TRIGGER,
            ObjectKind::View | ObjectKind::MaterializedView => VIEW,
            ObjectKind::Sequence => SEQUENCE,
            ObjectKind::Table => TABLE,
            ObjectKind::Type => TYPE,
            ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Package
            | ObjectKind::Synonym
            | ObjectKind::Dictionary => ROUTINE,
        }
    }

    /// Oracle、达梦可以直接替换的对象：保留授权，用到它的表和其他对象也不会挡住修改。
    fn replace_unit(&self, s: &ObjectDef, t: &ObjectDef, create: &str) -> Option<Vec<String>> {
        // SQL Server 用 ALTER 修改，保留权限。
        if self.kind == DbKind::Mssql {
            let name = self.tscope().name(&t.name);
            return tsql_objects::alter_module(&t.ddl, create, &name).map(|s| vec![s]);
        }
        if !self.kind.plsql()
            || !matches!(
                s.kind,
                ObjectKind::Function
                    | ObjectKind::Procedure
                    | ObjectKind::Package
                    | ObjectKind::Type
                    | ObjectKind::Trigger
                    | ObjectKind::Synonym
            )
            || !create.trim_start().starts_with("CREATE OR REPLACE")
        {
            return None;
        }
        // 源里没有包体或类型体时，目标里的不会随包头一起去掉。
        let has_body = |ddl: &str| {
            split(ddl, self.kind)
                .iter()
                .any(|st| plsql::parse_unit(st.text(ddl)).is_some_and(|u| u.body))
        };
        let mut out = Vec::new();
        if has_body(&t.ddl) && !has_body(&s.ddl) {
            let what = if s.kind == ObjectKind::Type {
                "TYPE"
            } else {
                "PACKAGE"
            };
            out.push(format!("DROP {what} BODY {}", self.tscope().name(&t.name)));
        }
        out.push(create.to_string());
        Some(out)
    }

    fn objects(
        &self,
        views: &ViewOrders,
        out: &mut Vec<ObjectDiff>,
        roots: &mut Vec<(usize, String)>,
    ) {
        self.objects_filtered(views, out, roots, &|_| true);
    }

    fn objects_filtered(
        &self,
        views: &ViewOrders,
        out: &mut Vec<ObjectDiff>,
        roots: &mut Vec<(usize, String)>,
        keep: &dyn Fn(&ObjectDef) -> bool,
    ) {
        let src: Vec<&ObjectDef> = self
            .src
            .def
            .objects
            .iter()
            .filter(|o| self.compared(o.kind))
            .collect();
        let tgt: Vec<&ObjectDef> = self
            .tgt
            .def
            .objects
            .iter()
            .filter(|o| self.compared(o.kind))
            .collect();
        // 自定义类型之间也有引用，被引用的先创建、后删除。
        let type_order = |list: &[&ObjectDef]| -> HashMap<String, u32> {
            let types = list
                .iter()
                .filter(|o| o.kind == ObjectKind::Type)
                .map(|o| (o.obj_ref(), o.ddl.clone()))
                .collect();
            sort_views(types)
                .iter()
                .zip(0..)
                .map(|((o, _), i)| (self.key(&o.name), i))
                .collect()
        };
        let (stypes, ttypes) = (type_order(&src), type_order(&tgt));
        let create_order = |o: &ObjectDef| {
            let map = match o.kind {
                k if is_view(k) => &views.create,
                ObjectKind::Type => &stypes,
                _ => return 0,
            };
            map.get(&self.key(&o.name)).copied().unwrap_or(0)
        };
        let drop_order = |o: &ObjectDef| match o.kind {
            k if is_view(k) => views.drop.get(&self.key(&o.name)).copied().unwrap_or(0),
            ObjectKind::Type => ttypes
                .get(&self.key(&o.name))
                .map_or(0, |i| ttypes.len() as u32 - i),
            _ => 0,
        };
        for s in &src {
            let Some(t) = tgt.iter().find(|t| self.same_obj(s, t)) else {
                if !keep(s) {
                    continue;
                }
                let mut d = ObjectDiff::of(s, DiffStatus::Create);
                d.source_ddl = self.display(s, self.src);
                d.step(
                    Self::create_phase(s.kind),
                    create_order(s),
                    &self.create_sql(s),
                );
                out.push(d);
                continue;
            };
            if !keep(s) && !keep(t) {
                continue;
            }
            let mut d = ObjectDiff::of(s, DiffStatus::Same);
            d.source_ddl = self.display(s, self.src);
            d.target_ddl = self.display(t, self.tgt);
            let models = model::parse(self.kind, s.kind, &d.source_ddl).zip(model::parse(
                self.kind,
                t.kind,
                &d.target_ddl,
            ));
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
            if let Some(stmts) = self.replace_unit(s, t, &create) {
                for sql in stmts {
                    d.step(Self::create_phase(s.kind), create_order(s), &sql);
                }
                out.push(d);
                continue;
            }
            let pg = self.kind == DbKind::Postgres;
            // 序列按模型只改变了的选项，保留当前值。
            let seq_alter = models.as_ref().and_then(|(a, b)| {
                let (sa, sb) = (a.sequence.as_ref()?, b.sequence.as_ref()?);
                let name = self.tscope().name(&t.name);
                let mut stmts = Vec::new();
                let mut clauses = sa.alter_clauses(sb);
                if self.kind == DbKind::Mssql {
                    // 类型不能修改，要重建。
                    if sa.data_type != sb.data_type {
                        return None;
                    }
                    if sa.cache.is_none() && sb.cache.is_some() {
                        clauses.push("CACHE".into());
                    }
                    for c in clauses.iter_mut().filter(|c| *c == "CACHE 0") {
                        *c = "NO CACHE".into();
                    }
                }
                if !clauses.is_empty() {
                    stmts.push(format!("ALTER SEQUENCE {name} {}", clauses.join(" ")));
                }
                if pg && self.o.comments && a.comment != b.comment {
                    let value = if a.comment.is_empty() {
                        "NULL".to_string()
                    } else {
                        format!("'{}'", a.comment.replace('\'', "''"))
                    };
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
                    if self.o.comments
                        && !without_comment_on(self.kind, &s.ddl).1
                        && without_comment_on(self.kind, &t.ddl).1
                    {
                        let what = if s.kind == ObjectKind::Procedure {
                            "PROCEDURE"
                        } else {
                            "FUNCTION"
                        };
                        d.step(
                            ROUTINE,
                            0,
                            &format!(
                                "COMMENT ON {what} {}({}) IS NULL",
                                self.tscope().name(&t.name),
                                t.args
                            ),
                        );
                    }
                }
                ObjectKind::Sequence if pg && create.starts_with("CREATE SEQUENCE ") => {
                    d.step(
                        SEQUENCE,
                        0,
                        &create.replacen("CREATE SEQUENCE ", "ALTER SEQUENCE ", 1),
                    );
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
            if src.iter().any(|s| self.same_obj(s, t)) || !keep(t) {
                continue;
            }
            let mut d = ObjectDiff::of(t, DiffStatus::Drop);
            d.target_ddl = self.display(t, self.tgt);
            d.step(self.drop_phase(t.kind), drop_order(t), &self.drop_sql(t));
            out.push(d);
        }
    }

    /// PostgreSQL 删除列、改列类型或重建视图时，依赖它的视图会阻止修改：先删除这些视图，修改后再按定义重建。
    fn rebuild_views(
        &self,
        views: &ViewOrders,
        out: &mut [ObjectDiff],
        roots: &[(usize, String)],
        use_source: &dyn Fn(&ObjectDef) -> bool,
    ) {
        let tviews = self.target_views();
        let sviews = self.source_views();
        for (di, root) in roots {
            let mut found: Vec<usize> = Vec::new();
            let mut frontier = vec![root.clone()];
            while let Some(name) = frontier.pop() {
                for (vi, v) in tviews.iter().enumerate() {
                    if found.contains(&vi)
                        || self.same_name(&v.name, root)
                        || self.same_name(&v.name, &name)
                    {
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
                let create = match sviews.iter().find(|s| use_source(v) && self.same_obj(s, v)) {
                    Some(s) => self.create_sql(s),
                    None => terminate(&v.ddl),
                };
                d.step(
                    DROP_VIEW,
                    views.drop.get(&k).copied().unwrap_or(0),
                    &self.drop_sql(v),
                );
                d.step(VIEW, views.create.get(&k).copied().unwrap_or(0), &create);
                d.notes.push(msg!(
                    "sync.note.rebuildView",
                    "重建依赖它的视图 {name}",
                    name = &v.name
                ));
            }
        }
    }
}

enum ItemPair {
    Same(usize),
    Create { id: String, ni: usize },
    Alter { id: String, oj: usize, ni: usize },
    Drop { id: String, oj: usize },
}

struct AlterAnalysis {
    items: Vec<TableItemDiff>,
    moved_origs: HashSet<String>,
    altered_origs: HashSet<String>,
    renamed_cols: Vec<(String, String, String)>,
    pk_changed: bool,
    idx_pairs: Vec<ItemPair>,
    fk_pairs: Vec<ItemPair>,
    chk_pairs: Vec<ItemPair>,
    excl_pairs: Vec<ItemPair>,
    part_changed: bool,
}

fn dedup_push(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn item_create(
    id: String,
    kind: TableItemKind,
    name: String,
    source_def: String,
    requires: Vec<String>,
) -> TableItemDiff {
    TableItemDiff {
        id,
        kind,
        source_name: name.clone(),
        target_name: String::new(),
        name,
        status: DiffStatus::Create,
        source_def,
        target_def: String::new(),
        changes: Vec::new(),
        data_loss: None,
        requires,
    }
}

fn item_drop(
    id: String,
    kind: TableItemKind,
    name: String,
    target_def: String,
    data_loss: Option<Msg>,
) -> TableItemDiff {
    TableItemDiff {
        id,
        kind,
        source_name: String::new(),
        target_name: name.clone(),
        name,
        status: DiffStatus::Drop,
        source_def: String::new(),
        target_def,
        changes: Vec::new(),
        data_loss,
        requires: Vec::new(),
    }
}

fn opt_item(
    id: &str,
    name: &str,
    status: DiffStatus,
    source_def: String,
    target_def: String,
    requires: Vec<String>,
) -> TableItemDiff {
    let changes = if status == DiffStatus::Alter {
        vec![chg("value", &source_def, &target_def)]
    } else {
        Vec::new()
    };
    TableItemDiff {
        id: id.into(),
        kind: TableItemKind::Option,
        source_name: if status == DiffStatus::Drop {
            String::new()
        } else {
            name.into()
        },
        target_name: if status == DiffStatus::Create {
            String::new()
        } else {
            name.into()
        },
        name: name.into(),
        status,
        source_def,
        target_def,
        changes,
        data_loss: None,
        requires,
    }
}

fn chg(field: &str, source: &str, target: &str) -> ItemChange {
    ItemChange {
        field: field.into(),
        source: source.into(),
        target: target.into(),
    }
}

fn auto_inc_text(kind: DbKind, c: &ColumnDef) -> String {
    if !c.auto_increment {
        return String::new();
    }
    match kind {
        DbKind::Postgres | DbKind::Oracle => format!("IDENTITY ({})", design::identity(c)),
        DbKind::Dameng => design::dm_identity(c),
        DbKind::Mssql if c.identity.is_empty() => "IDENTITY (1, 1)".into(),
        DbKind::Mssql => format!("IDENTITY ({})", c.identity),
        DbKind::Sqlite => "AUTOINCREMENT".into(),
        _ => "AUTO_INCREMENT".into(),
    }
}

fn gen_text(c: &ColumnDef) -> String {
    if c.generated.trim().is_empty() {
        String::new()
    } else {
        format!(
            "({}) {}",
            c.generated.trim(),
            if c.stored { "STORED" } else { "VIRTUAL" }
        )
    }
}

fn pos_text(prev: Option<&str>) -> String {
    match prev {
        Some(p) => format!("AFTER {p}"),
        None => "FIRST".into(),
    }
}

fn column_changes(
    kind: DbKind,
    oc: &ColumnDef,
    mc: &ColumnDef,
    old_prev: Option<&str>,
    new_prev: Option<&str>,
    moved: bool,
) -> Vec<ItemChange> {
    let pg_inh = kind == DbKind::Postgres && oc.inherited && mc.inherited;
    let mut out = Vec::new();
    if mc.name != oc.name {
        out.push(chg("name", &mc.name, &oc.name));
    }
    if !pg_inh && !design::same_text(&mc.data_type, &oc.data_type) {
        out.push(chg("type", mc.data_type.trim(), oc.data_type.trim()));
    }
    if mc.not_null != oc.not_null {
        out.push(chg(
            "nullable",
            if mc.not_null { "NOT NULL" } else { "NULL" },
            if oc.not_null { "NOT NULL" } else { "NULL" },
        ));
    }
    if mc.auto_increment != oc.auto_increment
        || (mc.auto_increment
            && matches!(kind, DbKind::Postgres | DbKind::Oracle)
            && mc.always != oc.always)
        || (mc.auto_increment && !design::same_text(&mc.identity, &oc.identity))
    {
        out.push(chg(
            "autoIncrement",
            &auto_inc_text(kind, mc),
            &auto_inc_text(kind, oc),
        ));
    }
    if !design::same_text(&mc.default, &oc.default) {
        out.push(chg("default", mc.default.trim(), oc.default.trim()));
    }
    if !design::same_text(&mc.generated, &oc.generated)
        || (!mc.generated.trim().is_empty() && mc.stored != oc.stored)
    {
        out.push(chg("generated", &gen_text(mc), &gen_text(oc)));
    }
    if !design::same_text(&mc.on_update, &oc.on_update) {
        out.push(chg("onUpdate", mc.on_update.trim(), oc.on_update.trim()));
    }
    if !design::same_text(&mc.charset, &oc.charset) {
        out.push(chg("charset", &mc.charset, &oc.charset));
    }
    if !pg_inh && !design::same_text(&mc.collation, &oc.collation) {
        out.push(chg("collation", &mc.collation, &oc.collation));
    }
    if mc.comment != oc.comment {
        out.push(chg("comment", &mc.comment, &oc.comment));
    }
    if moved && kind != DbKind::Postgres && old_prev != new_prev {
        out.push(chg("position", &pos_text(new_prev), &pos_text(old_prev)));
    }
    out
}

fn pk_changes(kind: DbKind, old: &TableDef, merged: &TableDef) -> Vec<ItemChange> {
    let mut out = Vec::new();
    if (matches!(kind, DbKind::Postgres | DbKind::Mssql) || kind.plsql())
        && !merged.primary_key_name.is_empty()
        && !old.primary_key_name.is_empty()
        && merged.primary_key_name != old.primary_key_name
    {
        out.push(chg("name", &merged.primary_key_name, &old.primary_key_name));
    }
    if merged.primary_key != old.primary_key {
        out.push(chg(
            "columns",
            &merged.primary_key.join(", "),
            &old.primary_key.join(", "),
        ));
    }
    if merged.primary_key_cluster != old.primary_key_cluster {
        let text = |t: &TableDef| if t.primary_key_cluster { "CLUSTER" } else { "" };
        out.push(chg("unique", text(merged), text(old)));
    }
    if !design::same_text(&merged.primary_key_partition, &old.primary_key_partition) {
        out.push(chg(
            "partition",
            &merged.primary_key_partition,
            &old.primary_key_partition,
        ));
    }
    out
}

fn fmt_idx_parts(parts: &[IndexPart]) -> String {
    parts
        .iter()
        .map(|p| {
            let mut s = if !p.expr.is_empty() {
                format!("({})", p.expr)
            } else {
                p.column.clone()
            };
            if let Some(len) = p.length {
                s.push_str(&format!("({len})"));
            }
            if p.desc {
                s.push_str(" DESC");
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn idx_kind_text(ix: &IndexDef) -> String {
    if !ix.kind.is_empty() {
        ix.kind.to_ascii_uppercase()
    } else if ix.unique {
        "UNIQUE".into()
    } else {
        "INDEX".into()
    }
}

fn index_changes(
    kind: DbKind,
    ti: &IndexDef,
    si: &IndexDef,
    s_def: &str,
    t_def: &str,
) -> Vec<ItemChange> {
    let mut out = Vec::new();
    if !si.name.is_empty() && !ti.name.is_empty() && si.name != ti.name {
        out.push(chg("name", &si.name, &ti.name));
    }
    let sk = idx_kind_text(si);
    let tk = idx_kind_text(ti);
    if sk != tk {
        out.push(chg("unique", &sk, &tk));
    }
    let sc = fmt_idx_parts(&si.columns);
    let tc = fmt_idx_parts(&ti.columns);
    if sc != tc {
        out.push(chg("columns", &sc, &tc));
    }
    if !design::same_text(&si.method, &ti.method) {
        out.push(chg("method", &si.method, &ti.method));
    }
    let st = design::index_tail(kind, &si.sql);
    let tt = design::index_tail(kind, &ti.sql);
    if !design::same_text(&st, &tt) {
        out.push(chg("expr", &st, &tt));
    }
    if !design::same_text(&si.partition, &ti.partition) {
        out.push(chg("partition", &si.partition, &ti.partition));
    }
    if out.is_empty() && s_def != t_def {
        out.push(chg("expr", s_def, t_def));
    }
    out
}

fn fk_ref_text(fk: &ForeignKeyDef) -> String {
    let tbl = if fk.ref_schema.is_empty() {
        fk.ref_table.clone()
    } else {
        format!("{}.{}", fk.ref_schema, fk.ref_table)
    };
    format!("{tbl} ({})", fk.ref_columns.join(", "))
}

fn fk_rule_text(rule: &str) -> String {
    let r = rule.trim().to_ascii_uppercase();
    if r.is_empty() { "NO ACTION".into() } else { r }
}

fn fk_changes(tf: &ForeignKeyDef, sf: &ForeignKeyDef) -> Vec<ItemChange> {
    let mut out = Vec::new();
    if !sf.name.is_empty() && !tf.name.is_empty() && sf.name != tf.name {
        out.push(chg("name", &sf.name, &tf.name));
    }
    if sf.columns != tf.columns {
        out.push(chg(
            "columns",
            &sf.columns.join(", "),
            &tf.columns.join(", "),
        ));
    }
    let sr = fk_ref_text(sf);
    let tr = fk_ref_text(tf);
    if sr != tr {
        out.push(chg("ref", &sr, &tr));
    }
    let sd = fk_rule_text(&sf.on_delete);
    let td = fk_rule_text(&tf.on_delete);
    if sd != td {
        out.push(chg("onDelete", &sd, &td));
    }
    let su = fk_rule_text(&sf.on_update);
    let tu = fk_rule_text(&tf.on_update);
    if su != tu {
        out.push(chg("onUpdateRule", &su, &tu));
    }
    out
}

fn check_changes(tc: &CheckDef, sc: &CheckDef) -> Vec<ItemChange> {
    let mut out = Vec::new();
    if !sc.name.is_empty() && !tc.name.is_empty() && sc.name != tc.name {
        out.push(chg("name", &sc.name, &tc.name));
    }
    if sc.expr.trim() != tc.expr.trim() {
        out.push(chg("expr", sc.expr.trim(), tc.expr.trim()));
    }
    out
}

fn prop_status(old_v: &str, new_v: &str) -> DiffStatus {
    match (old_v.trim().is_empty(), new_v.trim().is_empty()) {
        (true, false) => DiffStatus::Create,
        (false, true) => DiffStatus::Drop,
        _ => DiffStatus::Alter,
    }
}

fn pk_label(kind: DbKind, t: &TableDef) -> String {
    if kind != DbKind::Mysql && !t.primary_key_name.trim().is_empty() {
        t.primary_key_name.clone()
    } else {
        "PRIMARY KEY".into()
    }
}

fn index_label(idx: &IndexDef) -> String {
    if !idx.name.trim().is_empty() {
        return idx.name.clone();
    }
    let cols: Vec<&str> = idx
        .columns
        .iter()
        .map(|p| {
            if p.expr.is_empty() {
                p.column.as_str()
            } else {
                p.expr.as_str()
            }
        })
        .collect();
    format!("UNIQUE ({})", cols.join(", "))
}

fn fk_label(fk: &ForeignKeyDef) -> String {
    if !fk.name.trim().is_empty() {
        fk.name.clone()
    } else {
        format!("({}) → {}", fk.columns.join(", "), fk.ref_table)
    }
}

fn check_label(prefix: &str, ck: &CheckDef) -> String {
    if !ck.name.trim().is_empty() {
        ck.name.clone()
    } else {
        format!("{prefix} ({})", ck.expr.trim())
    }
}

fn charset_text(charset: &str, collation: &str) -> String {
    match (!charset.is_empty(), !collation.is_empty()) {
        (true, true) => format!("{charset} / {collation}"),
        (true, false) => charset.to_string(),
        (false, true) => collation.to_string(),
        (false, false) => String::new(),
    }
}

fn row_format_text(row_format: &str, key_block_size: Option<u32>) -> String {
    let mut parts = Vec::new();
    if !row_format.is_empty() {
        parts.push(format!("ROW_FORMAT={row_format}"));
    }
    if let Some(n) = design::positive_key_block(key_block_size) {
        parts.push(format!("KEY_BLOCK_SIZE={n}"));
    }
    parts.join(" ")
}

fn temporary_text(on_commit: &str) -> String {
    if on_commit.is_empty() {
        String::new()
    } else {
        format!("GLOBAL TEMPORARY ON COMMIT {on_commit}")
    }
}

fn partition_text(t: &TableDef) -> String {
    if !t.partition_of.is_empty() {
        let bound = if t.partition_bound.trim().is_empty() {
            "DEFAULT"
        } else {
            t.partition_bound.trim()
        };
        format!("PARTITION OF {} {bound}", t.partition_of)
    } else if !t.partition_by.trim().is_empty() {
        format!("PARTITION BY {}", collapse(&t.partition_by))
    } else {
        String::new()
    }
}

/// 把定义里 from 库（模式）的前缀换成 to；to 为空时去掉前缀。
/// 识别带引号的写法，PostgreSQL 还识别不带引号的小写名称，SQL Server 识别不带引号的名称，不区分大小写。
pub fn requalify(kind: DbKind, text: &str, from: &str, to: &str) -> String {
    if from.is_empty() || from == to {
        return text.to_string();
    }
    let quoted = format!("{}.", kind.quote_ident(from));
    let simple = from
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && from
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$');
    let mssql = kind == DbKind::Mssql;
    let word = from.chars().all(|c| c.is_alphanumeric() || c == '_');
    let plain = (kind == DbKind::Postgres && simple || mssql && word).then(|| format!("{from}."));
    let repl = if to.is_empty() {
        String::new()
    } else {
        format!("{}.", kind.quote_ident(to))
    };
    let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '"' | '`' | '.');
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if !text[..i].chars().next_back().is_some_and(ident) {
            let hit = [Some(quoted.as_str()), plain.as_deref()]
                .into_iter()
                .flatten()
                .find(|p| {
                    if mssql {
                        rest.get(..p.len())
                            .is_some_and(|h| h.eq_ignore_ascii_case(p))
                    } else {
                        rest.starts_with(p)
                    }
                });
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
        .all(|w| {
            matches!(
                w,
                "" | "OR" | "REPLACE" | "ALGORITHM" | "UNDEFINED" | "MERGE" | "TEMPTABLE"
            )
        });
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
            let c = t
                .trim_start()
                .get(..10)
                .is_some_and(|h| h.eq_ignore_ascii_case("COMMENT ON"));
            had |= c;
            !c
        })
        .collect();
    (kept.join("\n"), had)
}

/// 列类型从 from 改成 to 时是否可能截断或丢失数据。判断不了时按会丢失处理。
pub fn type_narrows(kind: DbKind, from: &str, to: &str) -> bool {
    let (a, b) = (
        collapse(from).to_ascii_lowercase(),
        collapse(to).to_ascii_lowercase(),
    );
    if a == b {
        return false;
    }
    if kind == DbKind::Sqlite {
        let (x, y) = (affinity(&a), affinity(&b));
        return x != y
            && !matches!(
                (x, y),
                (Affinity::Integer, Affinity::Real | Affinity::Numeric)
                    | (_, Affinity::Text | Affinity::Blob)
            );
    }
    if a.contains("unsigned") != b.contains("unsigned") {
        return true;
    }
    let (ba, pa) = split_type(&a);
    let (bb, pb) = split_type(&b);
    // 长度从字符改成字节，中文等多字节的文本可能放不下。
    let chars = |p: &[String]| p.first().is_some_and(|x| x.ends_with(" char"));
    if kind.plsql() && chars(&pa) && !chars(&pb) && num(&pb, 0).is_some() {
        return num(&pb, 0) < num(&pa, 0).map(|n| n * 4);
    }
    // 改成按代码页存放的类型，其他语言的字符会变成问号。
    if kind == DbKind::Mssql
        && matches!(ba.as_str(), "nchar" | "nvarchar" | "ntext")
        && matches!(bb.as_str(), "char" | "varchar" | "text")
    {
        return true;
    }
    if let (Some(x), Some(y)) = (int_digits(&ba), int_digits(&bb)) {
        return y < x;
    }
    if let Some(x) = int_digits(&ba) {
        if is_decimal(&bb) {
            let p = num(&pb, 0).unwrap_or(if kind == DbKind::Mysql { 10 } else { u64::MAX });
            return p.saturating_sub(num(&pb, 1).unwrap_or(0)) < x;
        }
        if let Some(y) = float_rank(kind, &bb) {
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
    if let (Some(x), Some(y)) = (float_rank(kind, &ba), float_rank(kind, &bb)) {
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
        let nums = |p: &[String]| {
            p.iter()
                .map(|x| x.parse::<u64>().ok())
                .collect::<Option<Vec<_>>>()
        };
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
            let params = t[l + 1..r]
                .split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            (format!("{} {}", &t[..l], &t[r + 1..]), params)
        }
        _ => (t.to_string(), Vec::new()),
    };
    let base = base
        .split_whitespace()
        .filter(|w| !matches!(*w, "unsigned" | "zerofill"))
        .collect::<Vec<_>>()
        .join(" ");
    (base, params)
}

fn num(p: &[String], i: usize) -> Option<u64> {
    // Oracle 的长度可以带单位：`20 char`。
    p.get(i)
        .and_then(|x| x.split_whitespace().next()?.parse().ok())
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
    matches!(base, "decimal" | "numeric" | "dec" | "fixed" | "number")
}

fn float_rank(kind: DbKind, base: &str) -> Option<u8> {
    match base {
        "real" | "float4" | "binary_float" => Some(0),
        "float" if !matches!(kind, DbKind::Dameng | DbKind::Mssql) => Some(0),
        "float" => Some(1),
        "double" | "double precision" | "float8" | "binary_double" => Some(1),
        _ => None,
    }
}

/// 文本和二进制类型能存的最大长度。
fn text_cap(kind: DbKind, base: &str, p: &[String]) -> Option<u64> {
    let n = num(p, 0);
    Some(match base {
        "char" | "character" | "nchar" | "binary" | "bpchar" => n.unwrap_or(1),
        "varchar" | "character varying" | "nvarchar" | "varbinary" | "varchar2" | "nvarchar2"
        | "raw" => n.unwrap_or(u64::MAX),
        "tinytext" | "tinyblob" => 255,
        "text" | "blob" if kind == DbKind::Mysql => 65_535,
        "mediumtext" | "mediumblob" => 16_777_215,
        "ntext" | "image" if kind == DbKind::Mssql => u64::MAX,
        "text" | "blob" | "bytea" | "longtext" | "longblob" | "clob" | "nclob" => u64::MAX,
        "longvarchar" | "longvarbinary" | "image" | "long" if kind == DbKind::Dameng => u64::MAX,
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
        let flat = one_line(
            "ALTER TABLE `db`.`t`\n  ADD COLUMN `a` int,\n  ADD COLUMN `b` int COMMENT 'a\nb';",
        );
        assert_eq!(
            flat,
            "ALTER TABLE `db`.`t` ADD COLUMN `a` int, ADD COLUMN `b` int COMMENT 'a\nb';"
        );
        assert!(
            one_line("DELIMITER $$\nCREATE PROCEDURE `p`()\nBEGIN SELECT 1; END$$\nDELIMITER ;")
                .contains('\n')
        );
        assert_eq!(
            one_line("SELECT 1 -- keep\nFROM t"),
            "SELECT 1 -- keep\nFROM t"
        );
    }

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            orig: name.into(),
            ..Default::default()
        }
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
            columns: cols
                .iter()
                .map(|c| IndexPart {
                    column: c.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn obj(kind: ObjectKind, name: &str, ddl: &str) -> ObjectDef {
        ObjectDef {
            kind,
            name: name.into(),
            table: String::new(),
            args: String::new(),
            ddl: ddl.into(),
        }
    }

    fn all_kinds() -> Vec<ObjectKind> {
        use ObjectKind::*;
        vec![
            Table,
            View,
            MaterializedView,
            Function,
            Procedure,
            Trigger,
            Event,
            Sequence,
        ]
    }

    fn run(kind: DbKind, src: &SchemaDef, tgt: &SchemaDef, o: &CompareOptions) -> Vec<ObjectDiff> {
        let (sdb, tdb) = match kind {
            DbKind::Mysql => ("shop", "shop2"),
            _ => ("main", "main"),
        };
        let (ss, ts) = if kind == DbKind::Postgres {
            ("public", "tgt")
        } else {
            ("", "")
        };
        let source = Side {
            def: src,
            database: sdb,
            schema: ss,
        };
        let target = Side {
            def: tgt,
            database: tdb,
            schema: ts,
        };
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
        let def = SchemaDef {
            tables: vec![t],
            objects: vec![obj(
                ObjectKind::View,
                "v",
                "CREATE VIEW `shop`.`v` AS select 1",
            )],
        };
        let mut tgt = def.clone();
        tgt.objects[0].ddl = "CREATE  VIEW `shop2`.`v`\nAS select 1".into();
        let d = run(DbKind::Mysql, &def, &tgt, &CompareOptions::default());
        assert!(d.iter().all(|x| x.status == DiffStatus::Same), "{d:#?}");
        assert!(script(DbKind::Mysql, "shop2", "", &all_steps(&d)).is_empty());
    }

    #[test]
    fn mysql_row_format_case_and_zero_block_are_same() {
        let mut src = table("t", &[("id", "int")]);
        src.row_format = "DYNAMIC".into();
        let mut tgt = src.clone();
        tgt.row_format = "Dynamic".into();
        tgt.key_block_size = Some(0);
        let src_def = SchemaDef {
            tables: vec![src],
            objects: Vec::new(),
        };
        let tgt_def = SchemaDef {
            tables: vec![tgt],
            objects: Vec::new(),
        };
        let d = run(
            DbKind::Mysql,
            &src_def,
            &tgt_def,
            &CompareOptions::default(),
        );
        assert_eq!(find(&d, "t").status, DiffStatus::Same, "{d:#?}");
        assert!(script(DbKind::Mysql, "shop2", "", &all_steps(&d)).is_empty());

        let mut compact = table("t", &[("id", "int")]);
        compact.row_format = "COMPACT".into();
        let d = run(
            DbKind::Mysql,
            &src_def,
            &SchemaDef {
                tables: vec![compact],
                objects: Vec::new(),
            },
            &CompareOptions::default(),
        );
        let t = find(&d, "t");
        assert_eq!(t.status, DiffStatus::Alter);
        assert!(t.items.iter().any(|i| i.id == "opt:rowFormat"
            && i.source_def == "ROW_FORMAT=DYNAMIC"
            && i.target_def == "ROW_FORMAT=COMPACT"));
        let sql = script(DbKind::Mysql, "shop2", "", &all_steps(&d));
        assert!(sql.contains("ROW_FORMAT=DYNAMIC"), "{sql}");
        assert!(!sql.contains("KEY_BLOCK_SIZE"), "{sql}");
    }

    #[test]
    fn mysql_alter_with_foreign_keys_and_ordering() {
        let mut orders = table(
            "orders",
            &[
                ("id", "int"),
                ("customer_id", "int"),
                ("note", "varchar(50)"),
            ],
        );
        orders.foreign_keys.push(ForeignKeyDef {
            name: "fk_customer".into(),
            columns: vec!["customer_id".into()],
            ref_table: "customer".into(),
            ref_columns: vec!["id".into()],
            ..Default::default()
        });
        let customer = table("customer", &[("id", "int")]);
        let src = SchemaDef {
            tables: vec![orders.clone(), customer],
            objects: Vec::new(),
        };
        let mut old = orders.clone();
        old.foreign_keys.clear();
        old.columns[2].data_type = "varchar(100)".into();
        old.columns.push(col("legacy", "int"));
        old.comment = "旧".into();
        let tgt = SchemaDef {
            tables: vec![old, table("gone", &[("id", "int")])],
            objects: Vec::new(),
        };

        let d = run(DbKind::Mysql, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "customer").status, DiffStatus::Create);
        assert_eq!(find(&d, "gone").status, DiffStatus::Drop);
        let orders = find(&d, "orders");
        assert_eq!(orders.status, DiffStatus::Alter);
        assert_eq!(orders.data_loss.len(), 2, "{:?}", orders.data_loss);
        let sql = script(DbKind::Mysql, "shop2", "", &all_steps(&d));
        let pos = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s} not in {sql}"));
        assert!(sql.starts_with("USE `shop2`;\nSET FOREIGN_KEY_CHECKS = 0;"));
        assert!(
            pos("DROP TABLE IF EXISTS `shop2`.`gone`;") < pos("CREATE TABLE `shop2`.`customer`")
        );
        assert!(pos("CREATE TABLE `shop2`.`customer`") < pos("ADD CONSTRAINT `fk_customer`"));
        assert!(pos("DROP COLUMN `legacy`") < pos("ADD CONSTRAINT `fk_customer`"));
        assert!(sql.contains("COMMENT=''"));

        // 不比较注释时不改注释。
        let o = CompareOptions {
            comments: false,
            ..Default::default()
        };
        let d = run(DbKind::Mysql, &src, &tgt, &o);
        assert!(!script(DbKind::Mysql, "shop2", "", &all_steps(&d)).contains("COMMENT="));
    }

    #[test]
    fn rename_detection_and_case() {
        let src = SchemaDef {
            tables: vec![table("t", &[("id", "int"), ("title", "text")])],
            objects: Vec::new(),
        };
        let tgt = SchemaDef {
            tables: vec![table("T", &[("ID", "INT"), ("name", "text")])],
            objects: Vec::new(),
        };
        let o = CompareOptions {
            ignore_case: true,
            ..Default::default()
        };
        let d = run(DbKind::Postgres, &src, &tgt, &o);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].notes.len(), 1);
        assert!(d[0].data_loss.is_empty());
        assert_eq!(
            d[0].steps
                .iter()
                .map(|s| s.sql.as_str())
                .collect::<Vec<_>>(),
            ["ALTER TABLE \"tgt\".\"T\" RENAME COLUMN \"name\" TO \"title\";"]
        );
    }

    #[test]
    fn sqlite_rebuild_keeps_triggers() {
        let mut s = table("t", &[("id", "integer"), ("a", "text")]);
        s.checks.push(CheckDef {
            name: "ck".into(),
            expr: "a <> ''".into(),
        });
        let trg = ObjectDef {
            table: "t".into(),
            ..obj(
                ObjectKind::Trigger,
                "trg",
                "CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END",
            )
        };
        let src = SchemaDef {
            tables: vec![s],
            objects: vec![trg.clone()],
        };
        let tgt = SchemaDef {
            tables: vec![table("t", &[("id", "integer"), ("a", "text")])],
            objects: vec![trg],
        };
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
                obj(
                    ObjectKind::View,
                    "v1",
                    "CREATE OR REPLACE VIEW public.v1 AS\n SELECT t.id FROM t;",
                ),
                obj(
                    ObjectKind::View,
                    "v2",
                    "CREATE OR REPLACE VIEW public.v2 AS\n SELECT v1.id FROM v1;",
                ),
            ],
        };
        let tgt = SchemaDef {
            tables: vec![table("t", &[("id", "integer"), ("extra", "text")])],
            objects: vec![
                obj(
                    ObjectKind::View,
                    "v1",
                    "CREATE OR REPLACE VIEW tgt.v1 AS\n SELECT t.id FROM t;",
                ),
                obj(
                    ObjectKind::View,
                    "v2",
                    "CREATE OR REPLACE VIEW tgt.v2 AS\n SELECT v1.id FROM v1;",
                ),
            ],
        };
        let d = run(DbKind::Postgres, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "v1").status, DiffStatus::Same);
        let t = find(&d, "t");
        assert_eq!(t.notes.len(), 2);
        let sql = script(DbKind::Postgres, "", "tgt", &t.steps);
        let pos = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s} not in {sql}"));
        assert!(sql.starts_with("SET search_path TO \"tgt\", public;"));
        assert!(
            pos("DROP VIEW IF EXISTS \"tgt\".\"v2\"") < pos("DROP VIEW IF EXISTS \"tgt\".\"v1\"")
        );
        assert!(pos("DROP VIEW IF EXISTS \"tgt\".\"v1\"") < pos("DROP COLUMN \"extra\""));
        assert!(pos("DROP COLUMN \"extra\"") < pos("CREATE OR REPLACE VIEW \"tgt\".v1"));
        assert!(
            pos("CREATE OR REPLACE VIEW \"tgt\".v1") < pos("CREATE OR REPLACE VIEW \"tgt\".v2")
        );
    }

    #[test]
    fn objects_alter_create_drop() {
        let src = SchemaDef {
            tables: Vec::new(),
            objects: vec![
                obj(
                    ObjectKind::Procedure,
                    "p",
                    "DELIMITER $$\nCREATE DEFINER=`root`@`%` PROCEDURE `p`()\nBEGIN SELECT 2; END$$\nDELIMITER ;",
                ),
                obj(
                    ObjectKind::Function,
                    "f",
                    "DELIMITER $$\nCREATE DEFINER=`a`@`localhost` FUNCTION `f`() RETURNS int\nRETURN 1$$\nDELIMITER ;",
                ),
            ],
        };
        let tgt = SchemaDef {
            tables: Vec::new(),
            objects: vec![
                obj(
                    ObjectKind::Procedure,
                    "p",
                    "DELIMITER $$\nCREATE DEFINER=`root`@`%` PROCEDURE `p`()\nBEGIN SELECT 1; END$$\nDELIMITER ;",
                ),
                obj(
                    ObjectKind::Function,
                    "f",
                    "DELIMITER $$\nCREATE DEFINER=`b`@`%` FUNCTION `f`() RETURNS int\n  RETURN 1$$\nDELIMITER ;",
                ),
                obj(
                    ObjectKind::Event,
                    "e",
                    "DELIMITER $$\nCREATE EVENT `e` ON SCHEDULE EVERY 1 DAY DO SELECT 1$$\nDELIMITER ;",
                ),
            ],
        };
        let d = run(DbKind::Mysql, &src, &tgt, &CompareOptions::default());
        assert_eq!(find(&d, "f").status, DiffStatus::Same);
        assert_eq!(find(&d, "e").status, DiffStatus::Drop);
        let p = find(&d, "p");
        assert_eq!(p.status, DiffStatus::Alter);
        assert_eq!(p.steps[0].sql, "DROP PROCEDURE IF EXISTS `shop2`.`p`;");
        assert_eq!(
            p.steps[1].sql,
            "DELIMITER $$\nCREATE PROCEDURE `p`()\nBEGIN SELECT 2; END$$\nDELIMITER ;"
        );
        assert!(!p.source_ddl.contains("DEFINER="));
    }

    #[test]
    fn requalify_names() {
        assert_eq!(
            requalify(
                DbKind::Postgres,
                "CREATE FUNCTION public.f() ... \"public\".t, xpublic.t, a.public.t",
                "public",
                "tgt"
            ),
            "CREATE FUNCTION \"tgt\".f() ... \"tgt\".t, xpublic.t, a.public.t"
        );
        assert_eq!(
            requalify(
                DbKind::Mysql,
                "select `shop`.`t`.`id` from `shop`.`t`",
                "shop",
                ""
            ),
            "select `t`.`id` from `t`"
        );
        assert_eq!(requalify(DbKind::Mysql, "shop.t", "shop", "x"), "shop.t");
    }

    #[test]
    fn definer_and_canonical() {
        assert_eq!(
            strip_definer(
                "CREATE ALGORITHM=UNDEFINED DEFINER=`ro ot`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1"
            ),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(
            strip_definer("CREATE VIEW v AS SELECT 'DEFINER=x'"),
            "CREATE VIEW v AS SELECT 'DEFINER=x'"
        );
        let o = CompareOptions {
            ignore_case: true,
            ..Default::default()
        };
        let src = SchemaDef::default();
        let side = Side {
            def: &src,
            database: "",
            schema: "",
        };
        let cx = Ctx {
            kind: DbKind::Postgres,
            o: &o,
            src: &side,
            tgt: &side,
            kinds: &[],
        };
        assert_eq!(
            cx.canonical("SELECT  A -- note\n FROM \"T\" WHERE x = 'Ab'"),
            "select a from \"t\" where x = 'Ab'"
        );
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
        assert!(!type_narrows(
            DbKind::Postgres,
            "timestamp(3) without time zone",
            "timestamp(6) without time zone"
        ));
        assert!(!type_narrows(DbKind::Postgres, "integer", "numeric"));
        assert!(!type_narrows(DbKind::Sqlite, "INTEGER", "TEXT"));
        assert!(type_narrows(DbKind::Sqlite, "TEXT", "INTEGER"));
    }

    #[test]
    fn selective_table_items_mysql_postgres_sqlite() {
        let mut src_t = table(
            "orders",
            &[
                ("id", "int"),
                ("customer_id", "int"),
                ("email", "varchar(100)"),
                ("note", "varchar(50)"),
            ],
        );
        src_t.indexes.push(index("idx_email", &["email"]));
        src_t.indexes.push(index("idx_note", &["note"]));
        src_t.foreign_keys.push(ForeignKeyDef {
            name: "fk_customer".into(),
            columns: vec!["customer_id".into()],
            ref_table: "customer".into(),
            ref_columns: vec!["id".into()],
            ..Default::default()
        });
        src_t.comment = "订单".into();

        let mut tgt_t = table(
            "orders",
            &[
                ("id", "int"),
                ("customer_id", "int"),
                ("note", "varchar(100)"),
                ("legacy", "int"),
            ],
        );
        tgt_t.indexes.push(index("idx_legacy", &["legacy"]));
        tgt_t.comment = "旧".into();

        let src = SchemaDef {
            tables: vec![src_t],
            objects: Vec::new(),
        };
        let tgt = SchemaDef {
            tables: vec![tgt_t],
            objects: Vec::new(),
        };
        let o = CompareOptions::default();

        // MySQL：展开细项包含字段、索引、外键、表属性，且依赖关系正确。
        let s_side = Side {
            def: &src,
            database: "shop",
            schema: "",
        };
        let t_side = Side {
            def: &tgt,
            database: "shop2",
            schema: "",
        };
        let diffs = compare(DbKind::Mysql, &s_side, &t_side, &o, &all_kinds());
        let ord = find(&diffs, "orders");
        assert!(ord.items.iter().any(|x| x.id == "col:+:email"
            && x.status == DiffStatus::Create
            && x.source_name == "email"
            && x.target_name.is_empty()));
        let alt_note = ord.items.iter().find(|x| x.id == "col:~:note").unwrap();
        assert_eq!(alt_note.status, DiffStatus::Alter);
        assert!(alt_note.data_loss.is_some());
        assert_eq!(alt_note.source_name, "note");
        assert_eq!(alt_note.target_name, "note");
        assert!(
            alt_note
                .changes
                .contains(&chg("type", "varchar(50)", "varchar(100)")),
            "{:?}",
            alt_note.changes
        );
        let opt_comment = ord.items.iter().find(|x| x.id == "opt:comment").unwrap();
        assert_eq!(opt_comment.changes, vec![chg("value", "订单", "旧")]);
        let drop_legacy = ord.items.iter().find(|x| x.id == "col:-:legacy").unwrap();
        assert!(drop_legacy.source_name.is_empty() && drop_legacy.target_name == "legacy");
        assert!(drop_legacy.requires.iter().any(|r| r.starts_with("idx:-:")));
        let add_idx_email = ord.items.iter().find(|x| x.name == "idx_email").unwrap();
        assert_eq!(add_idx_email.requires, vec!["col:+:email".to_string()]);

        // 只同步新增列 email 与它的索引 idx_email，跳过删列 legacy、跳过缩窄列 note、跳过外键与注释。
        let partial = plan(
            DbKind::Mysql,
            &s_side,
            &t_side,
            &o,
            &all_kinds(),
            &[ObjectSelection {
                kind: ObjectKind::Table,
                name: "orders".into(),
                items: Some(vec!["col:+:email".into(), add_idx_email.id.clone()]),
                ..Default::default()
            }],
        );
        assert_eq!(partial.losses, 0);
        assert!(partial.script.contains("ADD COLUMN `email` varchar(100)"));
        assert!(partial.script.contains("ADD INDEX `idx_email` (`email`)"));
        assert!(!partial.script.contains("legacy"));
        assert!(!partial.script.contains("note"));
        assert!(!partial.script.contains("fk_customer"));
        assert!(!partial.script.contains("COMMENT="));

        // SQLite：只勾选独立索引变化时不重建表。
        let add_idx_note = ord.items.iter().find(|x| x.name == "idx_note").unwrap();
        let sqlite_plan = plan(
            DbKind::Sqlite,
            &Side {
                def: &src,
                database: "main",
                schema: "",
            },
            &Side {
                def: &tgt,
                database: "main",
                schema: "",
            },
            &o,
            &all_kinds(),
            &[ObjectSelection {
                kind: ObjectKind::Table,
                name: "orders".into(),
                items: Some(vec![add_idx_note.id.clone()]),
                ..Default::default()
            }],
        );
        assert!(
            sqlite_plan
                .script
                .contains("CREATE INDEX \"idx_note\" ON \"orders\" (\"note\")")
        );
        assert!(!sqlite_plan.script.contains("_rd_new_"));

        // PostgreSQL：未勾选删列时不删除重建依赖它的视图。
        let pg_src = SchemaDef {
            tables: src.tables.clone(),
            objects: vec![obj(
                ObjectKind::View,
                "v1",
                "CREATE OR REPLACE VIEW public.v1 AS SELECT orders.id FROM orders;",
            )],
        };
        let pg_tgt = SchemaDef {
            tables: tgt.tables.clone(),
            objects: vec![obj(
                ObjectKind::View,
                "v1",
                "CREATE OR REPLACE VIEW tgt.v1 AS SELECT orders.id FROM orders;",
            )],
        };
        let pg_plan = plan(
            DbKind::Postgres,
            &Side {
                def: &pg_src,
                database: "main",
                schema: "public",
            },
            &Side {
                def: &pg_tgt,
                database: "main",
                schema: "tgt",
            },
            &o,
            &all_kinds(),
            &[ObjectSelection {
                kind: ObjectKind::Table,
                name: "orders".into(),
                items: Some(vec!["col:+:email".into()]),
                ..Default::default()
            }],
        );
        assert!(pg_plan.script.contains("ADD COLUMN \"email\" varchar(100)"));
        assert!(!pg_plan.script.contains("DROP VIEW"));

        // 比较选项关闭索引和外键比较时，即使同时删列也不产生悬空索引引用。
        let no_idx_fk = CompareOptions {
            indexes: false,
            foreign_keys: false,
            ..Default::default()
        };
        let d2 = compare(DbKind::Mysql, &s_side, &t_side, &no_idx_fk, &all_kinds());
        let o2 = find(&d2, "orders");
        assert!(o2.error.is_none(), "{:?}", o2.error);
        let sql2 = script(DbKind::Mysql, "shop2", "", &o2.steps);
        assert!(!sql2.contains("idx_email") && !sql2.contains("fk_customer"));
    }
}
