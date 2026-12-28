import type { Cell, Connection, DbKind, ProxySettings, SshHost } from "./types";

export const isMac = navigator.userAgent.includes("Mac");
export const isWindows = navigator.userAgent.includes("Windows");
export const isLinux = !isMac && !isWindows && navigator.userAgent.includes("Linux");
/** 快捷键里的 Ctrl / ⌘。 */
export const MOD = isMac ? "⌘" : "Ctrl";

export const KIND_LABEL: Record<DbKind, string> = {
  mysql: "MySQL",
  postgres: "PostgreSQL",
  sqlite: "SQLite",
  oracle: "Oracle",
  dameng: "达梦 DM8",
  mssql: "SQL Server",
  clickhouse: "ClickHouse",
  redis: "Redis",
  elasticsearch: "Elasticsearch",
  opensearch: "OpenSearch",
};
export const KINDS: DbKind[] = ["mysql", "postgres", "sqlite", "oracle", "dameng", "mssql", "clickhouse", "redis", "elasticsearch", "opensearch"];

/** 与后端 core/db/mod.rs 的 default_port 一致。 */
export const DEFAULT_PORT: Record<DbKind, number> = {
  mysql: 3306,
  postgres: 5432,
  sqlite: 0,
  oracle: 1521,
  dameng: 5236,
  mssql: 1433,
  clickhouse: 8123,
  redis: 6379,
  elasticsearch: 9200,
  opensearch: 9200,
};
export const DEFAULT_USER: Record<DbKind, string> = {
  mysql: "root",
  postgres: "postgres",
  sqlite: "",
  oracle: "",
  dameng: "SYSDBA",
  mssql: "sa",
  clickhouse: "default",
  redis: "",
  elasticsearch: "",
  opensearch: "admin",
};
/** 打开 SSL 后默认端口不同的数据库，与后端 DbKind::tls_port 一致。 */
export const TLS_PORT: Partial<Record<DbKind, number>> = { clickhouse: 8443 };
/** 没有填端口时实际使用的端口。 */
export const defaultPort = (c: Pick<Connection, "kind" | "ssl">) => (c.ssl && c.ssl.mode !== "disable" ? TLS_PORT[c.kind] : undefined) ?? DEFAULT_PORT[c.kind];
/** 与后端 model.rs 一致。 */
export const DEFAULT_CONNECT_TIMEOUT = 10;
export const MAX_CONNECT_TIMEOUT = 300;
export const MAX_KEEPALIVE = 3600;

/** 连接标记颜色，值保存在 connections.json 的 color 字段。 */
export const CONN_COLORS = {
  red: "bg-red-500",
  orange: "bg-orange-500",
  yellow: "bg-yellow-400",
  green: "bg-emerald-500",
  cyan: "bg-cyan-500",
  blue: "bg-blue-500",
  purple: "bg-violet-500",
  pink: "bg-pink-500",
} as const;

export type ConnColor = keyof typeof CONN_COLORS;

export const colorClass = (c?: string) => (c && c in CONN_COLORS ? CONN_COLORS[c as ConnColor] : undefined);

export function hostPort(host: string, port: number) {
  return host.includes(":") ? `[${host}]:${port}` : `${host}:${port}`;
}

/** 设置里的默认代理：SOCKS5 127.0.0.1:1080；没有配置时为 undefined。 */
export const proxyLabel = (p?: ProxySettings) =>
  p && p.kind !== "none" ? `${p.kind === "http" ? "HTTP" : "SOCKS5"} ${hostPort(p.host, p.port)}` : undefined;

/** SSH 主机：用户@主机，端口不是 22 时带上端口。 */
export function sshAddress(h: SshHost): string {
  const host = h.port && h.port !== 22 ? hostPort(h.host, h.port) : h.host;
  return h.user ? `${h.user}@${host}` : host;
}

/** 私钥类型：ED25519、RSA 4096、ECDSA P-256 等。 */
export function keyTypeLabel(k: { algorithm: string; bits?: number }): string {
  const a = k.algorithm;
  if (a === "ssh-ed25519") return "ED25519";
  if (a === "ssh-rsa" || a.startsWith("rsa-")) return k.bits ? `RSA ${k.bits}` : "RSA";
  if (a === "ssh-dss") return "DSA";
  const curve = /^ecdsa-sha2-nistp(\d+)$/.exec(a)?.[1];
  return curve ? `ECDSA P-${curve}` : a;
}

