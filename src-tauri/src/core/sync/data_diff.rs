//! 数据同步的比较：两边按比较键排序读取，边读边归并，得到要插入、更新、删除的行。
//!
//! 数据库按 [`order_expr`] 返回的顺序必须和 [`cmp_keys`] 一致：数字按数值，其他按文本或二进制的字节序
//! （UTF-8 的字节序就是码点顺序）。文本列的排序规则可能忽略大小写，所以改为按字节排序。
//! 读取时发现顺序对不上或者比较键重复就报错，不会给出错误的差异。

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use tokio::sync::mpsc;

use crate::core::db::{Cell, DbKind, hex_upper, parse_hex};
use crate::core::export::is_number;
use crate::core::sql::dml::{bin_literal, typed_literal};
use crate::core::sync::type_map::{Family, base_name, family};

/// 比较键一列的排序方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOrder {
    /// 数字：按数值比较。
    Number,
    /// 日期时间、uuid、二进制、PostgreSQL 的布尔：数据库自己的顺序就是文本或字节的顺序。
    Native,
    /// 文本：数据库里改为按字节排序。
    Text,
    /// SQL Server 的文本：按 UTF-16 的编码单元排序，和字节序只在增补字符上不同。
    Utf16,
}

impl KeyOrder {
    /// 能直接用列做范围条件（分段校验时用），不需要转换。
    pub fn native(self) -> bool {
        !matches!(self, KeyOrder::Text | KeyOrder::Utf16)
    }
}

/// 比较值和生成字面量时按哪一类处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    /// 数字：按数值比较，字面量不加引号。
    Number,
    /// 二进制：写成十六进制字面量（PostgreSQL 的 bytea 读出来就是 `\x` 开头的文本，原样写回）。
    Binary,
    /// SQLite 没有声明类型或类型不常见的列：值像数字时不加引号，保留原来的存储类型。
    Loose,
    /// Oracle、达梦、SQL Server 的定长文本：两边列的长度可以不同，末尾补的空格不算差异。
    Padded,
    /// SQL Server 里文本以外、按文本读出来的类型（日期时间、uniqueidentifier 等）：
    /// 转成文本后格式和读到的不同，定位行时直接按列比较。
    Direct,
    Other,
}

pub fn key_order(kind: DbKind, ty: &str) -> KeyOrder {
    let text = if kind == DbKind::Mssql {
        KeyOrder::Utf16
    } else {
        KeyOrder::Text
    };
    match family(kind, ty) {
        Family::Integer | Family::Numeric => KeyOrder::Number,
        // Oracle 的 BOOLEAN 读出来是 FALSE、TRUE，文本顺序和它的顺序一致。
        Family::Bool if !matches!(kind, DbKind::Postgres | DbKind::Oracle) => KeyOrder::Number,
        Family::Binary => KeyOrder::Native,
        _ if kind == DbKind::Sqlite => KeyOrder::Text,
        Family::Bool => KeyOrder::Native,
        // MySQL 的 TIME 可以是负数，文本顺序和数值顺序不同。
        // SQL Server 的 datetimeoffset 按 UTC 排序，和带时区的文本不同。
        Family::DateTime
            if !(kind == DbKind::Mysql && base_name(ty) == "time")
                && base_name(ty) != "datetimeoffset" =>
        {
            KeyOrder::Native
        }
        Family::Text if base_name(ty) == "uuid" => KeyOrder::Native,
        _ => text,
    }
}

pub fn value_kind(kind: DbKind, ty: &str) -> ValueKind {
    match family(kind, ty) {
        Family::Integer | Family::Numeric => ValueKind::Number,
        Family::Bool if !matches!(kind, DbKind::Postgres | DbKind::Oracle) => ValueKind::Number,
        Family::Binary => ValueKind::Binary,
        _ if kind == DbKind::Mssql => match base_name(ty).as_str() {
            "char" | "nchar" => ValueKind::Padded,
            "varchar" | "nvarchar" | "text" | "ntext" | "sysname" => ValueKind::Other,
            _ => ValueKind::Direct,
        },
        Family::Text
            if kind.plsql() && matches!(base_name(ty).as_str(), "char" | "character" | "nchar") =>
        {
            ValueKind::Padded
        }
        Family::Text => ValueKind::Other,
        _ if kind == DbKind::Sqlite => ValueKind::Loose,
        _ => ValueKind::Other,
    }
}

