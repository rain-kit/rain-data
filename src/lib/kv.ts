/** Redis：键值数据库的接口和字节处理，见 src-tauri/src/commands/kv.rs。 */
import { Channel, invoke } from "@tauri-apps/api/core";
import type { ApiErrorBody } from "./types";

/** 二进制安全的字节串：是 UTF-8 时为字符串，否则为十六进制。回传给后端时原样传，不能用显示文本代替。 */
export type Bytes = string | { hex: string };
/** 值的开头部分：完整的 UTF-8 为字符串；截断或二进制时带上完整长度。 */
export type KvBlob = string | { text: string; len: number } | { hex: string; len: number };

/** 对象树和键标签认识的类型，其他（模块类型）只能在命令行操作。 */
export const KEY_TYPES = ["string", "hash", "list", "set", "zset", "stream"] as const;
export type KeyType = (typeof KEY_TYPES)[number];
export const isKeyType = (t: string): t is KeyType => (KEY_TYPES as readonly string[]).includes(t);

export interface KeyEntry {
  key: Bytes;
  type: string;
}

export interface ScanPage {
  /** "0" 时已扫描完。 */
  cursor: string;
  keys: KeyEntry[];
}

export interface KeyInfo {
  type: string;
  /** 剩余的过期时间（毫秒），-1 表示不过期。 */
  ttl: number;
  len: number | null;
  encoding: string | null;
  memory: number | null;
}

export interface Members<T> {
  /** SCAN 类的游标，"0" 时已读完；按下标或分数读取时为 null。 */
  cursor: string | null;
  items: T[];
}

export interface FieldValue {
  field: Bytes;
  value: KvBlob;
}

export interface ScoredMember {
  member: Bytes;
  score: string;
}

export interface StreamEntry {
  id: string;
  fields: FieldValue[];
}

export interface StreamGroup {
  name: string;
  consumers: number;
  /** 已投递但还没有确认的消息数。 */
  pending: number;
  lastDeliveredId: string;
  /** 还没有投递给这个组的条目数，7.0 以上才有。 */
  lag: number | null;
}

export interface StreamConsumer {
  name: string;
  pending: number;
  idleMs: number;
}

export interface PendingEntry {
  id: string;
  consumer: string;
  idleMs: number;
  deliveries: number;
}

export interface KvDb {
  db: number;
  keys: number;
}

export interface Expect {
  prefix: Bytes;
  len: number;
}

export type KvOp =
  | { op: "set"; value: Bytes }
  | { op: "hSet"; field: Bytes; value: Bytes }
  | { op: "hDel"; field: Bytes }
  | { op: "lSet"; index: number; value: Bytes; expect: Expect }
  | { op: "lDel"; index: number; expect: Expect }
  | { op: "push"; value: Bytes; head: boolean }
  | { op: "sAdd"; member: Bytes }
  | { op: "sRem"; member: Bytes }
  | { op: "zAdd"; member: Bytes; score: string }
  | { op: "zRem"; member: Bytes }
  | { op: "xAdd"; id: string; fields: [Bytes, Bytes][] }
  | { op: "xDel"; id: string };

export type NewValue =
  | { type: "string"; value: Bytes }
  | { type: "hash"; field: Bytes; value: Bytes }
  | { type: "list"; value: Bytes }
  | { type: "set"; member: Bytes }
  | { type: "zset"; member: Bytes; score: string }
  | { type: "stream"; id: string; fields: [Bytes, Bytes][] };

export type ZsetQuery =
  | { by: "rank"; start: number; stop: number; rev: boolean }
  | { by: "score"; min: string; max: string; rev: boolean; offset: number; count: number }
  | { by: "scan"; cursor: string; pattern: string; count: number };

export type Codec = "auto" | "gzip" | "zlib" | "msgpack" | "protobuf";

/** 解码结果：steps 是依次用到的解码方式，最后一步是 hex 时 text 是十六进制，json 时 text 是原样的 JSON。 */
export interface Decoded {
  steps: string[];
  text: string;
  /** 解码后的字节数。 */
  len: number;
  /** 文本太长，只返回了开头。 */
  truncated: boolean;
}

export type MemberRef = { kind: "value" } | { kind: "field"; field: Bytes } | { kind: "index"; index: number };

