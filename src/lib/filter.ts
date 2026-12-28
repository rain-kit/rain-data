import { quoteIdent, sqlDateText } from "./format";
import type { ColumnChoice, DbKind, Sort, TableMeta } from "./types";

/** 表里枚举、SET、布尔列的固定选项，按列名查找。 */
export function columnChoices(meta: TableMeta | null): Map<string, ColumnChoice> {
  const out = new Map<string, ColumnChoice>();
  for (const c of meta?.columns ?? [])
    if (c.valueKind !== "plain" && c.options.length)
      out.set(c.name, { kind: c.valueKind, options: c.options, nullable: c.nullable, hasDefault: c.default !== null });
  return out;
}

/** 编辑单元格时用的可选值：布尔列（如 MySQL 的 tinyint(1)）直接用文本框输入，不弹出选择列表。 */
export function editChoice(choice: ColumnChoice | undefined): ColumnChoice | null {
  return choice && choice.kind !== "bool" ? choice : null;
}

export const FILTER_OPS = [
  "dateRange",
  "eq",
  "ne",
  "gt",
  "ge",
  "lt",
  "le",
  "contains",
  "notContains",
  "startsWith",
  "endsWith",
  "in",
  "notIn",
  "between",
  "notBetween",
  "isNull",
  "notNull",
  "isEmpty",
  "notEmpty",
] as const;

/** 只有搜索引擎（Elasticsearch、OpenSearch）用的运算符，SQL 的表不会出现。 */
export const SEARCH_ONLY_OPS = ["match", "matchPhrase", "queryString", "wildcard", "regexp"] as const;

export type FilterOp = (typeof FILTER_OPS)[number] | (typeof SEARCH_ONLY_OPS)[number];

/** 不需要填写值的运算符。 */
export const NO_VALUE_OPS: FilterOp[] = ["isNull", "notNull", "isEmpty", "notEmpty"];

/** 需要填写上下限两个值的运算符。 */
export const TWO_VALUE_OPS: FilterOp[] = ["between", "notBetween"];

export interface Condition {
  column: string;
  op: FilterOp;
  value: string;
  /** between 的上限。 */
  value2: string;
}

/** 生成条件时用到的列信息。 */
export interface FilterColumn {
  numeric: boolean;
  /** 日期时间列的类型，日期范围按它决定写日期还是日期时间。 */
  date?: DateKind | null;
  /** ClickHouse 里不是文本的列：模糊匹配和判断空值前要转换成文本。 */
  cast?: boolean;
  /** MySQL SET 列：包含、不包含按成员判断。 */
  set?: boolean;
}

/** 日期范围的预设；值不是预设名时是自定义范围，value、value2 是起止日期（都包含在内）。 */
export const DATE_RANGES = ["today", "yesterday", "thisWeek", "lastWeek", "thisMonth", "lastMonth", "thisYear", "last7", "last30"] as const;
export type DateRange = (typeof DATE_RANGES)[number];
export const isDateRange = (v: string): v is DateRange => (DATE_RANGES as readonly string[]).includes(v);

const day = (y: number, m: number, d: number) => new Date(y, m, d);

/** 日期范围的起点（含）和终点（不含），按本机时间计算；一周从周一开始。 */
export function rangeBounds(value: string, value2: string, now: Date): [Date, Date] | null {
  const y = now.getFullYear();
  const m = now.getMonth();
  const d = now.getDate();
  const monday = d - ((now.getDay() + 6) % 7);
  switch (value) {
    case "today":
      return [day(y, m, d), day(y, m, d + 1)];
    case "yesterday":
      return [day(y, m, d - 1), day(y, m, d)];
    case "thisWeek":
      return [day(y, m, monday), day(y, m, monday + 7)];
    case "lastWeek":
      return [day(y, m, monday - 7), day(y, m, monday)];
    case "thisMonth":
      return [day(y, m, 1), day(y, m + 1, 1)];
    case "lastMonth":
      return [day(y, m - 1, 1), day(y, m, 1)];
    case "thisYear":
      return [day(y, 0, 1), day(y + 1, 0, 1)];
    case "last7":
      return [day(y, m, d - 6), day(y, m, d + 1)];
    case "last30":
      return [day(y, m, d - 29), day(y, m, d + 1)];
  }
  const from = /^(\d{4})-(\d{2})-(\d{2})/.exec(value);
  const to = /^(\d{4})-(\d{2})-(\d{2})/.exec(value2);
  if (!from || !to) return null;
  return [day(+from[1], +from[2] - 1, +from[3]), day(+to[1], +to[2] - 1, +to[3] + 1)];
}

const NUMBER = /^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$/;