/// 排序用的表达式，col 是加了引号的列名。
pub fn order_expr(kind: DbKind, col: &str, order: KeyOrder) -> String {
    match (order, kind) {
        (KeyOrder::Text, DbKind::Mysql) => format!("CAST(CONVERT({col} USING utf8mb4) AS BINARY)"),
        (KeyOrder::Text, DbKind::Postgres) => format!("({col}::text) COLLATE \"C\""),
        (KeyOrder::Text, DbKind::Sqlite) => format!("CAST({col} AS TEXT) COLLATE BINARY"),
        // 国家字符集的列，或者数据库的字符集不是 UTF-8：转成 UTF-8 的字节再排序。
        // 函数最多返回 2000 字节，长的文本分段排。
        (KeyOrder::Text, DbKind::Oracle) => {
            let part = |from: u32| {
                format!("UTL_I18N.STRING_TO_RAW(SUBSTR({col}, {from}, 500), 'AL32UTF8')")
            };
            let mut s = part(1);
            for from in (501..4000).step_by(500) {
                s.push_str(&format!(
                    " NULLS FIRST, CASE WHEN LENGTH({col}) >= {from} THEN {} END",
                    part(from)
                ));
            }
            s
        }
        // 不区分大小写的实例、末尾的空格都会影响文本自己的顺序，转成 UTF-8 的字节再排序，长度没有限制。
        (KeyOrder::Text, DbKind::Dameng) => dm_bytes(col),
        // 比较时短的文本会用空格补齐，末尾加上最小的字符，和按编码单元比较的结果一样。
        (KeyOrder::Utf16, _) => {
            format!("(CAST({col} AS nvarchar(max)) + NCHAR(1)) COLLATE Latin1_General_100_BIN2")
        }
        _ => col.to_string(),
    }
}

/// 达梦：文本的 UTF-8 字节，和数据库的字符集无关。
fn dm_bytes(col: &str) -> String {
    format!("UTL_I18N.STRING_TO_RAW({col}, 'UTF8')")
}

/// SQL Server：文本的 UTF-16 字节，和排序规则、末尾的空格无关。
fn utf16_bytes(s: &str) -> String {
    format!("CAST(CAST({s} AS nvarchar(max)) AS varbinary(max))")
}

/// 按比较键排序读取：columns 的前 orders.len() 列是比较键，cond 是 WHERE 条件（可以为空）。
pub fn select_sql(
    kind: DbKind,
    table: &str,
    columns: &[String],
    orders: &[KeyOrder],
    cond: &str,
) -> String {
    let q = |c: &String| kind.quote_ident(c);
    let cols = columns.iter().map(q).collect::<Vec<_>>().join(", ");
    let nulls = if kind == DbKind::Postgres || kind.plsql() {
        " NULLS FIRST"
    } else {
        ""
    };
    let order = columns
        .iter()
        .zip(orders)
        .map(|(c, o)| format!("{}{nulls}", order_expr(kind, &q(c), *o)))
        .collect::<Vec<_>>()
        .join(", ");
    let filter = if cond.is_empty() {
        String::new()
    } else {
        format!(" WHERE {cond}")
    };
    format!("SELECT {cols} FROM {table}{filter} ORDER BY {order}")
}

/// 一段行的行数和校验和，两边相同时跳过逐行比较。SQLite 在本机读取很快，不分段。
/// 每列写成“长度:值”，NULL 写成 N，拼接后不会有歧义；MD5 分成两段 60 位整数分别求和。
pub fn checksum_sql(kind: DbKind, table: &str, columns: &[String], cond: &str) -> Option<String> {
    let filter = if cond.is_empty() {
        String::new()
    } else {
        format!(" WHERE {cond}")
    };
    let q = |c: &String| kind.quote_ident(c);
    match kind {
        DbKind::Mysql => {
            let parts = columns
                .iter()
                .map(|c| {
                    let c = q(c);
                    format!("COALESCE(CONCAT(LENGTH({c}), ':', {c}), 'N')")
                })
                .collect::<Vec<_>>()
                .join(", ");
            let half = |from: u32| {
                format!(
                    "COALESCE(SUM(CAST(CONV(SUBSTRING(m, {from}, 15), 16, 10) AS UNSIGNED)), 0)"
                )
            };
            Some(format!(
                "SELECT COUNT(*), {}, {} FROM (SELECT MD5(CONCAT({parts})) AS m FROM {table}{filter}) x",
                half(1),
                half(16)
            ))
        }
        DbKind::Postgres => {
            let parts = columns
                .iter()
                .map(|c| {
                    let c = q(c);
                    format!("coalesce(length({c}::text) || ':' || {c}::text, 'N')")
                })
                .collect::<Vec<_>>()
                .join(" || ");
            let half = |from: u32| {
                format!("coalesce(sum(('x' || substr(m, {from}, 15))::bit(60)::bigint), 0)")
            };
            Some(format!(
                "SELECT count(*), {}, {} FROM (SELECT md5({parts}) AS m FROM {table}{filter}) x",
                half(1),
                half(16)
            ))
        }
        // Oracle 拼接后的文本有长度限制，也不分段；达梦、SQL Server 同样整张表比较。
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse
        | DbKind::Oracle
        | DbKind::Dameng
        | DbKind::Mssql => None,
    }
}

fn bytes(c: &Cell) -> Cow<'_, [u8]> {
    match c {
        Cell::Null => Cow::Borrowed(&[]),
        Cell::Text(s) => Cow::Borrowed(s.as_bytes()),
        Cell::Bin { hex, .. } => Cow::Owned(parse_hex(hex).unwrap_or_default()),
    }
}

/// 十进制数的各部分：整数部分去掉开头的 0，小数部分去掉末尾的 0。
struct Dec<'a> {
    neg: bool,
    int: &'a str,
    frac: &'a str,
}