/** 命令返回的 RESP 值。元素超过上限时 items 比 total 少。 */
export type Resp =
  | { type: "nil" }
  | { type: "int"; value: string }
  | { type: "bulk"; value: KvBlob }
  | { type: "status"; value: string }
  | { type: "error"; value: string }
  | { type: "array"; items: Resp[]; total: number }
  | { type: "set"; items: Resp[]; total: number }
  | { type: "map"; entries: [Resp, Resp][]; total: number }
  | { type: "double"; value: string }
  | { type: "bool"; value: boolean }
  | { type: "verbatim"; format: string; value: string }
  | { type: "bigNumber"; value: string }
  | { type: "push"; kind: string; items: Resp[]; total: number };

export interface ExecResult {
  value: Resp;
  elapsedMs: number;
  /** 执行后所在的数据库。 */
  db: number;
  /** 执行后是否在事务中（MULTI 之后还没有 EXEC / DISCARD）。 */
  multi: boolean;
}

/** 补全用的命令说明。 */
export interface CommandDoc {
  /** 大写，子命令用空格隔开（`CLIENT KILL`）。 */
  name: string;
  /** 参数写法，不含命令名。 */
  syntax: string;
  /** 服务器提供的说明（英文），内置列表为空。 */
  summary: string;
  group: string;
  since: string;
  /** 哪些参数是键名。 */
  keys: "none" | "first" | "all";
  deprecated: boolean;
}

export interface CmdRange {
  start: number;
  end: number;
  /** 引号不配对。 */
  invalid: boolean;
  danger: boolean;
  write: boolean;
  name: string;
}

export interface ScanReq {
  cursor: string;
  pattern: string;
  type?: string | null;
  count: number;
  target: number;
}

export type BatchAction = { kind: "count" } | { kind: "delete" } | { kind: "expire"; ttl: number | null };

export interface BatchReq {
  pattern: string;
  type: string | null;
  action: BatchAction;
}

export interface BatchProgress {
  /** 扫描到的匹配键数，SCAN 可能重复返回少量键，是估计值。 */
  matched: number;
  /** 实际删除或改了过期时间的键数。 */
  affected: number;
}

export interface BatchResult extends BatchProgress {
  /** 统计时返回的前若干个键。 */
  sample: Bytes[];
  stopped: boolean;
}