/** 字符串字面量；MySQL、ClickHouse 默认把反斜杠当转义符，要再转义一次；SQL Server 里不带 N 的文本会按数据库的代码页转换，只有 ASCII 时不加，免得 varchar 列用不上索引。 */
export function sqlString(kind: DbKind, s: string): string {
  const v = s.replaceAll("'", "''");
  if (kind === "mssql") return /^[\x00-\x7f]*$/.test(v) ? `'${v}'` : `N'${v}'`;
  return `'${kind === "mysql" || kind === "clickhouse" ? v.replaceAll("\\", "\\\\") : v}'`;
}

/** 数值列里填的数字原样写，其余按字符串。 */
const literal = (kind: DbKind, numeric: boolean, s: string) => (numeric && NUMBER.test(s.trim()) ? s.trim() : sqlString(kind, s));

/** LIKE 用 ! 作转义符，各种数据库写法一致；SQL Server 的方括号也是通配符。ClickHouse 不能指定转义符，固定是反斜杠。 */
const likeEscape = (kind: DbKind, s: string) => kind === "clickhouse" ? s.replace(/[\\%_]/g, "\\$&") : s.replace(kind === "mssql" ? /[!%_[]/g : /[!%_]/g, (m) => `!${m}`);

/** SQL Server 按登录名的语言理解 `2026-01-02 10:00:00`，换成不受语言影响的写法。 */
const isoDate = (s: string) =>
  s
    .trim()
    .replace(/^(\d{4})-(\d{2})-(\d{2})$/, "$1$2$3")
    .replace(/^(\d{4}-\d{2}-\d{2}) (?=\d{2}:\d{2}:\d{2})/, "$1T");

/** 一个条件对应的 SQL；日期范围按 now 计算具体日期。 */
export function conditionSql(kind: DbKind, cond: Condition, info: FilterColumn, now = new Date()): string {
  const col = quoteIdent(kind, cond.column);
  // PostgreSQL 不能对数字、日期等列直接用 LIKE 或和 '' 比较。
  const text = kind === "postgres" ? `CAST(${col} AS TEXT)` : info.cast ? `toString(${col})` : col;
  const lit = (s: string) => literal(kind, info.numeric, kind === "mssql" && info.date && info.date !== "time" ? isoDate(s) : s);
  const member = (not: boolean) => `FIND_IN_SET(${sqlString(kind, cond.value)}, ${col}) ${not ? "=" : ">"} 0`;
  const like = (pattern: string, not = false) => `${text} ${not ? "NOT LIKE" : "LIKE"} ${sqlString(kind, pattern)}${kind === "clickhouse" ? "" : " ESCAPE '!'"}`;
  const list = () =>
    cond.value
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean)
      .map(lit)
      .join(", ");
  switch (cond.op) {
    case "dateRange": {
      const b = rangeBounds(cond.value, cond.value2, now);
      if (!b) return "";
      const k = info.date === "date" ? "date" : "datetime";
      return `(${col} >= ${lit(sqlDateText(b[0], k))} AND ${col} < ${lit(sqlDateText(b[1], k))})`;
    }
    case "eq":
      return `${col} = ${lit(cond.value)}`;
    case "ne":
      return `${col} <> ${lit(cond.value)}`;
    case "gt":
      return `${col} > ${lit(cond.value)}`;
    case "ge":
      return `${col} >= ${lit(cond.value)}`;
    case "lt":
      return `${col} < ${lit(cond.value)}`;
    case "le":
      return `${col} <= ${lit(cond.value)}`;
    case "contains":
      return info.set ? member(false) : like(`%${likeEscape(kind, cond.value)}%`);
    case "notContains":
      return info.set ? member(true) : like(`%${likeEscape(kind, cond.value)}%`, true);
    case "startsWith":
      return like(`${likeEscape(kind, cond.value)}%`);
    case "endsWith":
      return like(`%${likeEscape(kind, cond.value)}`);
    case "in":
      return `${col} IN (${list() || lit("")})`;
    case "notIn":
      return `${col} NOT IN (${list() || lit("")})`;
    case "between":
      return `${col} BETWEEN ${lit(cond.value)} AND ${lit(cond.value2)}`;
    case "notBetween":
      return `${col} NOT BETWEEN ${lit(cond.value)} AND ${lit(cond.value2)}`;
    case "isNull":
      return `${col} IS NULL`;
    case "notNull":
      return `${col} IS NOT NULL`;
    case "isEmpty":
      // Oracle 的空字符串就是 NULL。
      return kind === "oracle" ? `${col} IS NULL` : `(${col} IS NULL OR ${text} = '')`;
    case "notEmpty":
      if (kind === "oracle") return `${col} IS NOT NULL`;
      // 达梦的空字符串是否等于 NULL 由实例设置决定，等于时不能用 <> 比较。
      return kind === "dameng" ? `LENGTH(${col}) > 0` : `(${col} IS NOT NULL AND ${text} <> '')`;
    case "match":
    case "matchPhrase":
    case "queryString":
    case "wildcard":
    case "regexp":
      return "";
  }
}

