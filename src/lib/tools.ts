import { reformatJson } from "./format";

// 工具页使用的纯函数，不依赖界面。

export const toHex = (bytes: Uint8Array) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

/** 字符数，包含空格和换行；表情等占两个 UTF-16 单元的字符算一个。 */
export const charCount = (text: string) => text.length - (text.match(/[\ud800-\udbff][\udc00-\udfff]/g)?.length ?? 0);

// ---------- 编解码 ----------

const utf8Decode = (bytes: Uint8Array) => new TextDecoder("utf-8", { fatal: true }).decode(bytes);

export function toBase64(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
}

/** 同时接受 URL 安全字符和省略的填充。 */
function fromBase64(text: string): Uint8Array {
  let s = text.replace(/\s/g, "").replace(/-/g, "+").replace(/_/g, "/");
  s += "=".repeat((4 - (s.length % 4)) % 4);
  return Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
}

/** 忽略大小写、空白、`:` `-` `,` 分隔和 `0x`、`\x` 前缀。 */
function fromHex(text: string): Uint8Array {
  const s = text.replace(/0x|\\x/gi, "").replace(/[\s:,-]/g, "");
  if (s.length % 2 !== 0 || /[^0-9a-f]/i.test(s)) throw new Error("hex");
  const bytes = new Uint8Array(s.length / 2);
  for (let i = 0; i < bytes.length; i++) bytes[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}

export const base64Encode = (text: string) => toBase64(new TextEncoder().encode(text));

/** 内容必须是合法的 UTF-8。 */
export const base64Decode = (text: string) => utf8Decode(fromBase64(text));

export const hexEncode = (text: string) => toHex(new TextEncoder().encode(text));

/** 内容必须是合法的 UTF-8。 */
export const hexDecode = (text: string) => utf8Decode(fromHex(text));

/** 二进制内容的写法，与后端 core/crypto 的 Encoding 一致。 */
export type BinaryEncoding = "text" | "hex" | "base64";

/** 按写法解码后的字节数，内容无效时返回 null。 */
export function byteLength(text: string, encoding: BinaryEncoding): number | null {
  try {
    if (encoding === "hex") return fromHex(text).length;
    if (encoding === "base64") return fromBase64(text).length;
    return new TextEncoder().encode(text).length;
  } catch {
    return null;
  }
}

export function unicodeEscape(text: string): string {
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    out += c > 0x7e ? `\\u${c.toString(16).padStart(4, "0")}` : text[i];
  }
  return out;
}

export function unicodeUnescape(text: string): string {
  return text.replace(/\\u\{([0-9a-fA-F]{1,6})\}|\\u([0-9a-fA-F]{4})/g, (_, cp: string | undefined, unit: string | undefined) =>
    cp ? String.fromCodePoint(parseInt(cp, 16)) : String.fromCharCode(parseInt(unit!, 16)),
  );
}

export const jsonFormat = (text: string) => reformatJson(text);
export const jsonMinify = (text: string) => reformatJson(text, 0);

/** 最外层是数组时返回元素个数，是对象时返回字段个数，其他值返回 null。 */
export function jsonSize(text: string): { kind: "array" | "object"; count: number } | null {
  const v: unknown = JSON.parse(text);
  if (Array.isArray(v)) return { kind: "array", count: v.length };
  return typeof v === "object" && v !== null ? { kind: "object", count: Object.keys(v).length } : null;
}

export const jsonEscape = (text: string) => JSON.stringify(text).slice(1, -1);

/** 输入可以带或不带两端的引号。 */
export function jsonUnescape(text: string): string {
  const s = text.trim();
  return JSON.parse(s.startsWith('"') && s.endsWith('"') && s.length > 1 ? s : `"${s}"`);
}

export interface Jwt {
  header: unknown;
  payload: Record<string, unknown>;
}

