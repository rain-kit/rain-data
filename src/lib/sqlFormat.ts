import { clickhouse, format, formatDialect, plsql, type DialectOptions, type ParamTypes } from "sql-formatter";
import { dbApi } from "./api";
import { upperNames } from "./format";
import type { DbKind, Stmt } from "./types";

const FORMAT_LANG = { mysql: "mysql", postgres: "postgresql", sqlite: "sqlite", oracle: "plsql", dameng: "plsql", mssql: "transactsql", clickhouse: "clickhouse", redis: "sqlite", elasticsearch: "sqlite", opensearch: "sqlite" } as const;

const OPTIONS = { keywordCase: "upper", tabWidth: 2 } as const;
/** 达梦：在 Oracle 的写法上加上 // 注释和 LIMIT。 */
const DAMENG: DialectOptions = {
  ...plsql,
  name: "dameng",
  tokenizerOptions: { ...plsql.tokenizerOptions, reservedClauses: [...plsql.tokenizerOptions.reservedClauses, "LIMIT"], lineCommentTypes: ["--", "//"] },
};

const CH = clickhouse.tokenizerOptions;
/**
 * ClickHouse：自带的定义认不出可以嵌套的注释、反引号里的反斜杠和 `x'AB'` 这类字面量。
 * 名称和函数区分大小写，很多关键字又可以当名称用，所以不改大小写。
 */
const CLICKHOUSE: DialectOptions = {
  ...clickhouse,
  tokenizerOptions: {
    ...CH,
    reservedClauses: CH.reservedClauses.filter((c) => c !== "TYPE"),
    nestedBlockComments: true,
    lineCommentTypes: ["# ", "#!", "--"],
    stringTypes: [{ regex: String.raw`(?<tag>\$\w*\$)[\s\S]*?\k<tag>` }, { quote: "''-qq-bs", prefixes: ["B", "X"] }],
    identTypes: ['""-qq-bs', { regex: "(?:`[^`\\\\]*(?:\\\\.[^`\\\\]*)*`)+" }],
    operators: [...(CH.operators ?? []), "::", "!=", "<>"],
  },
};
/** 语句里带着数据的 INSERT ... FORMAT，数据里的空白和换行不能动。 */
const INLINE_DATA = /^INSERT\b[\s\S]*\bFORMAT\s+\w+(?:\s|$)/i;

/** 格式化 ClickHouse 的脚本，stmts 是后端拆分的结果；带数据的 INSERT 原样保留。 */
export function formatClickhouse(sql: string, stmts: Pick<Stmt, "start" | "end">[]): string {
  const fmt = (s: string) => formatDialect(s, { dialect: CLICKHOUSE, ...OPTIONS, keywordCase: "preserve" });
  const parts: string[] = [];
  let from = 0;
  const flush = (to: number) => {
    const text = sql.slice(from, to);
    if (text.trim()) parts.push(fmt(text));
    from = to;
  };
  for (const s of stmts) {
    const text = sql.slice(s.start, s.end);
    if (!INLINE_DATA.test(text)) continue;
    flush(s.start);
    // 数据按空行或结尾结束，后面补上一个空行。
    parts.push(text.trimEnd());
    from = s.end;
  }
  flush(sql.length);
  return parts.join("\n\n");
}

/** DELIMITER 命令，只在语句开头识别，到行尾为止。 */
const COMMAND = /DELIMITER[^\S\n]+(\S[^\n]*)/iy;
/** 注释（不含会执行的条件注释）和空白，不算语句内容。 */
const BLANK = /\s+|\/\*(?!!)[\s\S]*?(?:\*\/|$)|#[^\n]*|--(?=\s|$)[^\n]*/y;
/** 字符串、引号标识符和单词，里面的分隔符不算。 */
const TOKEN = /'(?:\\[\s\S]|''|[^'\\])*'?|"(?:\\[\s\S]|""|[^"\\])*"?|`(?:``|[^`])*`?|[\w\u0080-\uffff]+/y;

/** 注释，或引号内容（后面可能跟着 sql-formatter 在账号的 @ 前加的空格）。 */
const ACCOUNT = /\/\*[\s\S]*?(?:\*\/|$)|#[^\n]*|--(?=\s|$)[^\n]*|('(?:\\[\s\S]|''|[^'\\])*'|"(?:\\[\s\S]|""|[^"\\])*"|`(?:``|[^`])*`)( @(?=[`'"\w]))?/g;

/** command 是 DELIMITER 命令；其他的是 SQL，delimiter 是它结尾的分隔符（分号留在 text 里）。 */
type Part = { command: true; delimiter: string } | { command: false; text: string; delimiter: string };