export type DateKind = "date" | "datetime" | "time";

/** ClickHouse 类型去掉外层的 Nullable、LowCardinality。 */
export function bareChType(typeName: string): string {
  let t = typeName.trim();
  for (let m = /^(?:Nullable|LowCardinality)\(([\s\S]*)\)$/.exec(t); m; m = /^(?:Nullable|LowCardinality)\(([\s\S]*)\)$/.exec(t)) t = m[1].trim();
  return t;
}

/** 按列的类型名判断是不是数值列。 */
export const isNumericType = (typeName: string, kind: DbKind | undefined) =>
  kind === "clickhouse" ? /^(U?Int\d|B?Float\d|Decimal)/.test(bareChType(typeName)) : /int|dec|num|float|double|real|serial|bit|money/i.test(typeName);

/** 筛选条件要不要先转换成文本，见 FilterColumn.cast。 */
export const needsCast = (typeName: string, kind: DbKind | undefined) => kind === "clickhouse" && !/^(String|FixedString)\b/.test(bareChType(typeName));

/** 按列的类型名判断日期时间类型；SQLite 是建表时声明的类型，其他是驱动给出的类型。Oracle 的 DATE 带时间。 */
export function dateKind(typeName: string, kind: DbKind | undefined): DateKind | null {
  const t = (kind === "clickhouse" ? bareChType(typeName) : typeName.trim()).toLowerCase();
  if (kind === "clickhouse" && t.startsWith("date32")) return "date";
  if (kind === "oracle" && t === "date") return "datetime";
  // 行版本，不是日期。
  if (kind === "mssql" && t === "timestamp") return null;
  if (/^(datetime|timestamp|smalldatetime)/.test(t)) return "datetime";
  if (/^date\b/.test(t)) return "date";
  if (/^time(tz)?\b/.test(t)) return "time";
  return null;
}

/** 已启用并且填完整的条件数。 */
export function countActiveConds(nodes: FilterNode[]): number {
  let c = 0;
  for (const n of nodes) {
    if (!n.enabled) continue;
    c += n.type === "cond" ? (isComplete(n) ? 1 : 0) : countActiveConds(n.children);
  }
  return c;
}

/** 选了列，并且填好了运算符需要的值。 */
export const isComplete = (c: Condition) =>
  !!c.column &&
  (NO_VALUE_OPS.includes(c.op) ||
    (c.value !== "" && (c.op === "dateRange" ? isDateRange(c.value) || c.value2 !== "" : !TWO_VALUE_OPS.includes(c.op) || c.value2 !== "")));

const BINARY_TYPE = /blob|binary|bytea|image/i;
const NUMBER_OPS: FilterOp[] = ["eq", "ne", "gt", "ge", "lt", "le", "between", "notBetween", "in", "notIn", "isNull", "notNull"];
const CHOICE_OPS: FilterOp[] = ["eq", "ne", "in", "notIn", "isNull", "notNull"];
const SET_OPS: FilterOp[] = ["eq", "ne", "contains", "notContains", "isNull", "notNull", "isEmpty", "notEmpty"];
/** Oracle 的大字段不能用 = 和 IN 比较，LONG 只能判断是否为 NULL。 */
const LOB_OPS: FilterOp[] = ["contains", "notContains", "startsWith", "endsWith", "isNull", "notNull"];
/** SQL Server 的 uniqueidentifier 可以按文本匹配，不能和空字符串比较。 */
const GUID_OPS: FilterOp[] = ["eq", "ne", "contains", "notContains", "startsWith", "endsWith", "in", "notIn", "isNull", "notNull"];
const TIME_OPS: FilterOp[] = ["eq", "ne", "gt", "ge", "lt", "le", "between", "notBetween", "isNull", "notNull"];