/** 列表中连接名下面的一行：用户@主机，端口不是默认端口时带上端口；SQLite 显示文件名。 */
export function connAddress(c: Connection): string {
  if (c.kind === "sqlite") return c.file ?? "";
  const host = c.port && c.port !== defaultPort(c) ? hostPort(c.host ?? "", c.port) : (c.host ?? "");
  return c.user ? `${c.user}@${host}` : host;
}

/** 1234 → 1.23 s；不到 1 秒显示毫秒。 */
export function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(2)} s`;
  const s = Math.round(ms / 1000);
  return `${Math.floor(s / 60)} min ${s % 60} s`;
}

/** 多行文本框会把 CRLF 换成 LF：原来的内容全部用 CRLF 换行时，把编辑后的内容换回去。 */
export const keepEol = (original: string, edited: string) =>
  original.includes("\r\n") && !/(^|[^\r])\n/.test(original) && !edited.includes("\r") ? edited.replace(/\n/g, "\r\n") : edited;

/** 重新排版 JSON，indent 为 0 时压缩成一行。只改空白，数字和字符串保持原样；不是 JSON 时抛出错误。 */
export function reformatJson(text: string, indent = 2): string {
  JSON.parse(text);
  const out: string[] = [];
  let depth = 0;
  let opened = false;
  const br = () => indent && out.push("\n" + " ".repeat(indent * depth));
  for (const [tok] of text.matchAll(/"[^"\\]*(?:\\.[^"\\]*)*"|[{}[\],:]|[^\s{}[\],:"]+/g)) {
    const close = tok === "}" || tok === "]";
    if (close) depth--;
    if (opened !== close) br();
    opened = tok === "{" || tok === "[";
    if (opened) depth++;
    out.push(tok === ":" && indent ? ": " : tok);
    if (tok === ",") br();
  }
  return out.join("");
}

/** 微秒：850 → 850 µs，1500 → 1.50 ms，更长的同 formatDuration。 */
export function formatMicros(us: number): string {
  if (us < 1000) return `${us} µs`;
  if (us < 1_000_000) return `${(us / 1000).toFixed(2)} ms`;
  return formatDuration(Math.round(us / 1000));
}

/** 延迟（微秒）：850 → <1 ms，12345 → 12 ms，更长的同 formatDuration。 */
export function formatLatency(us: number): string {
  if (us < 1000) return "<1 ms";
  return formatDuration(Math.round(us / 1000));
}

/** 剩余的过期时间：90061000 → 1d 1h 1m 1s，60000 → 1m，省略为 0 的单位；不到 1 秒显示毫秒。 */
export function formatTtl(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  let s = Math.floor(ms / 1000);
  const parts: string[] = [];
  for (const [unit, size] of [["d", 86400], ["h", 3600], ["m", 60]] as const) {
    if (s >= size) parts.push(`${Math.floor(s / size)}${unit}`);
    s %= size;
  }
  if (s || !parts.length) parts.push(`${s}s`);
  return parts.join(" ");
}

/** 1536 → 1.5 KB；字节数原样显示，其余保留一位小数。 */
export function formatBytes(n: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return i === 0 ? `${n} B` : `${n.toFixed(1)} ${units[i]}`;
}

/** 进度：100 / 1000 → 10%，向下取整。 */
export function formatPercent(done: number, total: number): string {
  return `${total > 0 ? Math.floor((done * 100) / total) : 0}%`;
}

const pad2 = (n: number) => String(n).padStart(2, "0");

/** 毫秒时间戳 → 14:03:05（本地时间）。 */
export function formatClock(ms: number): string {
  const d = new Date(ms);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

/** 本地时间写成 SQL 里的日期 2026-11-29、时间 14:03:05 或日期时间 2026-11-29 14:03:05。 */
export function sqlDateText(d: Date, kind: "date" | "datetime" | "time"): string {
  const date = `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  const time = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  return kind === "date" ? date : kind === "time" ? time : `${date} ${time}`;
}