/** 按 DELIMITER 命令拆开 MySQL 脚本，规则和后端执行时的拆分（core/sql/split）一致。 */
function splitScript(sql: string, delimiter: string): { parts: Part[]; delimiter: string } {
  const parts: Part[] = [];
  let i = 0;
  let from = 0;
  let content = false;
  const match = (re: RegExp) => {
    re.lastIndex = i;
    return re.exec(sql);
  };
  const flush = (end: string) => {
    const text = sql.slice(from, i);
    if (text.trim() || end) parts.push({ command: false, text, delimiter: end });
  };
  while (i < sql.length) {
    const command = content ? null : match(COMMAND);
    if (command) {
      flush("");
      delimiter = command[1].trim();
      parts.push({ command: true, delimiter });
      from = i += command[0].length;
      continue;
    }
    if (sql.startsWith(delimiter, i)) {
      if (delimiter !== ";") flush(delimiter);
      i += delimiter.length;
      if (delimiter !== ";") from = i;
      content = false;
      continue;
    }
    const blank = match(BLANK);
    if (blank) {
      i += blank[0].length;
      continue;
    }
    content = true;
    i += match(TOKEN)?.[0].length || 1;
  }
  flush("");
  return { parts, delimiter };
}

/** 注释，或语句之间的分号和单独一行的斜杠。 */
const ORACLE_GAP = /\/\*[\s\S]*?(?:\*\/|$)|(?:--|\/\/)[^\n]*|;|^[^\S\n]*\/[^\S\n]*$/gm;
/** 自带函数的查询，主体里的分号不能动。 */
const WITH_ROUTINE = /^WITH\s+(?:FUNCTION|PROCEDURE)\b/i;

/**
 * 格式化 Oracle 和达梦的脚本，stmts 是后端拆分的结果。PL/SQL（以分号结尾的语句）sql-formatter 排不好，原样保留；
 * 单独一行的斜杠它不认识，也原样保留；其余的语句连同中间的注释一起格式化。
 */
export function formatPlsql(sql: string, stmts: Pick<Stmt, "start" | "end">[], kind: DbKind = "oracle"): string {
  const fmt = (s: string) => (kind === "dameng" ? formatDialect(s, { dialect: DAMENG, ...OPTIONS }) : format(s, { language: "plsql", ...OPTIONS }));
  let out = "";
  /** 还没输出的内容从这里开始。 */
  let from = 0;
  const push = (text: string, sep: string) => {
    if (text.trim()) out += (out && sep) + text;
  };
  const flush = (to: number) => {
    const text = sql.slice(from, to);
    if (text.trim()) push(fmt(text), "\n\n");
    from = to;
  };
  for (let i = 0; i <= stmts.length; i++) {
    const gapFrom = i ? stmts[i - 1].end : 0;
    /** 上一条语句（带分号）的结尾，后面的注释属于下一条。 */
    let done = gapFrom;
    for (const m of sql.slice(gapFrom, stmts[i]?.start ?? sql.length).matchAll(ORACLE_GAP)) {
      const at = gapFrom + m.index;
      if (m[0] === ";") done = at + 1;
      else if (m[0].trim() === "/") {
        flush(at);
        push("/", "\n");
        from = done = at + m[0].length;
      }
    }
    const s = stmts[i];
    if (!s) break;
    const text = sql.slice(s.start, s.end);
    if (!text.endsWith(";") && !WITH_ROUTINE.test(text)) continue;
    flush(done);
    const comment = sql.slice(done, s.start).trim();
    push(comment ? `${comment}\n${text}` : text, "\n\n");
    from = s.end;
    // 自带函数的查询后面可以跟着分号。
    const semi = text.endsWith(";") ? null : /^\s*;/.exec(sql.slice(from));
    if (semi) {
      out += ";";
      from += semi[0].length;
    }
  }
  flush(sql.length);
  return out;
}

/** SQL Server 里 sql-formatter 不认识的写法（`%%physloc%%`、SQLCMD 变量、`$action`、金额），当作参数原样输出。 */
const MSSQL_PARAMS: ParamTypes = {
  custom: [String.raw`%%\w+%%`, String.raw`\$\(\w+\)`, String.raw`\$[A-Za-z]\w*`, String.raw`\$\d+(?:\.\d*)?`].map((regex) => ({ regex })),
};
/** 单独一行的 GO，后面可以有执行次数和行注释。 */
const GO_LINE = /^[^\S\n]*GO(?:[^\S\n]+\d+)?[^\S\n]*(?:--[^\n]*)?$/im;
const MSSQL_TOKEN = /'(?:''|[^'])*'?|"(?:""|[^"])*"?|\[(?:\]\]|[^\]])*\]?|--[^\n]*/y;

