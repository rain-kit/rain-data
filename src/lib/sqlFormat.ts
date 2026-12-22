import { format } from "sql-formatter";
import type { DbKind } from "./types";

const FORMAT_LANG = { mysql: "mysql", postgres: "postgresql", sqlite: "sqlite", redis: "sqlite", elasticsearch: "sqlite", opensearch: "sqlite" } as const;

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

/**
 * 格式化 SQL。before 是所选内容前面的文本，用来确定选中部分开头生效的分隔符。
 * sql-formatter 不认识 DELIMITER，会把命令和语句并成一行，所以拆开后只格式化语句。
 */
export function formatScript(sql: string, kind: DbKind, before = ""): string {
  const base = (s: string) => format(s, { language: FORMAT_LANG[kind], keywordCase: "upper", tabWidth: 2 });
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
