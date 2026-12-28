import { format } from "sql-formatter";
import { dbApi } from "./api";
import type { DbKind, Stmt } from "./types";

const FORMAT_LANG = { mysql: "mysql", postgres: "postgresql", sqlite: "sqlite", oracle: "plsql", redis: "sqlite", elasticsearch: "sqlite", opensearch: "sqlite" } as const;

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
const ORACLE_GAP = /\/\*[\s\S]*?(?:\*\/|$)|--[^\n]*|;|^[^\S\n]*\/[^\S\n]*$/gm;
/** 自带函数的查询，主体里的分号不能动。 */
const WITH_ROUTINE = /^WITH\s+(?:FUNCTION|PROCEDURE)\b/i;

/**
 * 格式化 Oracle 脚本，stmts 是后端拆分的结果。PL/SQL（以分号结尾的语句）sql-formatter 排不好，原样保留；
 * 单独一行的斜杠它不认识，也原样保留；其余的语句连同中间的注释一起格式化。
 */
export function formatOracle(sql: string, stmts: Pick<Stmt, "start" | "end">[]): string {
  let out = "";
  /** 还没输出的内容从这里开始。 */
  let from = 0;
  const push = (text: string, sep: string) => {
    if (text.trim()) out += (out && sep) + text;
  };
  const flush = (to: number) => {
    const text = sql.slice(from, to);
    if (text.trim()) push(format(text, { language: "plsql", keywordCase: "upper", tabWidth: 2 }), "\n\n");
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
  }
  flush(sql.length);
  return out;
}

/**
 * 格式化 SQL。before 是所选内容前面的文本，用来确定选中部分开头生效的分隔符。
 * sql-formatter 不认识 DELIMITER，会把命令和语句并成一行，所以拆开后只格式化语句。
 */
export async function formatScript(sql: string, kind: DbKind, before = ""): Promise<string> {
  const base = (s: string) => format(s, { language: FORMAT_LANG[kind], keywordCase: "upper", tabWidth: 2 });
  if (kind === "oracle") return formatOracle(sql, await dbApi.split(kind, sql));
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