export const kvApi = {
  keyspace: (id: string) => invoke<KvDb[]>("kv_keyspace", { id }),
  scan: (id: string, db: number, req: ScanReq) => invoke<ScanPage>("kv_scan", { id, db, req }),
  keyInfo: (id: string, db: number, key: Bytes) => invoke<KeyInfo>("kv_key_info", { id, db, key }),
  string: (id: string, db: number, key: Bytes) => invoke<KvBlob>("kv_string", { id, db, key }),
  hash: (id: string, db: number, key: Bytes, cursor: string, pattern: string, count: number) =>
    invoke<Members<FieldValue>>("kv_hash", { id, db, key, cursor, pattern, count }),
  list: (id: string, db: number, key: Bytes, start: number, stop: number) => invoke<KvBlob[]>("kv_list", { id, db, key, start, stop }),
  set: (id: string, db: number, key: Bytes, cursor: string, pattern: string, count: number) =>
    invoke<Members<Bytes>>("kv_set", { id, db, key, cursor, pattern, count }),
  zset: (id: string, db: number, key: Bytes, query: ZsetQuery) => invoke<Members<ScoredMember>>("kv_zset", { id, db, key, query }),
  stream: (id: string, db: number, key: Bytes, start: string, end: string, rev: boolean, count: number) =>
    invoke<StreamEntry[]>("kv_stream", { id, db, key, start, end, rev, count }),
  streamGroups: (id: string, db: number, key: Bytes) => invoke<StreamGroup[]>("kv_stream_groups", { id, db, key }),
  streamConsumers: (id: string, db: number, key: Bytes, group: string) => invoke<StreamConsumer[]>("kv_stream_consumers", { id, db, key, group }),
  streamPending: (id: string, db: number, key: Bytes, group: string, count: number) =>
    invoke<PendingEntry[]>("kv_stream_pending", { id, db, key, group, count }),
  /** 修剪 stream，返回删掉的条目数；minid 为假时按 MAXLEN 保留最新的 threshold 条。 */
  streamTrim: (id: string, db: number, key: Bytes, minid: boolean, threshold: string, approx: boolean) =>
    invoke<number>("kv_stream_trim", { id, db, key, minid, threshold, approx }),
  /** 解码值（解压、MessagePack、Protobuf），在本机执行，不访问服务器。 */
  decode: (data: Bytes, codec: Codec) => invoke<Decoded>("kv_decode", { data, codec }),
  /** 值的完整内容。 */
  memberValue: (id: string, db: number, key: Bytes, member: MemberRef) => invoke<Bytes>("kv_member_value", { id, db, key, member }),
  remove: (id: string, db: number, keys: Bytes[]) => invoke<number>("kv_delete", { id, db, keys }),
  rename: (id: string, db: number, key: Bytes, to: Bytes, overwrite: boolean) => invoke<void>("kv_rename", { id, db, key, to, overwrite }),
  /** 复制到 toDb 号数据库的 to，目标已存在且 replace 为假时报 kvKeyExists。 */
  copy: (id: string, db: number, key: Bytes, toDb: number, to: Bytes, replace: boolean) =>
    invoke<void>("kv_copy", { id, db, key, toDb, to, replace }),
  move: (id: string, db: number, key: Bytes, toDb: number) => invoke<void>("kv_move", { id, db, key, toDb }),
  /** ttl 是毫秒，null 时移除过期时间。 */
  expire: (id: string, db: number, key: Bytes, ttl: number | null) => invoke<void>("kv_expire", { id, db, key, ttl }),
  create: (id: string, db: number, key: Bytes, value: NewValue, ttl: number | null) => invoke<void>("kv_create", { id, db, key, value, ttl }),
  apply: (id: string, db: number, key: Bytes, ops: KvOp[]) => invoke<void>("kv_apply", { id, db, key, ops }),
  /** 提交 ops 时会执行的命令，每条一行。 */
  preview: (id: string, db: number, key: Bytes, ops: KvOp[]) => invoke<string[]>("kv_preview", { id, db, key, ops }),
  /** 按模式批量处理键，task 由 transferApi.newTask 生成，用 transferApi.cancel 停止。 */
  batch: (task: string, id: string, db: number, req: BatchReq, onProgress: (p: BatchProgress) => void) => {
    const channel = new Channel<BatchProgress>();
    channel.onmessage = onProgress;
    return invoke<BatchResult>("kv_batch", { task, id, db, req, channel });
  },
  /** 大键分析，task 由 transferApi.newTask 生成，用 transferApi.cancel 停止（返回已统计的部分）。 */
  analyze: (task: string, id: string, db: number, req: AnalyzeReq, onProgress: (p: AnalyzeProgress) => void) => {
    const channel = new Channel<AnalyzeProgress>();
    channel.onmessage = onProgress;
    return invoke<AnalyzeResult>("kv_analyze", { task, id, db, req, channel });
  },
  /** 清空数据库，db 为 null 时清空全部数据库。 */
  flush: (id: string, db: number | null) => invoke<void>("kv_flush", { id, db }),
  /** 保存到文件，返回路径，取消时返回 null。 */
  saveValue: (id: string, db: number, key: Bytes, member: MemberRef, name: string) =>
    invoke<string | null>("kv_value_save", { id, db, key, member, name }),
  loadString: (id: string, db: number, key: Bytes, path: string) => invoke<void>("kv_string_load", { id, db, key, path }),
  split: (text: string) => invoke<CmdRange[]>("kv_split", { text }),
  tabOpen: (connId: string, db: number | null) => invoke<{ id: string; db: number }>("kv_tab_open", { connId, db }),
  tabUse: (id: string, db: number) => invoke<void>("kv_tab_use", { id, db }),
  tabClose: (id: string) => invoke<void>("kv_tab_close", { id }),
  exec: (id: string, text: string) => invoke<ExecResult>("kv_exec", { id, text }),
  /** 在命令行标签的连接上执行 Lua 脚本（只读连接在 Redis 7 以上用 EVAL_RO），用 cancel 停止。 */
  eval: (id: string, script: string, keys: Bytes[], args: Bytes[]) => invoke<ExecResult>("kv_eval", { id, script, keys, args }),
  cancel: (id: string) => invoke<void>("kv_cancel", { id }),
  /** 命令行标签是否在事务中，执行中时返回 null。 */
  tabMulti: (id: string) => invoke<boolean | null>("kv_tab_multi", { id }),
  /** 连接 id 的命令说明（补全用）。 */
  commandDocs: (id: string) => invoke<CommandDoc[]>("kv_command_docs", { id }),
  /** 发布消息，返回收到的客户端数。 */
  publish: (id: string, channel: Bytes, message: Bytes) => invoke<number>("kv_publish", { id, channel, message }),
  /** 监控面板的一次采样。 */
  metrics: (id: string) => invoke<Metrics>("kv_metrics", { id }),
  /** ACL 用户（Redis 6 以上）。 */
  aclUsers: (id: string) => invoke<AclUsers>("kv_acl_users", { id }),
  /** 保存 ACL 用户时要执行的命令（新密码显示成星号）；original 是改名前的名称，新建时为空。 */
  aclPreview: (id: string, original: string, user: AclEdit) => invoke<string[]>("kv_acl_preview", { id, original, user }),
  aclSave: (id: string, original: string, user: AclEdit, persist: boolean) => invoke<void>("kv_acl_save", { id, original, user, persist }),
  aclDrop: (id: string, name: string, persist: boolean) => invoke<void>("kv_acl_drop", { id, name, persist }),
  /** 有订阅者的频道和订阅数。 */
  channels: (id: string, pattern: string) => invoke<[Bytes, number][]>("kv_channels", { id, pattern }),
  /** 开始订阅，返回订阅的 ID，用 watchStop 结束。 */
  subscribe: (id: string, channels: Bytes[], patterns: Bytes[], onEvent: (e: WatchEvent) => void) => {
    const channel = new Channel<WatchEvent>();
    channel.onmessage = onEvent;
    return invoke<string>("kv_subscribe", { id, channels, patterns, channel });
  },
  /** 增加（add 为真）或取消订阅。 */
  watchUpdate: (watch: string, channels: Bytes[], patterns: Bytes[], add: boolean) => invoke<void>("kv_watch_update", { watch, channels, patterns, add }),
  /** 开始 MONITOR，返回 ID，用 watchStop 结束。 */
  monitor: (id: string, onEvent: (e: WatchEvent) => void) => {
    const channel = new Channel<WatchEvent>();
    channel.onmessage = onEvent;
    return invoke<string>("kv_monitor", { id, channel });
  },
  watchStop: (watch: string) => invoke<void>("kv_watch_stop", { watch }),
};