export function decodeJwt(token: string): Jwt {
  const parts = token.trim().replace(/^Bearer\s+/i, "").split(".");
  if (parts.length < 2) throw new Error("jwt");
  const payload = JSON.parse(base64Decode(parts[1]));
  if (typeof payload !== "object" || payload === null) throw new Error("jwt");
  return { header: JSON.parse(base64Decode(parts[0])), payload };
}

// ---------- 哈希 ----------

const S = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
const K = Array.from({ length: 64 }, (_, i) => Math.floor(Math.abs(Math.sin(i + 1)) * 2 ** 32));

/** WebCrypto 不提供 MD5，这里按 RFC 1321 实现。 */
export function md5(data: Uint8Array): string {
  const len = data.length;
  const blocks = ((len + 8) >>> 6) + 1;
  const buf = new Uint8Array(blocks * 64);
  buf.set(data);
  buf[len] = 0x80;
  const view = new DataView(buf.buffer);
  view.setUint32(buf.length - 8, (len * 8) >>> 0, true);
  view.setUint32(buf.length - 4, Math.floor(len / 0x20000000), true);

  const h = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
  for (let off = 0; off < buf.length; off += 64) {
    let [a, b, c, d] = h;
    for (let i = 0; i < 64; i++) {
      let f: number, g: number;
      if (i < 16) [f, g] = [(b & c) | (~b & d), i];
      else if (i < 32) [f, g] = [(d & b) | (~d & c), (5 * i + 1) % 16];
      else if (i < 48) [f, g] = [b ^ c ^ d, (3 * i + 5) % 16];
      else [f, g] = [c ^ (b | ~d), (7 * i) % 16];
      const x = (a + f + K[i] + view.getUint32(off + g * 4, true)) | 0;
      const s = S[(i >> 4) * 4 + (i % 4)];
      [a, d, c] = [d, c, b];
      b = (b + ((x << s) | (x >>> (32 - s)))) | 0;
    }
    h[0] = (h[0] + a) | 0;
    h[1] = (h[1] + b) | 0;
    h[2] = (h[2] + c) | 0;
    h[3] = (h[3] + d) | 0;
  }
  const out = new DataView(new ArrayBuffer(16));
  h.forEach((v, i) => out.setUint32(i * 4, v, true));
  return toHex(new Uint8Array(out.buffer));
}

export const hashAlgos = ["MD5", "SHA-1", "SHA-256", "SHA-384", "SHA-512"] as const;
export type HashAlgo = (typeof hashAlgos)[number];

export async function digest(algo: HashAlgo, data: Uint8Array<ArrayBuffer>): Promise<string> {
  if (algo === "MD5") return md5(data);
  return toHex(new Uint8Array(await crypto.subtle.digest(algo, data)));
}

// ---------- 随机 ----------

/** 拒绝采样，保证 0..n-1 均匀分布。 */
function randomIndex(n: number): number {
  const limit = Math.floor(0x100000000 / n) * n;
  const buf = new Uint32Array(1);
  do crypto.getRandomValues(buf);
  while (buf[0] >= limit);
  return buf[0] % n;
}