const millis = (ms: number) => String(Math.floor(ms) % 1000).padStart(3, "0");

/** 毫秒时间戳 → 14:03:05.123（本地时间）。 */
export const formatClockMs = (ms: number) => `${formatClock(ms)}.${millis(ms)}`;

/** 毫秒时间戳 → 2026-11-29 14:03:05（本地时间）。 */
export function formatDateTime(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${formatClock(ms)}`;
}

/** 毫秒时间戳 → 2026-11-29 14:03:05.123（本地时间）。 */
export const formatDateTimeMs = (ms: number) => `${formatDateTime(ms)}.${millis(ms)}`;

/** 文件名里的时间：20261129-140305（本地时间）。 */
export function fileStamp(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}${pad2(d.getMonth() + 1)}${pad2(d.getDate())}-${pad2(d.getHours())}${pad2(d.getMinutes())}${pad2(d.getSeconds())}`;
}

/** 按导出的日期写法改写日期部分，与后端 core/export.rs 的 DateFormat 一致：YYYY、YY、MM、M、DD、D，M 和 D 不补零。 */
export function formatDatePattern(pattern: string, y: number, m: number, d: number): string {
  const parts: Record<string, string> = {
    YYYY: String(y).padStart(4, "0"),
    YY: pad2(y % 100),
    MM: pad2(m),
    M: String(m),
    DD: pad2(d),
    D: String(d),
  };
  return pattern.replace(/YYYY|YY|MM|M|DD|D/g, (t) => parts[t]);
}

/** 1234567 → 1,234,567。 */
export const formatNumber = (n: number) => n.toLocaleString("en-US");

/** 表格里显示的文本：null 显示 nullText，二进制显示十六进制预览和长度。 */
export function cellText(v: Cell, nullText: string): string {
  if (v === null) return nullText;
  if (typeof v === "string") return v;
  const more = v.len * 2 > v.hex.length ? "…" : "";
  return `0x${v.hex}${more} (${formatBytes(v.len)})`;
}

/** 复制到剪贴板的文本：null 为空，二进制为十六进制。 */
export function cellCopyText(v: Cell): string {
  if (v === null) return "";
  if (typeof v === "string") return v;
  return `0x${v.hex}`;
}

/** 没加引号的名称按大写存放和查找。 */
export const upperNames = (kind: DbKind | null | undefined) => kind === "oracle" || kind === "dameng";

/** 给标识符加引号，与后端 DbKind::quote_ident 一致。 */
export function quoteIdent(kind: DbKind, name: string): string {
  if (kind === "mysql") return `\`${name.replaceAll("`", "``")}\``;
  if (kind === "clickhouse") return `\`${name.replace(/[\\`]/g, "\\$&")}\``;
  return kind === "mssql" ? `[${name.replaceAll("]", "]]")}]` : `"${name.replaceAll('"', '""')}"`;
}

/** 路径里的文件名（兼容 Windows 和 Unix 分隔符）。 */
export const fileName = (path: string) => path.split(/[\\/]/).pop() ?? path;

/** 表的完整名称，与后端 DbKind::qualified 一致。 */
export function qualified(kind: DbKind, database: string, schema: string, table: string): string {
  const prefix = kind === "mysql" || kind === "clickhouse" ? database : kind === "postgres" || kind === "mssql" ? schema : database === "main" ? "" : database;
  return prefix ? `${quoteIdent(kind, prefix)}.${quoteIdent(kind, table)}` : quoteIdent(kind, table);
}

/** 在表上新建查询时预填的语句。查询标签已经切到表所在的数据库，MySQL 和 ClickHouse 不再带库名，Oracle 和达梦不再带模式名。 */
export function selectSql(kind: DbKind, database: string, schema: string, table: string): string {
  const name = kind === "mysql" || kind === "clickhouse" || upperNames(kind) ? quoteIdent(kind, table) : qualified(kind, database, schema, table);
  if (kind === "mssql") return `SELECT TOP 1 * FROM ${name};`;
  return `SELECT * FROM ${name} ${kind === "oracle" ? "FETCH FIRST 1 ROWS ONLY" : "LIMIT 1"};`;
}