/** 监控面板的一次采样（INFO），Cluster 下是各主节点的合计；commands 往后是累计值。 */
export interface Metrics {
  /** 运行的秒数，变小说明重启过。 */
  uptime: number;
  usedMemory: number;
  usedMemoryRss: number;
  /** 0 表示不限制。 */
  maxmemory: number;
  clients: number;
  blockedClients: number;
  opsPerSec: number;
  commands: number;
  hits: number;
  misses: number;
  netIn: number;
  netOut: number;
  expired: number;
  evicted: number;
  /** 用掉的 CPU 秒数。 */
  cpu: number;
  /** [数据库编号, 键数]。 */
  keys: [number, number][];
}

export interface AnalyzeReq {
  pattern: string;
  /** 每个排行保留的键数。 */
  top: number;
  /** 每批之间暂停的毫秒数。 */
  pauseMs: number;
}

export interface AnalyzeProgress {
  scanned: number;
  /** 开始时数据库的键数。 */
  total: number;
  memory: number;
}

export interface KeySize {
  key: Bytes;
  type: string;
  /** MEMORY USAGE 的字节数，没有权限时为 null。 */
  memory: number | null;
  /** 元素个数，字符串是字节数。 */
  len: number | null;
}

export interface TypeStats {
  type: string;
  keys: number;
  memory: number;
  len: number;
}

export interface AnalyzeResult extends AnalyzeProgress {
  /** 按内存从大到小。 */
  types: TypeStats[];
  biggest: KeySize[];
  /** 元素最多的键（不含字符串）。 */
  longest: KeySize[];
  stopped: boolean;
  elapsedMs: number;
}

/** `ACL LIST` 的一个用户，规则按用途分开。 */
export interface AclUser {
  name: string;
  enabled: boolean;
  nopass: boolean;
  /** 设置的密码个数。 */
  passwords: number;
  /** 密码的 SHA-256 摘要，编辑时原样保留。 */
  hashes: string[];
  keys: string[];
  channels: string[];
  /** 命令规则，按顺序生效。 */
  commands: string[];
  /** Redis 7 的选择器，每个是一组规则。 */
  selectors: string[];
  flags: string[];
  /** 用户名后面的完整规则。 */
  rules: string;
}

export interface AclUsers {
  users: AclUser[];
  /** 这个连接登录的用户。 */
  current: string;
}