export function uuidV4(): string {
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = toHex(b);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

export const charsets = {
  upper: "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
  lower: "abcdefghijklmnopqrstuvwxyz",
  digits: "0123456789",
  symbols: "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~",
};
export type Charset = keyof typeof charsets;
const similar = /[0O1lI|]/g;

/** 去掉空白和重复字符，避免重复字符被选中的概率更高。 */
export const uniqueChars = (s: string) => [...new Set(s.replace(/\s/g, ""))].join("");

/** pools 为每一种选中的字符；生成的密码包含每一种，长度小于种类数时不保证。 */
export function randomPassword(length: number, pools: string[], excludeSimilar: boolean): string {
  pools = pools.map((p) => uniqueChars(excludeSimilar ? p.replace(similar, "") : p)).filter(Boolean);
  const all = uniqueChars(pools.join(""));
  if (!all || length < 1) return "";
  for (let attempt = 0; ; attempt++) {
    const pw = Array.from({ length }, () => all[randomIndex(all.length)]).join("");
    if (attempt >= 100 || length < pools.length || pools.every((p) => [...p].some((c) => pw.includes(c)))) return pw;
  }
}

// ---------- 时间 ----------

/** 10 位左右按秒，13 位左右按毫秒。 */
export function parseTimestamp(text: string): { date: Date; unit: "s" | "ms" } | null {
  const s = text.trim();
  if (!/^-?\d+(\.\d+)?$/.test(s)) return null;
  const n = Number(s);
  const unit = Math.abs(n) >= 1e11 ? "ms" : "s";
  const date = new Date(unit === "ms" ? n : n * 1000);
  return Number.isNaN(date.getTime()) ? null : { date, unit };
}

/** 不带时区的 "YYYY-MM-DD HH:mm:ss" 按本地时间解析，其余交给 Date.parse（如 ISO 8601）。 */
export function parseDateTime(text: string): Date | null {
  const s = text.trim();
  const m = /^(\d{4})[-/](\d{1,2})[-/](\d{1,2})(?:[ T](\d{1,2}):(\d{1,2})(?::(\d{1,2})(?:\.(\d{1,3}))?)?)?$/.exec(s);
  const date = m
    ? new Date(+m[1], +m[2] - 1, +m[3], +(m[4] ?? 0), +(m[5] ?? 0), +(m[6] ?? 0), +(m[7] ?? "0").padEnd(3, "0"))
    : new Date(Date.parse(s));
  if (Number.isNaN(date.getTime())) return null;
  // 2 月 30 日、25 点这样的时间会被顺延到后面，当作无效。
  if (m && (date.getMonth() !== +m[2] - 1 || date.getDate() !== +m[3] || +(m[4] ?? 0) > 23 || +(m[5] ?? 0) > 59 || +(m[6] ?? 0) > 59)) return null;
  return date;
}

// ---------- 进制 ----------

const prefixes: Record<number, RegExp> = { 2: /^0b/, 8: /^0o/, 16: /^0x/ };

export function parseBigInt(text: string, base: number): bigint {
  let s = text.trim().replace(/[\s_,]/g, "").toLowerCase();
  const neg = s.startsWith("-");
  if (neg) s = s.slice(1);
  s = s.replace(prefixes[base] ?? /^$/, "");
  if (!s) throw new Error("radix");
  const b = BigInt(base);
  let v = 0n;
  for (const c of s) {
    const d = parseInt(c, 36);
    if (Number.isNaN(d) || d >= base) throw new Error("radix");
    v = v * b + BigInt(d);
  }
  return neg ? -v : v;
}

// ---------- 文本 ----------

export const caseModes = ["upper", "lower", "title", "sentence", "camel", "pascal", "snake", "kebab", "constant", "invert"] as const;
export type CaseMode = (typeof caseModes)[number];

const capWord = (w: string) => w.charAt(0).toLocaleUpperCase() + w.slice(1).toLocaleLowerCase();

/** 按空白、下划线、连字符和驼峰边界拆成词，供标识符风格转换。 */
function identWords(text: string): string[] {
  return text
    .replace(/([a-z\d])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2")
    .replace(/[_\-./\\]+/g, " ")
    .split(/\s+/)
    .filter(Boolean);
}

/** 保留原来的换行符，逐行变换。 */
export function mapLines(text: string, fn: (line: string) => string): string {
  return text.split(/(\r?\n)/).map((part, i) => (i % 2 === 0 ? fn(part) : part)).join("");
}

function convertIdent(line: string, mode: CaseMode): string {
  const words = identWords(line);
  if (!words.length) return line;
  switch (mode) {
    case "camel":
      return words.map((w, i) => (i === 0 ? w.toLocaleLowerCase() : capWord(w))).join("");
    case "pascal":
      return words.map(capWord).join("");
    case "snake":
      return words.map((w) => w.toLocaleLowerCase()).join("_");
    case "kebab":
      return words.map((w) => w.toLocaleLowerCase()).join("-");
    case "constant":
      return words.map((w) => w.toLocaleUpperCase()).join("_");
    default:
      return line;
  }
}

export function convertCase(text: string, mode: CaseMode): string {
  switch (mode) {
    case "upper":
      return text.toLocaleUpperCase();
    case "lower":
      return text.toLocaleLowerCase();
    case "title":
      return text.replace(/\S+/g, (w) => capWord(w));
    case "sentence":
      return text.toLocaleLowerCase().replace(/(^|[.!?。！？]\s*)(\p{L})/gu, (_, p: string, c: string) => p + c.toLocaleUpperCase());
    case "invert":
      return [...text]
        .map((c) => {
          const u = c.toLocaleUpperCase();
          const l = c.toLocaleLowerCase();
          return c === u && c !== l ? l : u;
        })
        .join("");
    default:
      return mapLines(text, (line) => convertIdent(line, mode));
  }
}

/** 把 `\n` `\r` `\t` `\\` 换成对应字符，其余反斜杠原样保留。 */
export function unescapeText(s: string): string {
  return s.replace(/\\([nrt\\])/g, (_, c: string) => ({ n: "\n", r: "\r", t: "\t", "\\": "\\" })[c]!);
}

export const splitSeps = ["newline", "comma", "space", "tab", "custom"] as const;
export type SplitSep = (typeof splitSeps)[number];
export const joinSeps = ["newline", "comma", "space", "tab", "custom"] as const;
export type JoinSep = (typeof joinSeps)[number];

export function resolveSep(kind: SplitSep | JoinSep, custom: string, escapes: boolean): string {
  if (kind === "newline") return "\n";
  if (kind === "comma") return ",";
  if (kind === "space") return " ";
  if (kind === "tab") return "\t";
  return escapes ? unescapeText(custom) : custom;
}

export function splitParts(
  text: string,
  from: string,
  opts: { trim?: boolean; dropEmpty?: boolean; regex?: boolean } = {},
): string[] {
  if (!from) throw new Error("empty");
  let parts: string[];
  if (opts.regex) parts = text.split(new RegExp(from, "u"));
  else if (from === "\n") parts = text.split(/\r?\n/);
  else if (from === " ") parts = text.split(/\s+/);
  else parts = text.split(from);
  if (opts.trim) parts = parts.map((p) => p.trim());
  if (opts.dropEmpty) parts = parts.filter(Boolean);
  return parts;
}

export function splitJoin(
  text: string,
  from: string,
  to: string,
  opts: { trim?: boolean; dropEmpty?: boolean; regex?: boolean } = {},
): { output: string; count: number } {
  const parts = splitParts(text, from, opts);
  return { output: parts.join(to), count: parts.length };
}

/** 按分隔符拆开后写成 JSON 字符串数组，引号和特殊字符由 JSON.stringify 转义。 */
export function toJsonArray(
  text: string,
  from: string,
  opts: { trim?: boolean; dropEmpty?: boolean; regex?: boolean; pretty?: boolean } = {},
): { output: string; count: number } {
  const parts = splitParts(text, from, opts);
  return { output: opts.pretty ? JSON.stringify(parts, null, 2) : JSON.stringify(parts), count: parts.length };
}

/** 按分隔符拆开后写成 SQL 字符串列表，每项用单引号，内部单引号写成两个。 */
export function toSqlIn(
  text: string,
  from: string,
  opts: { trim?: boolean; dropEmpty?: boolean; regex?: boolean } = {},
): { output: string; count: number } {
  const parts = splitParts(text, from, opts);
  return { output: parts.map((p) => `'${p.replaceAll("'", "''")}'`).join(","), count: parts.length };
}

export interface ReplaceOpts {
  regex?: boolean;
  ignoreCase?: boolean;
  all?: boolean;
  escapes?: boolean;
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** 查找为空时原样返回。非正则时替换内容按字面写入，`$` 不会被当成捕获组。 */
export function replaceText(text: string, find: string, replacement: string, opts: ReplaceOpts = {}): { output: string; count: number } {
  if (!find) return { output: text, count: 0 };
  const needle = opts.escapes ? unescapeText(find) : find;
  const repl = opts.escapes ? unescapeText(replacement) : replacement;
  if (!needle) return { output: text, count: 0 };

  if (opts.regex || opts.ignoreCase) {
    const source = opts.regex ? needle : escapeRegExp(needle);
    const flags = `${opts.all === false ? "" : "g"}${opts.ignoreCase ? "i" : ""}u`;
    const re = new RegExp(source, flags);
    const count = [...text.matchAll(new RegExp(source, flags.includes("g") ? flags : `${flags}g`))].length;
    const output = opts.regex ? text.replace(re, repl) : text.replace(re, repl.replace(/\$/g, "$$$$"));
    return { output, count: opts.all === false ? Math.min(count, 1) : count };
  }

  if (opts.all === false) {
    const i = text.indexOf(needle);
    return i < 0 ? { output: text, count: 0 } : { output: text.slice(0, i) + repl + text.slice(i + needle.length), count: 1 };
  }
  const parts = text.split(needle);
  return { output: parts.join(repl), count: parts.length - 1 };
}

export const lineOps = ["sortAsc", "sortDesc", "unique", "reverse", "dropEmpty", "number"] as const;
export type LineOp = (typeof lineOps)[number];

function splitKeepNl(text: string): { lines: string[]; nl: string; trailing: boolean } {
  const nl = text.includes("\r\n") ? "\r\n" : "\n";
  const trailing = /(?:\r?\n)$/.test(text);
  const lines = text.split(/\r?\n/);
  if (trailing) lines.pop();
  return { lines, nl, trailing };
}

export function processLines(text: string, op: LineOp): string {
  const { lines, nl, trailing } = splitKeepNl(text);
  let next = lines;
  switch (op) {
    case "sortAsc":
      next = [...lines].sort((a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" }));
      break;
    case "sortDesc":
      next = [...lines].sort((a, b) => b.localeCompare(a, undefined, { numeric: true, sensitivity: "base" }));
      break;
    case "unique": {
      const seen = new Set<string>();
      next = lines.filter((l) => (seen.has(l) ? false : (seen.add(l), true)));
      break;
    }
    case "reverse":
      next = [...lines].reverse();
      break;
    case "dropEmpty":
      next = lines.filter((l) => l.trim() !== "");
      break;
    case "number":
      next = lines.map((l, i) => `${i + 1}\t${l}`);
      break;
  }
  return next.join(nl) + (trailing && next.length ? nl : "");
}

export const spaceOps = ["trim", "trimLines", "collapse", "removeAll", "dropBlank"] as const;
export type SpaceOp = (typeof spaceOps)[number];

export function processSpace(text: string, op: SpaceOp): string {
  switch (op) {
    case "trim":
      return text.trim();
    case "trimLines":
      return mapLines(text, (l) => l.trim());
    case "collapse":
      return mapLines(text, (l) => l.replace(/[ \t]+/g, " ").replace(/^ +| +$/g, ""));
    case "removeAll":
      return text.replace(/\s+/g, "");
    case "dropBlank":
      return processLines(text, "dropEmpty");
  }
}

export function textStats(text: string): { chars: number; lines: number; words: number } {
  const trimmed = text.trim();
  return {
    chars: charCount(text),
    lines: text ? splitKeepNl(text).lines.length : 0,
    words: trimmed ? trimmed.split(/\s+/).length : 0,
  };
}
