import { cellCopyText, quoteIdent } from "./format";
import type { Cell, Column, DbKind } from "./types";

export type CopyFormat = "insert" | "update" | "csv" | "json" | "markdown";

/** 复制为 INSERT / UPDATE 时的目标表。 */
export interface SqlTable {
  kind: DbKind;
  /** 已经加好引号的表名。 */
  name: string;
  /** 定位行的列；为空或结果里缺少其中的列时，UPDATE 用这一行所有列的值作为条件。 */
  key: string[];
}

export interface CopySource {
  columns: Column[];
  /** 选中的行（完整的行，UPDATE 的条件可能用到没选中的列）。 */
  rows: Cell[][];
  /** 选中的列下标。 */
  cols: number[];
}

export interface CopyResult {
  text: string;
  /** 只有开头部分的二进制值个数，这些值在 SQL 里只写出开头并加注释。 */
  truncated: number;
}

/** 十进制数字（可带小数和指数），与后端 core/export.rs 的 is_number 一致。 */
const isNumber = (s: string) => /^-?\d+(\.\d+)?([eE][+-]?\d+)?$/.test(s);

/** 能直接写进 JSON 的数字：不能有前导零（MySQL 的 ZEROFILL 列）。 */
const isJsonNumber = (s: string) => isNumber(s) && !/^-?0\d/.test(s);

/** 字符串字面量，与后端 text_literal 一致；MySQL 按默认的 sql_mode 把反斜杠当转义字符，ClickHouse 也是。 */
function textLiteral(kind: DbKind, s: string): string {
  const body = s.replaceAll("'", "''");
  return `${kind === "mssql" ? "N" : ""}'${kind === "mysql" || kind === "clickhouse" ? body.replaceAll("\\", "\\\\") : body}'`;
}

const binLiteral = (kind: DbKind, hex: string) =>
  kind === "mssql" ? `0x${hex}` : kind === "postgres" ? `'\\x${hex}'` : kind === "oracle" ? `HEXTORAW('${hex}')` : kind === "dameng" ? (hex ? `0x${hex}` : "''") : kind === "clickhouse" ? `unhex('${hex}')` : `X'${hex}'`;

/** 生成 SQL 语句。 */
function sqlStatements(src: CopySource, table: SqlTable, op: "insert" | "update"): CopyResult {
  const { kind } = table;
  const ident = (c: number) => quoteIdent(kind, src.columns[c].name);
  let truncated = 0;
  const literal = (v: Cell, c: number): string => {
    if (v === null) return "NULL";
    if (typeof v === "object") {
      if (v.hex.length >= v.len * 2) return binLiteral(kind, v.hex);
      truncated++;
      return `${binLiteral(kind, v.hex)} /* … ${v.len} bytes */`;
    }
    return src.columns[c].numeric && isNumber(v) ? v : textLiteral(kind, v);
  };

  if (op === "insert") {
    const cols = src.cols.map(ident).join(", ");
    const lines = src.rows.map((row) => `INSERT INTO ${table.name} (${cols}) VALUES (${src.cols.map((c) => literal(row[c], c)).join(", ")});`);
    return { text: lines.join("\n"), truncated };
  }

  const keyIdx = table.key.map((k) => src.columns.findIndex((c) => c.name === k));
  const where = table.key.length && keyIdx.every((i) => i >= 0) ? keyIdx : src.columns.map((_, i) => i);
  const keys = new Set(where);
  // 只选了定位列时照样写出 SET，否则语句不完整。
  const set = src.cols.length && src.cols.every((c) => keys.has(c)) ? src.cols : src.cols.filter((c) => !keys.has(c));
  const lines = src.rows.map((row) => {
    const assigns = set.map((c) => `${ident(c)} = ${literal(row[c], c)}`).join(", ");
    const conds = where.map((c) => (row[c] === null ? `${ident(c)} IS NULL` : `${ident(c)} = ${literal(row[c], c)}`)).join(" AND ");
    return kind === "clickhouse" ? `ALTER TABLE ${table.name} UPDATE ${assigns} WHERE ${conds};` : `UPDATE ${table.name} SET ${assigns} WHERE ${conds};`;
  });
  return { text: lines.join("\n"), truncated };
}

export const csvField = (s: string) => (/[,"\n\r]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s);

/** Markdown 表格的单元格：竖线转义，换行写成 <br>，与后端 core/export.rs 的 md_field 一致。 */
const mdField = (s: string) => s.replaceAll("\\", "\\\\").replaceAll("|", "\\|").replace(/\r\n|\r|\n/g, "<br>");

/**
 * 把选中的单元格转成指定格式的文本。CSV、JSON、Markdown 不需要 table；
 * nullText 用于 Markdown（CSV 里 NULL 为空，JSON 为 null）。
 */
export function copyAs(format: CopyFormat, src: CopySource, opts: { table?: SqlTable; nullText: string }): CopyResult {
  const names = src.cols.map((c) => src.columns[c].name);
  switch (format) {
    case "insert":
    case "update":
      return sqlStatements(src, opts.table!, format);
    case "csv": {
      const lines = [names.map(csvField).join(",")];
      for (const row of src.rows) lines.push(src.cols.map((c) => csvField(cellCopyText(row[c]))).join(","));
      return { text: lines.join("\n"), truncated: 0 };
    }
    case "json": {
      // 手工拼接对象，结果里有同名列时也都保留。
      const keys = names.map((n) => JSON.stringify(n));
      const items = src.rows.map((row) => {
        const fields = src.cols.map((c, i) => {
          const v = row[c];
          const value = v === null ? "null" : typeof v === "string" && src.columns[c].numeric && isJsonNumber(v) ? v : JSON.stringify(cellCopyText(v));
          return `${keys[i]}: ${value}`;
        });
        return `  {${fields.join(", ")}}`;
      });
      return { text: items.length ? `[\n${items.join(",\n")}\n]` : "[]", truncated: 0 };
    }
    case "markdown": {
      const lines = [
        `| ${names.map(mdField).join(" | ")} |`,
        `| ${src.cols.map((c) => (src.columns[c].numeric ? "---:" : "---")).join(" | ")} |`,
      ];
      for (const row of src.rows) lines.push(`| ${src.cols.map((c) => mdField(row[c] === null ? opts.nullText : cellCopyText(row[c]))).join(" | ")} |`);
      return { text: lines.join("\n"), truncated: 0 };
    }
  }
}