/** 编辑后的 ACL 用户，保存时按这个状态整个重建。 */
export interface AclEdit {
  name: string;
  enabled: boolean;
  nopass: boolean;
  /** 保留的已有密码（SHA-256 摘要）。 */
  hashes: string[];
  /** 新加的密码（明文）。 */
  passwords: string[];
  keys: string[];
  channels: string[];
  commands: string[];
  /** 每个选择器括号里的规则。 */
  selectors: string[];
  flags: string[];
}

/** 订阅收到的消息。 */
export interface PubMessage {
  /** Unix 毫秒。 */
  at: number;
  channel: Bytes;
  /** 按模式订阅收到时是匹配的模式。 */
  pattern?: Bytes;
  payload: KvBlob;
}

/** MONITOR 的一行。 */
export interface MonitorLine {
  /** 服务器执行的时间（Unix 毫秒）。 */
  at: number;
  db: string;
  /** 客户端地址，Lua 脚本里执行的是 lua。 */
  client: string;
  /** 命令名（大写）。 */
  name: string;
  /** 命令和参数，按服务器的写法加引号。 */
  command: string;
}

/** 订阅和 MONITOR 推送的事件；dropped 是来不及推送而丢弃的条数。 */
export type WatchEvent =
  | { kind: "messages"; items: PubMessage[]; dropped: number }
  | { kind: "monitor"; items: MonitorLine[]; dropped: number }
  | { kind: "closed"; error: ApiErrorBody | null };

// ---------- 字节 ----------

const decoder = new TextDecoder("utf-8", { fatal: true });
const encoder = new TextEncoder();

export const hexOf = (u: Uint8Array) => Array.from(u, (b) => b.toString(16).padStart(2, "0")).join("");

export function parseHex(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length >> 1);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.substr(i * 2, 2), 16);
  return out;
}

/** 原始字节 → Bytes：是 UTF-8 时为字符串。 */
export function toBytes(u: Uint8Array): Bytes {
  try {
    return decoder.decode(u);
  } catch {
    return { hex: hexOf(u) };
  }
}

export const bytesOf = (b: Bytes): Uint8Array => (typeof b === "string" ? encoder.encode(b) : parseHex(b.hex));

/** 用作 Map 的键：同样的字节得到同样的字符串。 */
export const bytesId = (b: Bytes) => (typeof b === "string" ? `s${b}` : `h${b.hex}`);

export const bytesEq = (a: Bytes, b: Bytes) => bytesId(a) === bytesId(b);

export const isBinary = (b: Bytes): b is { hex: string } => typeof b !== "string";

/** 显示用的文本：不是 UTF-8 时可打印的 ASCII 原样显示，其他字节显示为 \xHH。 */
export function bytesLabel(b: Bytes): string {
  if (typeof b === "string") return b;
  let s = "";
  for (const c of parseHex(b.hex)) s += c >= 0x20 && c < 0x7f && c !== 0x5c ? String.fromCharCode(c) : `\\x${c.toString(16).padStart(2, "0")}`;
  return s;
}

/** bytesLabel 的反向：把 \xHH 换回字节，用于编辑不是 UTF-8 的键名。 */
export function labelToBytes(s: string): Bytes {
  const parts: number[] = [];
  for (let i = 0; i < s.length; ) {
    const m = /^\\x([0-9a-fA-F]{2})/.exec(s.slice(i, i + 4));
    if (m) {
      parts.push(parseInt(m[1], 16));
      i += 4;
      continue;
    }
    const cp = s.codePointAt(i)!;
    const ch = String.fromCodePoint(cp);
    parts.push(...encoder.encode(ch));
    i += ch.length;
  }
  return toBytes(Uint8Array.from(parts));
}