/** 去掉字符串、引号标识符和注释（可以嵌套），只留下关键字。 */
function bareTsql(sql: string): string {
  let out = "";
  for (let i = 0; i < sql.length; ) {
    if (sql.startsWith("/*", i)) {
      let depth = 0;
      do {
        const [open, close] = [sql.startsWith("/*", i), sql.startsWith("*/", i)];
        depth += open ? 1 : close ? -1 : 0;
        i += open || close ? 2 : 1;
      } while (depth && i < sql.length);
      out += " ";
      continue;
    }
    MSSQL_TOKEN.lastIndex = i;
    const m = MSSQL_TOKEN.exec(sql);
    out += m ? " " : sql[i];
    i += m?.[0].length || 1;
  }
  return out;
}

/** 过程、函数、触发器，或带 BEGIN ... END 的批次。 */
const MSSQL_BLOCK =
  /\bBEGIN\b(?!\s+(?:TRAN|TRANSACTION|DISTRIBUTED|DIALOG|CONVERSATION)\b)|^\s*(?:CREATE(?:\s+OR\s+ALTER)?|ALTER)\s+(?:PROC|PROCEDURE|FUNCTION|TRIGGER)\b/i;

/**
 * 格式化 SQL Server 的脚本，stmts 是后端按 GO 拆分的批次。sql-formatter 不认识 GO，批次之间的内容原样保留；
 * 过程、函数、触发器和带 BEGIN ... END 的批次它排不好，也原样保留。
 */
export function formatTsql(sql: string, stmts: Pick<Stmt, "start" | "end">[]): string {
  const fmt = (s: string) => {
    if (MSSQL_BLOCK.test(bareTsql(s))) return s;
    const out = format(s, { language: "transactsql", paramTypes: MSSQL_PARAMS, ...OPTIONS });
    // 叫 GO 的列会被排到单独一行，变成批次的分隔。
    return GO_LINE.test(out) ? s : out;
  };
  const parts: string[] = [];
  let from = 0;
  const gap = (to: number) => {
    const text = sql.slice(from, to).trim();
    if (text) parts.push(text);
  };
  for (const s of stmts) {
    gap(s.start);
    // GO 和下一个批次之间空一行，注释紧挨着它后面的语句。
    if (parts.length && GO_LINE.test(parts[parts.length - 1].split("\n").pop()!)) parts.push("");
    parts.push(fmt(sql.slice(s.start, s.end)));
    from = s.end;
  }
  gap(sql.length);
  return parts.join("\n");
}

/**
 * 格式化 SQL。before 是所选内容前面的文本，用来确定选中部分开头生效的分隔符。
 * sql-formatter 不认识 DELIMITER，会把命令和语句并成一行，所以拆开后只格式化语句。
 */
export async function formatScript(sql: string, kind: DbKind, before = ""): Promise<string> {
  const base = (s: string) => format(s, { language: FORMAT_LANG[kind], ...OPTIONS });
  if (upperNames(kind)) return formatPlsql(sql, await dbApi.split(kind, sql), kind);
  if (kind === "mssql") return formatTsql(sql, await dbApi.split(kind, sql));
  if (kind === "clickhouse") return formatClickhouse(sql, await dbApi.split(kind, sql));
  if (kind !== "mysql") return base(sql);
  // `user` @`host` 还原成 `user`@`host`。
  const fmt = (s: string) => base(s).replace(ACCOUNT, (m, quoted?: string, at?: string) => (at ? `${quoted}@` : m));
  let out = "";
  let prev: Part | undefined;
  for (const p of splitScript(sql, splitScript(before, ";").delimiter).parts) {
    // DELIMITER 命令紧挨着它包住的语句，其他地方空一行。
    if (prev) out += (prev.command && prev.delimiter !== ";") || (p.command && p.delimiter === ";") ? "\n" : "\n\n";
    if (p.command) out += `DELIMITER ${p.delimiter}`;
    else {
      // 分隔符原来另起一行的保持另起一行，避免落进结尾的行注释里。
      const gap = p.delimiter ? p.text.slice(p.text.trimEnd().length) : "";
      out += fmt(p.text) + (gap.includes("\n") ? "\n" : gap) + p.delimiter;
    }
    prev = p;
  }
  return out;
}