impl<'a> Dec<'a> {
    fn parse(s: &'a str) -> Option<Self> {
        let s = s.trim();
        let (neg, s) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let (int, frac) = s.split_once('.').unwrap_or((s, ""));
        let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
        if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) {
            return None;
        }
        let int = int.trim_start_matches('0');
        let frac = frac.trim_end_matches('0');
        Some(Dec {
            neg: neg && !(int.is_empty() && frac.is_empty()),
            int,
            frac,
        })
    }

    fn magnitude(&self, o: &Dec) -> Ordering {
        self.int
            .len()
            .cmp(&o.int.len())
            .then_with(|| self.int.cmp(o.int))
            .then_with(|| self.frac.cmp(o.frac))
    }
}

/// 按数值比较两个数字文本；有指数、Infinity、NaN 时按浮点数比较（NaN 最大，与 PostgreSQL 一致）。
pub fn cmp_num(a: &str, b: &str) -> Ordering {
    if let (Some(x), Some(y)) = (Dec::parse(a), Dec::parse(b)) {
        return match (x.neg, y.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => x.magnitude(&y),
            (true, true) => y.magnitude(&x),
        };
    }
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => x.total_cmp(&y),
        _ => a.cmp(b),
    }
}

pub fn cmp_cell(a: &Cell, b: &Cell, order: KeyOrder) -> Ordering {
    match (a, b) {
        (Cell::Null, Cell::Null) => Ordering::Equal,
        (Cell::Null, _) => Ordering::Less,
        (_, Cell::Null) => Ordering::Greater,
        (Cell::Text(x), Cell::Text(y)) if order == KeyOrder::Number => cmp_num(x, y),
        (Cell::Text(x), Cell::Text(y)) if order == KeyOrder::Utf16 => {
            x.encode_utf16().cmp(y.encode_utf16())
        }
        (Cell::Bin { hex: x, .. }, Cell::Bin { hex: y, .. }) => x.cmp(y),
        _ => bytes(a).cmp(&bytes(b)),
    }
}

pub fn cmp_keys(a: &[Cell], b: &[Cell], orders: &[KeyOrder]) -> Ordering {
    for (i, o) in orders.iter().enumerate() {
        match cmp_cell(&a[i], &b[i], *o) {
            Ordering::Equal => {}
            x => return x,
        }
    }
    Ordering::Equal
}