/** 命令行里的一个参数：需要时加双引号并转义，规则与 redis-cli 一致。 */
export function quoteArg(b: Bytes): string {
  if (typeof b === "string" && b && /^[^\s"'\\]+$/.test(b) && !/[\x00-\x1f\x7f]/.test(b)) return b;
  if (typeof b === "string") {
    const esc = b.replace(/[\\"\n\r\t\x00-\x1f\x7f]/g, (c) => {
      const named: Record<string, string> = { "\\": "\\\\", '"': '\\"', "\n": "\\n", "\r": "\\r", "\t": "\\t" };
      return named[c] ?? `\\x${c.charCodeAt(0).toString(16).padStart(2, "0")}`;
    });
    return `"${esc}"`;
  }
  let s = "";
  for (const c of parseHex(b.hex)) {
    s += c >= 0x20 && c < 0x7f && c !== 0x22 && c !== 0x5c ? String.fromCharCode(c) : `\\x${c.toString(16).padStart(2, "0")}`;
  }
  return `"${s}"`;
}

/** 在命令行里查看这个键的命令。 */
export function keyCommand(type: string, key: Bytes): string {
  const k = quoteArg(key);
  switch (type) {
    case "string":
      return `GET ${k}`;
    case "hash":
      return `HSCAN ${k} 0 COUNT 100`;
    case "list":
      return `LRANGE ${k} 0 99`;
    case "set":
      return `SSCAN ${k} 0 COUNT 100`;
    case "zset":
      return `ZRANGE ${k} 0 99 WITHSCORES`;
    case "stream":
      return `XRANGE ${k} - + COUNT 100`;
    default:
      return `TYPE ${k}`;
  }
}

/** 值的完整长度（字节）。 */
export const blobLen = (v: KvBlob) => (typeof v === "string" ? encoder.encode(v).length : v.len);

/** 值只读取了开头部分。 */
export const blobTruncated = (v: KvBlob) => typeof v !== "string" && ("text" in v ? encoder.encode(v.text).length : v.hex.length / 2) < v.len;

export const blobBinary = (v: KvBlob) => typeof v !== "string" && "hex" in v;

/** 读到的开头部分（截断的 UTF-8 文本按读到的字节）。 */
export const blobBytes = (v: KvBlob): Bytes => (typeof v === "string" ? v : "text" in v ? v.text : { hex: v.hex });

/** 显示用的文本。 */
export const blobLabel = (v: KvBlob) => bytesLabel(blobBytes(v));

/** 确认 list 元素没有变化用。 */
export const expectOf = (v: KvBlob): Expect => ({ prefix: blobBytes(v), len: blobLen(v) });

/** 键名按分隔符分组时的各段。 */
export const keySegments = (key: Bytes, sep: string) => (sep ? bytesLabel(key).split(sep) : [bytesLabel(key)]);

// ---------- 显示格式 ----------

export type ValueFormat = "text" | "json" | "hex" | "base64";

export function base64Of(u: Uint8Array): string {
  let s = "";
  for (let i = 0; i < u.length; i += 0x8000) s += String.fromCharCode(...u.subarray(i, i + 0x8000));
  return btoa(s);
}

/** 解析 Base64（忽略空白），格式不对时返回 null。 */
export function parseBase64(text: string): Uint8Array | null {
  try {
    return Uint8Array.from(atob(text.replace(/\s+/g, "")), (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

/** 按格式显示的一行文本；JSON 不适合单行显示，按文本显示。 */
export function showBytes(b: Bytes, fmt: ValueFormat): string {
  if (fmt === "hex") return typeof b === "string" ? hexOf(encoder.encode(b)) : b.hex;
  if (fmt === "base64") return base64Of(bytesOf(b));
  return bytesLabel(b);
}

/** 记住显示格式用的前缀：到最后一个分隔符为止，没有分隔符时是整个键名。 */
export function keyPrefix(key: Bytes, sep: string): string {
  const s = bytesLabel(key);
  const i = sep ? s.lastIndexOf(sep) : -1;
  return i < 0 ? s : s.slice(0, i + sep.length);
}

const FORMAT_STORE = "kv.formats";
/** 最多记住的前缀数，最近用过的在前。 */
const FORMAT_MAX = 500;

function savedFormats(): [string, ValueFormat][] {
  try {
    const v = JSON.parse(localStorage.getItem(FORMAT_STORE) ?? "[]") as unknown;
    return Array.isArray(v) ? (v as [string, ValueFormat][]) : [];
  } catch {
    return [];
  }
}

/** 这个连接下这个前缀上次选择的格式。 */
export const savedFormat = (connId: string, prefix: string): ValueFormat | undefined => savedFormats().find(([k]) => k === `${connId}\n${prefix}`)?.[1];

export function saveFormat(connId: string, prefix: string, fmt: ValueFormat) {
  const id = `${connId}\n${prefix}`;
  const list: [string, ValueFormat][] = [[id, fmt], ...savedFormats().filter(([k]) => k !== id)];
  localStorage.setItem(FORMAT_STORE, JSON.stringify(list.slice(0, FORMAT_MAX)));
}