/** 列能用的运算符：按枚举、SET、日期时间、数值、二进制区分，其余列可以用除日期范围以外的全部。 */
export function opsFor(typeName: string, numeric: boolean, choice: ColumnChoice | undefined, kind: DbKind | undefined): FilterOp[] {
  if (choice?.kind === "set") return SET_OPS;
  if (choice) return CHOICE_OPS;
  const date = dateKind(typeName, kind);
  if (date) return date === "time" ? TIME_OPS : ["dateRange", ...TIME_OPS];
  if (BINARY_TYPE.test(typeName)) return ["isNull", "notNull"];
  if (kind === "oracle") {
    if (/^(raw|bfile|long|xmltype|json|vector)\b/i.test(typeName)) return ["isNull", "notNull"];
    if (/^n?clob\b/i.test(typeName)) return LOB_OPS;
  }
  if (kind === "mssql") {
    if (/^(timestamp|rowversion|xml|geometry|geography|hierarchyid|json|vector)\b/i.test(typeName)) return ["isNull", "notNull"];
    if (/^n?text\b/i.test(typeName)) return LOB_OPS;
    if (/^uniqueidentifier\b/i.test(typeName)) return GUID_OPS;
    if (/^sql_variant\b/i.test(typeName)) return NUMBER_OPS;
  }
  if (kind === "clickhouse") {
    const t = bareChType(typeName);
    if (/^(Array|Map|Tuple|Nested|Variant|Dynamic|JSON|Object|Point|Ring|LineString|MultiLineString|Polygon|MultiPolygon|Geometry)\b/.test(t)) return ["contains", "notContains", "isNull", "notNull"];
    if (/^(Simple)?AggregateFunction\b/.test(t)) return ["isNull", "notNull"];
    if (/^(UUID|IPv[46])\b/.test(t)) return GUID_OPS;
  }
  if (numeric) return NUMBER_OPS;
  return FILTER_OPS.filter((op) => op !== "dateRange");
}

export const sameSorts = (a: Sort[], b: Sort[]) => a.length === b.length && a.every((s, i) => s.column === b[i].column && s.desc === b[i].desc);

export type Join = "and" | "or";

/** 筛选条件树的一项：一个条件或一对括号；join 是和前一项之间的连接词，每层的第一项不用。 */
export type FilterNode =
  | ({ id: number; type: "cond"; enabled: boolean; join: Join } & Condition)
  | { id: number; type: "group"; enabled: boolean; join: Join; children: FilterNode[] };

let seq = 0;
export const nextRuleId = () => ++seq;
export const newCond = (column = "", join: Join = "and", op: FilterOp = "eq"): FilterNode => ({
  id: ++seq,
  type: "cond",
  enabled: true,
  join,
  column,
  op,
  value: "",
  value2: "",
});
export const newGroup = (column = "", join: Join = "and", op: FilterOp = "eq"): FilterNode => ({
  id: ++seq,
  type: "group",
  enabled: true,
  join,
  children: [newCond(column, "and", op)],
});

/** 拼成 WHERE 后面的部分；停用的项、没填完的条件和空括号跳过，AND、OR 按 SQL 的优先级计算。 */
export function filterSql(kind: DbKind, nodes: FilterNode[], info: (column: string) => FilterColumn, now = new Date()): string {
  let sql = "";
  for (const n of nodes) {
    if (!n.enabled) continue;
    let part = "";
    if (n.type === "cond") {
      if (isComplete(n)) part = conditionSql(kind, n, info(n.column), now);
    } else {
      const inner = filterSql(kind, n.children, info, now);
      if (inner) part = `(${inner})`;
    }
    if (part) sql = sql ? `${sql} ${n.join.toUpperCase()} ${part}` : part;
  }
  return sql;
}

export interface SortRule {
  id: number;
  enabled: boolean;
  column: string;
  desc: boolean;
}

export const newSort = (column = "", desc = false): SortRule => ({ id: ++seq, enabled: true, column, desc });

/** 提取已启用且选了列的排序准则；同一列重复出现时只保留第一条。 */
export function activeSorts(rules: SortRule[]): Sort[] {
  const seen = new Set<string>();
  const out: Sort[] = [];
  for (const r of rules) {
    if (!r.enabled || !r.column || seen.has(r.column)) continue;
    seen.add(r.column);
    out.push({ column: r.column, desc: r.desc });
  }
  return out;
}

/** 生成 ORDER BY 后面的部分，用于实时预览。 */
export function orderSql(kind: DbKind, sorts: Sort[]): string {
  return sorts.map((s) => `${quoteIdent(kind, s.column)}${s.desc ? " DESC" : " ASC"}`).join(", ");
}

/** 把条件拼成 WHERE 后面的部分；any 为 true 时用 OR 连接。 */
export function buildWhere(kind: DbKind, conds: Condition[], any: boolean, isNumeric: (column: string) => boolean): string {
  return conds
    .filter((c) => c.column)
    .map((c) => conditionSql(kind, c, { numeric: isNumeric(c.column) }))
    .join(any ? " OR " : " AND ");
}