/// 两边的值是否相同：数字按数值（`1.50` 和 `1.5` 相同），其他按文本或字节。
pub fn same_value(a: &Cell, b: &Cell, kind: ValueKind) -> bool {
    match (a, b) {
        (Cell::Null, Cell::Null) => true,
        (Cell::Null, _) | (_, Cell::Null) => false,
        (Cell::Text(x), Cell::Text(y)) if kind == ValueKind::Number => {
            cmp_num(x, y) == Ordering::Equal
        }
        (Cell::Text(x), Cell::Text(y)) if kind == ValueKind::Padded => {
            x.trim_end_matches(' ') == y.trim_end_matches(' ')
        }
        (Cell::Text(x), Cell::Text(y)) => x == y,
        (Cell::Bin { hex: x, .. }, Cell::Bin { hex: y, .. }) => x == y,
        _ => bytes(a) == bytes(b),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Source,
    Target,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeError {
    /// 同一边有两行的比较键相同。
    Duplicate(Side, Vec<Cell>),
    /// 数据库返回的顺序和比较规则不一致。
    Order(Side),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diff {
    Same,
    /// 只有源有的行：插入目标。
    Insert(Vec<Cell>),
    /// 只有目标有的行：从目标删除。
    Delete(Vec<Cell>),
    /// 比较键相同、其他列不同：changed 是不同的列。
    Update {
        source: Vec<Cell>,
        target: Vec<Cell>,
        changed: Vec<u32>,
    },
}

/// 一边读出的行，按批从通道收到。
pub struct RowStream {
    rx: mpsc::Receiver<Vec<Vec<Cell>>>,
    buf: VecDeque<Vec<Cell>>,
    last: Option<Vec<Cell>>,
    side: Side,
}

impl RowStream {
    pub fn new(rx: mpsc::Receiver<Vec<Vec<Cell>>>, side: Side) -> Self {
        RowStream {
            rx,
            buf: VecDeque::new(),
            last: None,
            side,
        }
    }

    /// 缓冲里有下一行时返回 true。
    async fn fill(&mut self) -> bool {
        while self.buf.is_empty() {
            match self.rx.recv().await {
                Some(rows) => self.buf.extend(rows),
                None => return false,
            }
        }
        true
    }

    fn take(&mut self, orders: &[KeyOrder]) -> Result<Vec<Cell>, MergeError> {
        let row = self.buf.pop_front().expect("fill 之后才取");
        let k = orders.len();
        if let Some(last) = &self.last {
            match cmp_keys(last, &row[..k], orders) {
                Ordering::Less => {}
                Ordering::Equal => return Err(MergeError::Duplicate(self.side, row[..k].to_vec())),
                Ordering::Greater => return Err(MergeError::Order(self.side)),
            }
        }
        self.last = Some(row[..k].to_vec());
        Ok(row)
    }
}

/// 比较的列：前 orders.len() 列是比较键，values 是每一列（含比较键）的值类型。
#[derive(Debug, Clone)]
pub struct Spec {
    pub orders: Vec<KeyOrder>,
    pub values: Vec<ValueKind>,
    /// 比较键相同的行是否比较其他列；为 false 时都算相同。
    pub compare_values: bool,
}

/// 归并两边的行，每得到一个结果调用一次 emit，emit 返回 false 时停下。返回 true 表示两边都读完了。
pub async fn merge(
    src: &mut RowStream,
    dst: &mut RowStream,
    spec: &Spec,
    mut emit: impl FnMut(Diff) -> bool,
) -> Result<bool, MergeError> {
    let orders = &spec.orders[..];
    let k = orders.len();
    loop {
        let has_src = src.fill().await;
        let has_dst = dst.fill().await;
        let ord = match (has_src, has_dst) {
            (false, false) => return Ok(true),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (true, true) => cmp_keys(&src.buf[0][..k], &dst.buf[0][..k], orders),
        };
        let d = match ord {
            Ordering::Less => Diff::Insert(src.take(orders)?),
            Ordering::Greater => Diff::Delete(dst.take(orders)?),
            Ordering::Equal => {
                let s = src.take(orders)?;
                let t = dst.take(orders)?;
                let compared = if spec.compare_values {
                    s.len().min(t.len())
                } else {
                    k
                };
                let changed: Vec<u32> = (k..compared)
                    .filter(|&i| !same_value(&s[i], &t[i], spec.values[i]))
                    .map(|i| i as u32)
                    .collect();
                if changed.is_empty() {
                    Diff::Same
                } else {
                    Diff::Update {
                        source: s,
                        target: t,
                        changed,
                    }
                }
            }
        };
        if !emit(d) {
            return Ok(false);
        }
    }
}

/// 布隆过滤器的位数（8 MB）。一千万条修改时误判约 5%，误判的值只是在核对时多看一次。
const BLOOM_BITS: usize = 1 << 26;

struct Bloom(Vec<u64>);

impl Bloom {
    fn new() -> Self {
        Bloom(vec![0; BLOOM_BITS / 64])
    }

    fn probes(h: u64) -> impl Iterator<Item = usize> {
        let (a, b) = (h as u32 as usize, (h >> 32) as usize | 1);
        (0..3).map(move |i| a.wrapping_add(i * b) % BLOOM_BITS)
    }

    fn insert(&mut self, h: u64) {
        for p in Self::probes(h) {
            self.0[p / 64] |= 1 << (p % 64);
        }
    }

    fn contains(&self, h: u64) -> bool {
        Self::probes(h).all(|p| self.0[p / 64] & (1 << (p % 64)) != 0)
    }
}

/// 找出同一张表内互换唯一值的修改：一行要改成的值，正是另一行要改掉的旧值。
/// 先删除、再修改、最后新增的顺序解决不了这种冲突，执行前标出来。
/// 比较时只把修改前后的值记进两个布隆过滤器，结束后再读一遍全部修改，只核对过滤器命中的值，内存不随修改的行数增长。
pub struct SwapCheck {
    /// 唯一键的列在比较列里的位置（不含比较键本身）。
    sets: Vec<Vec<usize>>,
    values: Vec<ValueKind>,
    /// 修改前、修改后的唯一值；有修改改到唯一键时才分配。
    filters: Option<(Bloom, Bloom)>,
}

fn hash_cells(set: usize, row: &[Cell], cols: &[usize]) -> Option<u64> {
    let mut h = DefaultHasher::new();
    set.hash(&mut h);
    for &i in cols {
        match &row[i] {
            // NULL 不占用唯一值。
            Cell::Null => return None,
            Cell::Text(s) => (0u8, s).hash(&mut h),
            Cell::Bin { hex, .. } => (1u8, hex).hash(&mut h),
        }
    }
    Some(h.finish())
}

impl SwapCheck {
    pub fn new(sets: Vec<Vec<usize>>, values: Vec<ValueKind>) -> Self {
        SwapCheck {
            sets,
            values,
            filters: None,
        }
    }

    fn changed(cols: &[usize], values: &[ValueKind], source: &[Cell], target: &[Cell]) -> bool {
        !cols
            .iter()
            .all(|&i| same_value(&source[i], &target[i], values[i]))
    }

    /// 比较时按顺序记录每一条修改。
    pub fn update(&mut self, source: &[Cell], target: &[Cell]) {
        let SwapCheck {
            sets,
            values,
            filters,
        } = self;
        for (j, cols) in sets.iter().enumerate() {
            if !Self::changed(cols, values, source, target) {
                continue;
            }
            let (olds, news) = filters.get_or_insert_with(|| (Bloom::new(), Bloom::new()));
            if let Some(h) = hash_cells(j, target, cols) {
                olds.insert(h);
            }
            if let Some(h) = hash_cells(j, source, cols) {
                news.insert(h);
            }
        }
    }

    /// 可能冲突的修改的序号。records 按顺序再给一遍全部修改：(序号, 修改后, 修改前)。
    pub fn finish<E>(
        self,
        records: impl Iterator<Item = Result<(u64, Vec<Cell>, Vec<Cell>), E>>,
    ) -> Result<HashSet<u64>, E> {
        let mut out = HashSet::new();
        let Some((old_filter, new_filter)) = &self.filters else {
            return Ok(out);
        };
        // 修改后的值可能等于别的行修改前的值，以及修改前的值可能等于别的行修改后的值。
        let mut news: Vec<(u64, u64)> = Vec::new();
        let mut olds: HashMap<u64, u64> = HashMap::new();
        for r in records {
            let (index, source, target) = r?;
            for (j, cols) in self.sets.iter().enumerate() {
                if !Self::changed(cols, &self.values, &source, &target) {
                    continue;
                }
                if let Some(h) = hash_cells(j, &source, cols)
                    && old_filter.contains(h)
                {
                    news.push((h, index));
                }
                if let Some(h) = hash_cells(j, &target, cols)
                    && new_filter.contains(h)
                {
                    olds.insert(h, index);
                }
            }
        }
        for (h, index) in news {
            if let Some(&other) = olds.get(&h)
                && other != index
            {
                out.insert(index);
                out.insert(other);
            }
        }
        Ok(out)
    }
}

/// 生成同步一张表的语句。columns 的前 key 列是比较键。
pub struct RowSql<'a> {
    pub kind: DbKind,
    /// 带库名或模式名、加了引号的表名。
    pub table: &'a str,
    pub columns: &'a [String],
    pub values: &'a [ValueKind],
    /// 各列类型。SQL Server 写回 hierarchyid、geography、geometry 时用。
    pub types: &'a [String],
    pub key: usize,
    /// MySQL 的反斜杠是否为转义字符。
    pub backslash: bool,
    /// PostgreSQL 的标识列要写入指定的值。
    pub overriding: bool,
}

impl RowSql<'_> {
    fn ident(&self, i: usize) -> String {
        self.kind.quote_ident(&self.columns[i])
    }

    pub fn literal(&self, c: &Cell, i: usize) -> String {
        let kind = self.values.get(i).copied().unwrap_or(ValueKind::Other);
        match c {
            Cell::Null => "NULL".into(),
            Cell::Bin { hex, .. } => bin_literal(self.kind, hex),
            Cell::Text(s) => match kind {
                ValueKind::Number | ValueKind::Loose if is_number(s) => s.clone(),
                ValueKind::Binary if self.kind != DbKind::Postgres => {
                    bin_literal(self.kind, &hex_upper(s.as_bytes()))
                }
                _ => {
                    let ty = self.types.get(i).map_or("", String::as_str);
                    typed_literal(self.kind, ty, s, self.backslash)
                }
            },
        }
    }

    /// 比较键按字节比较，MySQL、SQLite 的列可能按不区分大小写的规则比较，达梦还会忽略末尾的空格，只用 `=` 会选中别的行。
    /// 返回按字节比较这一列的写法，不需要时为 None；原来的条件保留，才能用上索引。
    fn exact(&self, c: &Cell, i: usize) -> Option<String> {
        let text = matches!(c, Cell::Text(_))
            && matches!(
                self.values.get(i),
                Some(ValueKind::Other | ValueKind::Padded)
            );
        match self.kind {
            DbKind::Mysql if text => Some(format!(
                "CONVERT({} USING utf8mb4) COLLATE utf8mb4_bin",
                self.ident(i)
            )),
            DbKind::Sqlite if text => Some(format!("{} COLLATE BINARY", self.ident(i))),
            DbKind::Dameng if text => Some(dm_bytes(&self.ident(i))),
            DbKind::Mssql if text => Some(utf16_bytes(&self.ident(i))),
            _ => None,
        }
    }

    /// 和 [`Self::exact`] 比较的值。达梦写成字节：不区分大小写时，写法只差大小写的函数调用会被当成同一个。
    fn exact_literal(&self, c: &Cell, i: usize) -> String {
        match c {
            Cell::Text(s) if self.kind == DbKind::Dameng => {
                bin_literal(self.kind, &hex_upper(s.as_bytes()))
            }
            Cell::Text(_) if self.kind == DbKind::Mssql => utf16_bytes(&self.literal(c, i)),
            c => self.literal(c, i),
        }
    }

    /// 定位一行的条件。
    fn cond(&self, key: &[Cell]) -> String {
        (0..self.key)
            .map(|i| match &key[i] {
                Cell::Null => format!("{} IS NULL", self.ident(i)),
                c => {
                    let v = self.literal(c, i);
                    let exact = self
                        .exact(c, i)
                        .map(|e| format!(" AND {e} = {}", self.exact_literal(c, i)))
                        .unwrap_or_default();
                    format!("{} = {v}{exact}", self.ident(i))
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    pub fn insert(&self, rows: &[&[Cell]]) -> String {
        let cols = (0..self.columns.len())
            .map(|i| self.ident(i))
            .collect::<Vec<_>>()
            .join(", ");
        let overriding = if self.overriding {
            " OVERRIDING SYSTEM VALUE"
        } else {
            ""
        };
        let values = rows
            .iter()
            .map(|r| {
                format!(
                    "({})",
                    r.iter()
                        .enumerate()
                        .map(|(i, c)| self.literal(c, i))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join(",\n");
        format!(
            "INSERT INTO {} ({cols}){overriding} VALUES\n{values}",
            self.table
        )
    }

    pub fn delete(&self, keys: &[&[Cell]]) -> String {
        let simple = self.key == 1 && keys.iter().all(|k| k[0] != Cell::Null);
        let cond = if keys.len() == 1 {
            self.cond(keys[0])
        } else if simple {
            let list: Vec<String> = keys.iter().map(|k| self.literal(&k[0], 0)).collect();
            // Oracle 的 IN 列表最多 1000 项。
            if self.kind == DbKind::Oracle && list.len() > 1000 {
                let parts: Vec<String> = list
                    .chunks(1000)
                    .map(|c| format!("{} IN ({})", self.ident(0), c.join(", ")))
                    .collect();
                return format!("DELETE FROM {} WHERE {}", self.table, parts.join(" OR "));
            }
            let list = list.join(", ");
            let exact = keys.iter().find_map(|k| self.exact(&k[0], 0)).map(|e| {
                let list: Vec<String> = keys.iter().map(|k| self.exact_literal(&k[0], 0)).collect();
                format!(" AND {e} IN ({})", list.join(", "))
            });
            format!("{} IN ({list}){}", self.ident(0), exact.unwrap_or_default())
        } else {
            keys.iter()
                .map(|k| format!("({})", self.cond(k)))
                .collect::<Vec<_>>()
                .join("\n   OR ")
        };
        format!("DELETE FROM {} WHERE {cond}", self.table)
    }

    pub fn update(&self, source: &[Cell], target: &[Cell], changed: &[u32]) -> String {
        let set = changed
            .iter()
            .map(|&i| {
                let i = i as usize;
                format!("{} = {}", self.ident(i), self.literal(&source[i], i))
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "UPDATE {} SET {set} WHERE {}",
            self.table,
            self.cond(target)
        )
    }

    /// 比较键在 [lo, hi) 之间的条件，用于分段校验；比较键都是 [`KeyOrder::native`] 且不为 NULL。
    pub fn range(&self, lo: Option<&[Cell]>, hi: Option<&[Cell]>) -> String {
        let tuple = |key: &[Cell]| {
            let vals = (0..self.key)
                .map(|i| self.literal(&key[i], i))
                .collect::<Vec<_>>();
            if self.key == 1 {
                vals[0].clone()
            } else {
                format!("({})", vals.join(", "))
            }
        };
        let cols = if self.key == 1 {
            self.ident(0)
        } else {
            format!(
                "({})",
                (0..self.key)
                    .map(|i| self.ident(i))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut parts = Vec::new();
        if let Some(lo) = lo {
            parts.push(format!("{cols} >= {}", tuple(lo)));
        }
        if let Some(hi) = hi {
            parts.push(format!("{cols} < {}", tuple(hi)));
        }
        parts.join(" AND ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    #[test]
    fn numbers() {
        use Ordering::*;
        assert_eq!(cmp_num("9", "10"), Less);
        assert_eq!(cmp_num("1.50", "1.5"), Equal);
        assert_eq!(cmp_num("-2", "-10"), Greater);
        assert_eq!(cmp_num("-0.0", "0"), Equal);
        assert_eq!(cmp_num("0.25", "0.5"), Less);
        assert_eq!(cmp_num("007", "7"), Equal);
        assert_eq!(cmp_num("1e3", "999"), Greater);
        assert_eq!(cmp_num("NaN", "Infinity"), Greater);
        assert_eq!(cmp_num("-Infinity", "-1e300"), Less);
        assert!(same_value(&t("1.50"), &t("1.5"), ValueKind::Number));
        assert!(!same_value(&t("1.50"), &t("1.5"), ValueKind::Other));
        assert!(same_value(&Cell::bin(&[0x61]), &t("a"), ValueKind::Binary));
        assert!(!same_value(&Cell::Null, &t(""), ValueKind::Other));
        assert!(same_value(&t("a  "), &t("a"), ValueKind::Padded));
        assert_eq!(
            value_kind(DbKind::Dameng, "CHAR(6 CHAR)"),
            ValueKind::Padded
        );
        assert_eq!(
            value_kind(DbKind::Postgres, "character(6)"),
            ValueKind::Other
        );
    }

    #[test]
    fn key_orders() {
        use DbKind::*;
        assert_eq!(key_order(Mysql, "bigint unsigned"), KeyOrder::Number);
        assert_eq!(key_order(Mysql, "tinyint(1)"), KeyOrder::Number);
        assert_eq!(key_order(Mysql, "varchar(20)"), KeyOrder::Text);
        assert_eq!(key_order(Mysql, "datetime(3)"), KeyOrder::Native);
        assert_eq!(key_order(Mysql, "time"), KeyOrder::Text);
        assert_eq!(key_order(Mysql, "varbinary(16)"), KeyOrder::Native);
        assert_eq!(key_order(Postgres, "uuid"), KeyOrder::Native);
        assert_eq!(key_order(Postgres, "text"), KeyOrder::Text);
        assert_eq!(key_order(Postgres, "integer[]"), KeyOrder::Text);
        assert_eq!(key_order(Sqlite, "INTEGER"), KeyOrder::Number);
        assert_eq!(key_order(Sqlite, "DATETIME"), KeyOrder::Text);
        assert_eq!(key_order(Sqlite, ""), KeyOrder::Text);
        assert_eq!(value_kind(Sqlite, ""), ValueKind::Loose);
        assert_eq!(value_kind(Postgres, "boolean"), ValueKind::Other);

        // 文本按字节：大写在小写前面，与忽略大小写的排序规则不同。
        assert_eq!(cmp_cell(&t("B"), &t("a"), KeyOrder::Text), Ordering::Less);
        assert_eq!(
            cmp_cell(&t("é"), &t("z"), KeyOrder::Text),
            Ordering::Greater
        );
        assert_eq!(
            cmp_cell(&Cell::Null, &t(""), KeyOrder::Text),
            Ordering::Less
        );
        assert_eq!(
            cmp_cell(&t("10"), &t("9"), KeyOrder::Number),
            Ordering::Greater
        );
        assert_eq!(
            cmp_cell(
                &t("2024-01-01 10:00:00"),
                &t("2024-01-01 10:00:00.5"),
                KeyOrder::Native
            ),
            Ordering::Less
        );
    }

    #[test]
    fn sql_shapes() {
        let cols = vec!["id".to_string(), "name".to_string()];
        assert_eq!(
            select_sql(
                DbKind::Postgres,
                "\"s\".\"t\"",
                &cols,
                &[KeyOrder::Text],
                ""
            ),
            "SELECT \"id\", \"name\" FROM \"s\".\"t\" ORDER BY (\"id\"::text) COLLATE \"C\" NULLS FIRST"
        );
        assert_eq!(
            select_sql(
                DbKind::Mysql,
                "`d`.`t`",
                &cols,
                &[KeyOrder::Number],
                "`id` >= 5"
            ),
            "SELECT `id`, `name` FROM `d`.`t` WHERE `id` >= 5 ORDER BY `id`"
        );
        let my = checksum_sql(DbKind::Mysql, "`t`", &cols, "").unwrap();
        assert!(my.starts_with(
            "SELECT COUNT(*), COALESCE(SUM(CAST(CONV(SUBSTRING(m, 1, 15), 16, 10) AS UNSIGNED)), 0)"
        ));
        assert!(
            my.contains("MD5(CONCAT(COALESCE(CONCAT(LENGTH(`id`), ':', `id`), 'N'), COALESCE(")
        );
        let pg = checksum_sql(DbKind::Postgres, "\"t\"", &cols, "\"id\" < 9").unwrap();
        assert!(pg.contains(
            "md5(coalesce(length(\"id\"::text) || ':' || \"id\"::text, 'N') || coalesce("
        ));
        assert!(pg.ends_with("FROM \"t\" WHERE \"id\" < 9) x"));
        assert!(checksum_sql(DbKind::Sqlite, "\"t\"", &cols, "").is_none());
    }

    #[test]
    fn statements() {
        let cols = vec!["id".to_string(), "name".to_string(), "data".to_string()];
        let values = [ValueKind::Number, ValueKind::Other, ValueKind::Binary];
        let mut w = RowSql {
            kind: DbKind::Mysql,
            table: "`d`.`t`",
            columns: &cols,
            values: &values,
            types: &[],
            key: 1,
            backslash: true,
            overriding: false,
        };
        let a = vec![t("1"), t("O'Re\\illy"), t("ab")];
        let b = vec![t("2"), Cell::Null, Cell::bin(&[0xff])];
        assert_eq!(
            w.insert(&[&a, &b]),
            "INSERT INTO `d`.`t` (`id`, `name`, `data`) VALUES\n(1, 'O''Re\\\\illy', X'6162'),\n(2, NULL, X'FF')"
        );
        assert_eq!(
            w.delete(&[&a, &b]),
            "DELETE FROM `d`.`t` WHERE `id` IN (1, 2)"
        );
        assert_eq!(w.delete(&[&a]), "DELETE FROM `d`.`t` WHERE `id` = 1");
        assert_eq!(
            w.update(&b, &a, &[1, 2]),
            "UPDATE `d`.`t` SET `name` = NULL, `data` = X'FF' WHERE `id` = 1"
        );
        assert_eq!(w.range(Some(&a), Some(&b)), "`id` >= 1 AND `id` < 2");
        let names = ["name".to_string()];
        let text = RowSql {
            columns: &names,
            values: &[ValueKind::Other],
            ..w
        };
        let (x, y) = ([t("a")], [t("b")]);
        assert_eq!(
            text.delete(&[&x, &y]),
            "DELETE FROM `d`.`t` WHERE `name` IN ('a', 'b') AND CONVERT(`name` USING utf8mb4) COLLATE utf8mb4_bin IN ('a', 'b')"
        );
        let text = RowSql {
            kind: DbKind::Sqlite,
            ..text
        };
        assert_eq!(
            text.delete(&[&x]),
            "DELETE FROM `d`.`t` WHERE \"name\" = 'a' AND \"name\" COLLATE BINARY = 'a'"
        );
        assert_eq!(w.range(None, None), "");

        w.key = 2;
        w.kind = DbKind::Postgres;
        w.overriding = true;
        let c = vec![t("3"), Cell::Null, t("\\x00")];
        assert_eq!(
            w.delete(&[&a, &c]),
            "DELETE FROM `d`.`t` WHERE (\"id\" = 1 AND \"name\" = 'O''Re\\illy')\n   OR (\"id\" = 3 AND \"name\" IS NULL)"
        );
        assert!(
            w.insert(&[&c])
                .contains(") OVERRIDING SYSTEM VALUE VALUES\n(3, NULL, '\\x00')")
        );
        assert_eq!(
            w.range(Some(&a), None),
            "(\"id\", \"name\") >= (1, 'O''Re\\illy')"
        );
    }

    fn stream(rows: Vec<Vec<Cell>>, side: Side) -> RowStream {
        let (tx, rx) = mpsc::channel(rows.len().max(1));
        for r in rows {
            tx.try_send(vec![r]).unwrap();
        }
        RowStream::new(rx, side)
    }

    fn row(id: &str, v: &str) -> Vec<Cell> {
        vec![t(id), t(v)]
    }

    #[tokio::test]
    async fn merge_rows() {
        let spec = Spec {
            orders: vec![KeyOrder::Number],
            values: vec![ValueKind::Number, ValueKind::Other],
            compare_values: true,
        };
        let mut s = stream(
            vec![row("1", "a"), row("2", "b"), row("4", "d"), row("10", "x")],
            Side::Source,
        );
        let mut d = stream(
            vec![row("2", "B"), row("3", "c"), row("4", "d"), row("11", "y")],
            Side::Target,
        );
        let mut out = Vec::new();
        assert_eq!(
            merge(&mut s, &mut d, &spec, |x| {
                out.push(x);
                true
            })
            .await,
            Ok(true)
        );
        assert_eq!(
            out,
            vec![
                Diff::Insert(row("1", "a")),
                Diff::Update {
                    source: row("2", "b"),
                    target: row("2", "B"),
                    changed: vec![1]
                },
                Diff::Delete(row("3", "c")),
                Diff::Same,
                Diff::Insert(row("10", "x")),
                Diff::Delete(row("11", "y")),
            ]
        );

        // 不比较值：比较键相同就算相同，目标可以只读比较键。
        let keys_only = Spec {
            compare_values: false,
            ..spec.clone()
        };
        let mut s = stream(vec![row("1", "a"), row("2", "b")], Side::Source);
        let mut d = stream(vec![vec![t("2")], vec![t("3")]], Side::Target);
        let mut out = Vec::new();
        assert_eq!(
            merge(&mut s, &mut d, &keys_only, |x| {
                out.push(x);
                true
            })
            .await,
            Ok(true)
        );
        assert_eq!(
            out,
            vec![
                Diff::Insert(row("1", "a")),
                Diff::Same,
                Diff::Delete(vec![t("3")])
            ]
        );

        let mut s = stream(vec![row("1", "a"), row("1", "b")], Side::Source);
        let mut d = stream(vec![], Side::Target);
        assert_eq!(
            merge(&mut s, &mut d, &spec, |_| true).await,
            Err(MergeError::Duplicate(Side::Source, vec![t("1")]))
        );

        let mut s = stream(vec![], Side::Source);
        let mut d = stream(vec![row("b", ""), row("a", "")], Side::Target);
        let text = Spec {
            orders: vec![KeyOrder::Text],
            ..spec.clone()
        };
        assert_eq!(
            merge(&mut s, &mut d, &text, |_| true).await,
            Err(MergeError::Order(Side::Target))
        );

        let mut s = stream(vec![row("1", "a"), row("2", "b")], Side::Source);
        let mut d = stream(vec![], Side::Target);
        let mut n = 0;
        assert_eq!(
            merge(&mut s, &mut d, &spec, |_| {
                n += 1;
                false
            })
            .await,
            Ok(false)
        );
        assert_eq!(n, 1);
    }

    #[test]
    fn swaps() {
        let values = vec![ValueKind::Number, ValueKind::Other, ValueKind::Other];
        // 第 0 条：a → b，第 1 条：b → a，互换唯一值；第 2 条改成新值，不冲突；第 3 条改的不是唯一列；
        // 第 4 条改成 NULL，不占用唯一值；第 5 条改成第 2 条的旧值 c，两条都标出。
        let updates = vec![
            (vec![t("1"), t("b"), t("x")], vec![t("1"), t("a"), t("x")]),
            (vec![t("2"), t("a"), t("x")], vec![t("2"), t("b"), t("x")]),
            (vec![t("3"), t("z"), t("x")], vec![t("3"), t("c"), t("x")]),
            (vec![t("4"), t("d"), t("y")], vec![t("4"), t("d"), t("x")]),
            (
                vec![t("5"), Cell::Null, t("x")],
                vec![t("5"), t("e"), t("x")],
            ),
            (vec![t("6"), t("c"), t("x")], vec![t("6"), t("f"), t("x")]),
        ];
        let mut c = SwapCheck::new(vec![vec![1]], values.clone());
        for (s, d) in &updates {
            c.update(s, d);
        }
        let records = updates
            .iter()
            .enumerate()
            .map(|(i, (s, d))| Ok::<_, ()>((i as u64, s.clone(), d.clone())));
        assert_eq!(c.finish(records), Ok(HashSet::from([0, 1, 2, 5])));

        // 没有改到唯一键时不分配过滤器，也不再读一遍。
        let mut c = SwapCheck::new(vec![vec![1]], values);
        c.update(&updates[3].0, &updates[3].1);
        assert!(c.filters.is_none());
        assert_eq!(
            c.finish(std::iter::once(Err("不应读取"))),
            Ok(HashSet::new())
        );
    }
}
