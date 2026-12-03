import { quoteIdent } from "./format";
import type { DbKind } from "./types";

export const FILTER_OPS = [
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
  "isNull",
  "notNull",
  "isEmpty",
  "notEmpty",
] as const;

export type FilterOp = (typeof FILTER_OPS)[number];

/** 不需要填写值的运算符。 */
export const NO_VALUE_OPS: FilterOp[] = ["isNull", "notNull", "isEmpty", "notEmpty"];

export interface Condition {
  column: string;
  op: FilterOp;
  value: string;
  /** between 的上限。 */
  value2: string;
}

const NUMBER = /^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$/;

/** 字符串字面量；MySQL 默认把反斜杠当转义符，要再转义一次。 */
export function sqlString(kind: DbKind, s: string): string {
  const v = s.replaceAll("'", "''");
  return `'${kind === "mysql" ? v.replaceAll("\\", "\\\\") : v}'`;
}

/** 数值列里填的数字原样写，其余按字符串。 */
const literal = (kind: DbKind, numeric: boolean, s: string) => (numeric && NUMBER.test(s.trim()) ? s.trim() : sqlString(kind, s));

/** LIKE 用 ! 作转义符，三种数据库写法一致。 */
const likeEscape = (s: string) => s.replace(/[!%_]/g, (m) => `!${m}`);

/** 一个条件对应的 SQL。 */
export function conditionSql(kind: DbKind, cond: Condition, numeric: boolean): string {
  const col = quoteIdent(kind, cond.column);
  // PostgreSQL 不能对数字、日期等列直接用 LIKE 或和 '' 比较。
  const text = kind === "postgres" ? `CAST(${col} AS TEXT)` : col;
  const lit = (s: string) => literal(kind, numeric, s);
  const like = (pattern: string, not = false) => `${text} ${not ? "NOT LIKE" : "LIKE"} ${sqlString(kind, pattern)} ESCAPE '!'`;
  const list = () =>
    cond.value
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean)
      .map(lit)
      .join(", ");
  switch (cond.op) {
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
      return like(`%${likeEscape(cond.value)}%`);
    case "notContains":
      return like(`%${likeEscape(cond.value)}%`, true);
    case "startsWith":
      return like(`${likeEscape(cond.value)}%`);
    case "endsWith":
      return like(`%${likeEscape(cond.value)}`);
    case "in":
      return `${col} IN (${list() || lit("")})`;
    case "notIn":
      return `${col} NOT IN (${list() || lit("")})`;
    case "between":
      return `${col} BETWEEN ${lit(cond.value)} AND ${lit(cond.value2)}`;
    case "isNull":
      return `${col} IS NULL`;
    case "notNull":
      return `${col} IS NOT NULL`;
    case "isEmpty":
      return `(${col} IS NULL OR ${text} = '')`;
    case "notEmpty":
      return `(${col} IS NOT NULL AND ${text} <> '')`;
  }
}

export type DateKind = "date" | "datetime" | "time";

/** 按列的类型名判断日期时间类型；MySQL、PostgreSQL 是驱动给出的类型，SQLite 是建表时声明的类型。 */
export function dateKind(typeName: string): DateKind | null {
  const t = typeName.trim().toLowerCase();
  if (/^(datetime|timestamp|smalldatetime)/.test(t)) return "datetime";
  if (/^date\b/.test(t)) return "date";
  if (/^time(tz)?\b/.test(t)) return "time";
  return null;
}

/** 选了列，并且填好了运算符需要的值。 */
export const isComplete = (c: Condition) =>
  !!c.column && (NO_VALUE_OPS.includes(c.op) || (c.value !== "" && (c.op !== "between" || c.value2 !== "")));

export type Join = "and" | "or";

/** 筛选条件树的一项：一个条件或一对括号；join 是和前一项之间的连接词，每层的第一项不用。 */
export type FilterNode =
  | ({ id: number; type: "cond"; join: Join } & Condition)
  | { id: number; type: "group"; join: Join; children: FilterNode[] };

/** 拼成 WHERE 后面的部分；没填完的条件和空括号跳过，AND、OR 按 SQL 的优先级计算。 */
export function filterSql(kind: DbKind, nodes: FilterNode[], isNumeric: (column: string) => boolean): string {
  let sql = "";
  for (const n of nodes) {
    let part = "";
    if (n.type === "cond") {
      if (isComplete(n)) part = conditionSql(kind, n, isNumeric(n.column));
    } else {
      const inner = filterSql(kind, n.children, isNumeric);
      if (inner) part = `(${inner})`;
    }
    if (part) sql = sql ? `${sql} ${n.join.toUpperCase()} ${part}` : part;
  }
  return sql;
}

/** 把条件拼成 WHERE 后面的部分；any 为 true 时用 OR 连接。 */
export function buildWhere(kind: DbKind, conds: Condition[], any: boolean, isNumeric: (column: string) => boolean): string {
  return conds
    .filter((c) => c.column)
    .map((c) => conditionSql(kind, c, isNumeric(c.column)))
    .join(any ? " OR " : " AND ");
}
