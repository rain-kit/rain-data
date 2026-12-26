/** 搜索引擎（Elasticsearch、OpenSearch）：接口和共用的处理，见 src-tauri/src/commands/search.rs。 */
import { Channel, invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import type { ApiErrorBody, Cell, Column, Connection, EditValue, SearchFeatures, SearchInfo, SourceOptions } from "./types";
import { isComplete, type FilterNode, type FilterOp, type Join } from "./filter";
import { DEFAULT_PORT, hostPort, reformatJson } from "./format";

export interface IndexInfo {
  name: string;
  /** green、yellow、red，关闭的索引为空。 */
  health: string;
  /** open 或 close。 */
  status: string;
  uuid: string;
  primaries: number;
  replicas: number;
  docs: number | null;
  deleted: number | null;
  size: number | null;
  primarySize: number | null;
  /** 创建时间（毫秒时间戳）。 */
  created: number | null;
  hidden: boolean;
  /** 数据流的后备索引所属的数据流。 */
  dataStream?: string;
}

export interface AliasInfo {
  name: string;
  indices: string[];
  writeIndex: string | null;
  filtered: boolean;
}

export interface DataStreamInfo {
  name: string;
  timestampField: string;
  indices: string[];
  generation: number;
  status: string;
  template: string;
  hidden: boolean;
}

export interface IndexList {
  indices: IndexInfo[];
  aliases: AliasInfo[];
  dataStreams: DataStreamInfo[];
}

export interface SearchField {
  path: string;
  name: string;
  type: string;
  children?: SearchField[];
  /** 多字段（如 title.keyword），不在 _source 里。 */
  multi?: boolean;
  /** 排序用的字段：本身或它的 keyword 子字段，不能排序时没有。 */
  sortField?: string;
  notIndexed?: boolean;
  nested?: string;
  format?: string;
}

export interface SearchMapping {
  indices: string[];
  fields: SearchField[];
  conflicts?: string[];
  sourceDisabled?: boolean;
}

export interface FilterRule {
  field: string;
  type: string;
  op: FilterOp;
  value: string;
  value2?: string;
  nested?: string;
}

/** 条件树的一项，见 src-tauri/src/core/search/query.rs 的 Node；停用和没填完的不发给后端。 */
export type DocFilterNode = ({ kind: "rule"; join: Join } & FilterRule) | { kind: "group"; join: Join; children: DocFilterNode[] };

export interface DocFilter {
  /** AND 比 OR 优先，和 SQL 的 WHERE 一样。 */
  nodes: DocFilterNode[];
  /** 快速搜索（query_string）。 */
  text?: string;
}

export interface SortKey {
  /** 排序用的字段，text 字段是它的 keyword 子字段。 */
  field: string;
  desc: boolean;
  /** 表格里对应的列，后端不用。 */
  column?: string;
}

export interface DocsReq {
  browse: string;
  index: string;
  /** 手写的查询（Query DSL 的 query 部分），有它时不用 filter。 */
  query?: unknown;
  filter?: DocFilter;
  sort?: SortKey[];
  source?: string[];
  size: number;
  after?: unknown[] | null;
  from?: number;
  exact?: boolean;
  fresh?: boolean;
}

export interface SearchHit {
  _index: string;
  _id: string;
  _score?: number | null;
  _source?: Record<string, unknown>;
  _routing?: string;
  _seq_no?: number;
  _primary_term?: number;
  _version?: number;
  sort?: unknown[];
  [k: string]: unknown;
}

export interface DocsPage {
  hits: SearchHit[];
  total: number;
  exact: boolean;
  took: number;
  /** 查询失败的分片数，大于 0 时结果不完整。 */
  shardsFailed: number;
  shardsTotal: number;
  pit: boolean;
  next?: unknown[];
  window?: number;
  /** 等价的请求体，在控制台中打开时用。 */
  request: Record<string, unknown>;
  warnings?: string[];
  /** 这个版本翻页时加了 _id 排序，服务器提示已弃用；原文不在 warnings 里。 */
  idSort?: boolean;
}

export interface ConsoleRequest {
  method: string;
  path: string;
  body?: string;
  ndjson: boolean;
  /** 在编辑器里的范围（UTF-16 偏移）。 */
  from: number;
  to: number;
  line: number;
  read: boolean;
  deleteIndex?: string;
  error?: string;
}

export interface ConsoleCall {
  id: string;
  method: string;
  path: string;
  body?: string | null;
  ndjson?: boolean;
}

export interface ConsoleResult {
  status: number;
  elapsedMs: number;
  body: string;
  truncated: boolean;
  size: number;
  contentType: string;
  warnings?: string[];
}

export type DocFormat = "ndjson" | "json" | "csv" | "xlsx";

export interface DocExportReq {
  index: string;
  query?: unknown;
  filter?: DocFilter;
  sort?: SortKey[];
  /** 要导出的字段（可以是点号路径），为空时导出完整的 _source。 */
  fields: string[];
  withId: boolean;
  format: DocFormat;
  path: string;
}

export interface DocExportProgress {
  docs: number;
  total: number;
}

export interface DocExportResult {
  docs: number;
  elapsedMs: number;
  cancelled: boolean;
}

export interface DocImportReq {
  index: string;
  path: string;
  source: SourceOptions;
  action: "index" | "create";
  batchSize: number;
  /** CSV、Excel：数字和 true / false 写成对应的类型。 */
  infer: boolean;
  stopOnError: boolean;
}

export interface DocImportProgress {
  read: number;
  ok: number;
  failed: number;
  done: number;
  total: number;
}

export interface DocImportFailure {
  /** 在文件里的序号，从 1 开始。 */
  item: number;
  id?: string;
  reason: string;
}

export interface DocImportResult {
  read: number;
  ok: number;
  failed: number;
  elapsedMs: number;
  cancelled: boolean;
  halted: boolean;
  errors: DocImportFailure[];
  fileError?: ApiErrorBody;
}

function channel<T>(fn: (p: T) => void) {
  const c = new Channel<T>();
  c.onmessage = fn;
  return c;
}

export const searchApi = {
  info: (id: string) => invoke<SearchInfo>("search_info", { id }),
  indices: (id: string) => invoke<IndexList>("search_indices", { id }),
  mapping: (id: string, index: string, refresh = false) => invoke<SearchMapping>("search_mapping", { id, index, refresh }),
  docs: (id: string, req: DocsReq) => invoke<DocsPage>("search_docs", { id, req }),
  docsClose: (id: string, browse: string) => invoke<void>("search_docs_close", { id, browse }),
  count: (id: string, index: string, query?: unknown, filter?: DocFilter) =>
    invoke<number>("search_count", { id, index, query: query ?? null, filter: filter ?? null }),
  split: (text: string) => invoke<ConsoleRequest[]>("search_console_split", { text }),
  request: (id: string, call: ConsoleCall) => invoke<ConsoleResult>("search_request", { id, call }),
  cancel: (id: string, callId: string) => invoke<void>("search_cancel", { id, callId }),
  /** 重新执行只读请求并把完整的响应写进文件。 */
  saveResponse: (id: string, call: ConsoleCall, path: string) => invoke<number>("search_save_response", { id, call, path }),
  get: <T = unknown>(id: string, path: string) => invoke<T>("search_get", { id, path }),
  /** 修改文档、索引、别名等，只读连接会被拒绝。 */
  exec: <T = unknown>(id: string, method: string, path: string, body?: unknown) =>
    invoke<T>("search_exec", { id, method, path, body: body ?? null }),
  /** 请求体是 JSON 原文，原样发送，很大的整数不会变。 */
  execText: <T = unknown>(id: string, method: string, path: string, text: string) => invoke<T>("search_exec", { id, method, path, text }),
  docSource: (id: string, path: string) => invoke<{ source: string; seqNo: number | null; primaryTerm: number | null }>("search_doc_source", { id, path }),
  cancelTask: (id: string, task: string) => invoke<void>("search_task_cancel", { id, task }),
  /** 导出和导入是后台任务：task 由前端生成，用 transferApi.cancel(task) 停止。 */
  exportPick: (name: string, format: DocFormat) => invoke<string | null>("search_export_pick", { name, format }),
  exportDocs: (task: string, id: string, req: DocExportReq, onProgress: (p: DocExportProgress) => void) =>
    invoke<DocExportResult>("search_export", { task, id, req, channel: channel(onProgress) }),
  importDocs: (task: string, id: string, req: DocImportReq, onProgress: (p: DocImportProgress) => void) =>
    invoke<DocImportResult>("search_import", { task, id, req, channel: channel(onProgress) }),
};

/** 与 src-tauri/src/error.rs 一致。 */
export const SearchError = { failed: 1000001, conflict: 1000003, cancelled: 1000004, window: 1000006 } as const;

/** 路径里的一段（索引名、文档 ID）。 */
export const enc = (s: string) => encodeURIComponent(s).replace(/%2C/gi, ",").replace(/%2A/gi, "*");

const NUMERIC = new Set(["long", "integer", "short", "byte", "double", "float", "half_float", "scaled_float", "unsigned_long"]);
const KEYWORD = new Set(["keyword", "constant_keyword", "wildcard", "ip", "version"]);
const TEXT = new Set(["text", "match_only_text", "search_as_you_type"]);

export const isNumericType = (t: string) => NUMERIC.has(t);
export const isDateType = (t: string) => t === "date" || t === "date_nanos";

/** 字段类型可用的比较方式，第一个是默认的。 */
export function searchOpsFor(type: string): FilterOp[] {
  if (TEXT.has(type)) return ["match", "matchPhrase", "queryString", "notNull", "isNull"];
  if (KEYWORD.has(type)) return ["eq", "ne", "in", "startsWith", "wildcard", "regexp", "notNull", "isNull"];
  if (NUMERIC.has(type) || isDateType(type) || type === "ip") return ["eq", "ne", "gt", "ge", "lt", "le", "between", "in", "notNull", "isNull"];
  if (type === "boolean") return ["eq", "ne", "notNull", "isNull"];
  return ["eq", "ne", "notNull", "isNull", "queryString"];
}

/** 筛选面板里“快速搜索”的字段：在所有字段里用 query_string 查找，发给后端时字段为空。 */
export const ALL_FIELDS = "*";

/** 把筛选面板的条件树转成请求里的条件：停用的项、没填完的条件、找不到的字段和空括号去掉。 */
export function docFilter(nodes: FilterNode[], fields: SearchField[]): DocFilter {
  const byPath = new Map(fields.map((f) => [f.path, f]));
  const walk = (list: FilterNode[]): DocFilterNode[] =>
    list.flatMap((n): DocFilterNode[] => {
      if (!n.enabled) return [];
      if (n.type === "group") {
        const children = walk(n.children);
        return children.length ? [{ kind: "group", join: n.join, children }] : [];
      }
      if (!isComplete(n)) return [];
      if (n.column === ALL_FIELDS) return [{ kind: "rule", join: n.join, field: "", type: "", op: "queryString", value: n.value }];
      const f = byPath.get(n.column);
      if (!f) return [];
      return [{ kind: "rule", join: n.join, field: f.path, type: f.type, op: n.op, value: n.value, value2: n.value2, nested: f.nested }];
    });
  return { nodes: walk(nodes) };
}

export const isEmptyFilter = (f: DocFilter) => !f.nodes.length && !f.text;

/** 可以作为筛选条件的字段（叶子字段和多字段），按路径排序。 */
export function filterFields(fields: SearchField[]): SearchField[] {
  const out: SearchField[] = [];
  const walk = (list: SearchField[]) => {
    for (const f of list) {
      const kids = f.children ?? [];
      if (f.type !== "object" && f.type !== "nested") out.push(f);
      walk(kids);
    }
  };
  walk(fields);
  return out.filter((f) => !f.notIndexed);
}

export function findField(fields: SearchField[], path: string): SearchField | undefined {
  for (const f of fields) {
    if (f.path === path) return f;
    if (path.startsWith(`${f.path}.`) && f.children) {
      const x = findField(f.children, path);
      if (x) return x;
    }
  }
  return undefined;
}

/** 表格里的元数据列。 */
export const META_COLUMNS = ["_id", "_score"] as const;

/** 单元格显示的值：对象和数组转成 JSON。 */
export function cellOf(v: unknown): Cell {
  if (v === undefined || v === null) return null;
  if (typeof v === "string") return v;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  return JSON.stringify(v);
}

/**
 * 单元格里改过的值转成写回 _source 的值：对象、数组按 JSON 解析，数字、布尔字段按映射类型（没有映射时按原来的值）转换，
 * 超出安全范围的整数保留字符串，由服务器转换。JSON 写错时返回 undefined。
 */
export function fieldValue(v: EditValue, type: string, orig: unknown): { value: unknown } | undefined {
  if (v.t === "null") return { value: null };
  if (v.t !== "text") return undefined;
  const s = v.v;
  if (type === "object" || type === "nested" || (orig !== null && typeof orig === "object")) {
    try {
      return { value: JSON.parse(s) };
    } catch {
      return undefined;
    }
  }
  const t = s.trim();
  if (isDateType(type)) {
    const spaced = /^\d{4}-\d{2}-\d{2} \d/;
    if (spaced.test(t) && !(typeof orig === "string" && spaced.test(orig))) return { value: t.replace(" ", "T") };
    if (typeof orig === "number" && /^-?\d+$/.test(t) && Number.isSafeInteger(Number(t))) return { value: Number(t) };
    return { value: s };
  }
  if (NUMERIC.has(type) || (!type && typeof orig === "number")) {
    const n = Number(t);
    return { value: t !== "" && Number.isFinite(n) && (Number.isSafeInteger(n) || !/^-?\d+$/.test(t)) ? n : s };
  }
  if (type === "boolean" || (!type && typeof orig === "boolean")) {
    const b = t.toLowerCase();
    return { value: b === "true" ? true : b === "false" ? false : s };
  }
  return { value: s };
}

/** 对象里（包括内层）有没有字段在 next 里被去掉。`_update` 的局部文档是合并，去掉的字段要整个替换才会消失。 */
export function dropsKeys(orig: unknown, next: unknown): boolean {
  const plain = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
  if (!plain(orig) || !plain(next)) return false;
  return Object.keys(orig).some((k) => !(k in next) || dropsKeys(orig[k], next[k]));
}

/** 表格的列：元数据列加上 _source 的顶层字段；映射里有的按映射顺序，其余按出现顺序排在后面。 */
export function docColumns(hits: SearchHit[], mapping: SearchMapping | null): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const f of mapping?.fields ?? []) {
    if (!f.multi && !seen.has(f.name)) {
      seen.add(f.name);
      out.push(f.name);
    }
  }
  const present = new Set<string>();
  for (const h of hits) for (const k of Object.keys(h._source ?? {})) present.add(k);
  for (const k of present) {
    if (!seen.has(k)) {
      seen.add(k);
      out.push(k);
    }
  }
  return out;
}

export function docGrid(hits: SearchHit[], fields: string[], mapping: SearchMapping | null): { columns: Column[]; rows: Cell[][] } {
  const typeOf = (name: string) => mapping?.fields.find((f) => f.name === name && !f.multi)?.type ?? "";
  // 只有查询计算了相关度时才有分数：没有条件、只有过滤条件或按字段排序时都没有，这时不显示 _score 列。
  const scored = hits.some((h) => h._score !== null && h._score !== undefined);
  const columns: Column[] = [
    { name: "_id", typeName: "_id", numeric: false },
    ...(scored ? [{ name: "_score", typeName: "float", numeric: true }] : []),
    ...fields.map((f) => ({ name: f, typeName: typeOf(f), numeric: NUMERIC.has(typeOf(f)) })),
  ];
  const rows = hits.map((h) => [cellOf(h._id), ...(scored ? [cellOf(h._score)] : []), ...fields.map((f) => cellOf(h._source?.[f]))]);
  return { columns, rows };
}

/** 从 Amazon OpenSearch Service 的终端节点地址识别区域，规则与后端的 region_from_host 一致。 */
export function awsRegionOf(host: string): string {
  const labels = host.trim().replace(/\.$/, "").toLowerCase().split(".");
  const n = labels.length;
  const tail = (...s: string[]) => s.every((x, i) => labels[n - s.length + i] === x);
  const region =
    n >= 4 && tail("es", "amazonaws", "com")
      ? labels[n - 4]
      : n >= 5 && tail("es", "amazonaws", "com", "cn")
        ? labels[n - 5]
        : n >= 4 && tail("on", "aws") && labels[n - 4] === "aos"
          ? labels[n - 3]
          : "";
  return region.includes("-") && /^[a-z0-9-]+$/.test(region) ? region : "";
}

/** 连接的访问地址，复制为 curl 时用。 */
export function baseUrl(c: Connection): string {
  const https = (c.ssl?.mode ?? "disable") !== "disable";
  const port = c.port || DEFAULT_PORT[c.kind];
  return `${https ? "https" : "http"}://${hostPort(c.host ?? "localhost", port)}${c.search?.path ?? ""}`;
}

const shellQuote = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

export function curlOf(c: Connection, method: string, path: string, body?: string | null, ndjson = false): string {
  const url = baseUrl(c) + (path.startsWith("/") ? path : `/${path}`);
  const parts = [`curl -X${method.toUpperCase()} ${shellQuote(url)}`];
  if (c.search?.auth === "basic" && c.user) parts.push(`-u ${shellQuote(`${c.user}:<password>`)}`);
  if (c.search?.auth === "apiKey") parts.push(`-H ${shellQuote("Authorization: ApiKey <api-key>")}`);
  if (c.search?.auth === "bearer") parts.push(`-H ${shellQuote("Authorization: Bearer <token>")}`);
  if (c.search?.auth === "aws") {
    const aws = c.search.aws;
    parts.push(`--aws-sigv4 ${shellQuote(`aws:amz:${aws?.region || awsRegionOf(c.host ?? "") || "<region>"}:es`)}`);
    parts.push(`-u ${shellQuote(`${c.user || "<access-key-id>"}:<secret-access-key>`)}`);
    if (aws?.temporary) parts.push(`-H ${shellQuote("x-amz-security-token: <session-token>")}`);
  }
  if (body) {
    parts.push(`-H ${shellQuote(`Content-Type: application/${ndjson ? "x-ndjson" : "json"}`)}`);
    parts.push(ndjson ? `--data-binary ${shellQuote(body)}` : `-d ${shellQuote(body)}`);
  }
  return parts.join(" \\\n  ");
}

/** 控制台的模式：REST 请求，或按 features 可用的 SQL、ES|QL、PPL 查询。 */
export type QueryMode = "rest" | "sql" | "esql" | "ppl";

export const QUERY_MODE_LABEL: Record<QueryMode, string> = { rest: "REST", sql: "SQL", esql: "ES|QL", ppl: "PPL" };

/** 保存的查询或恢复的标签里记录的模式，认不出时是 REST。 */
export const asQueryMode = (v: unknown): QueryMode => (typeof v === "string" && Object.hasOwn(QUERY_MODE_LABEL, v) ? (v as QueryMode) : "rest");

export function queryModes(f: SearchFeatures | undefined): QueryMode[] {
  return ["rest", ...(f?.sql ? (["sql"] as const) : []), ...(f?.esql ? (["esql"] as const) : []), ...(f?.ppl ? (["ppl"] as const) : [])];
}

/** 查询模式的接口路径，结果都是 JSON 的列和行。 */
export function queryPath(mode: Exclude<QueryMode, "rest">, distribution: SearchInfo["distribution"]): string {
  if (mode === "esql") return "/_query?format=json";
  if (mode === "ppl") return "/_plugins/_ppl";
  return distribution === "opensearch" ? "/_plugins/_sql" : "/_sql?format=json";
}

export function queryExample(mode: Exclude<QueryMode, "rest">, index = "my-index"): string {
  if (mode === "esql") return `FROM ${index}\n| LIMIT 10\n`;
  if (mode === "ppl") return `source=${index} | head 10\n`;
  return `SELECT * FROM "${index}" LIMIT 10;\n`;
}

/** 拆分查询语句：分号或空行隔开，引号里和 -- 注释里的不算；位置是 UTF-16 偏移。只有注释的语句跳过。 */
export function splitQueries(text: string): { from: number; to: number; query: string }[] {
  const out: { from: number; to: number; query: string }[] = [];
  let start = 0;
  const push = (end: number) => {
    const raw = text.slice(start, end);
    // 开头的注释行不发给服务器（PPL 不支持注释）。
    const lead = /^(\s*(--|\/\/)[^\n]*\n)*\s*/.exec(raw)![0].length;
    const query = raw.slice(lead).trimEnd();
    if (query && !/^(--|\/\/)/.test(query)) out.push({ from: start + lead, to: start + lead + query.length, query });
  };
  const blank = /[ \t\r]*\n/y;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "'" || c === '"' || c === "`") {
      const close = text.indexOf(c, i + 1);
      i = close < 0 ? text.length : close;
    } else if ((c === "-" && text[i + 1] === "-") || (c === "/" && text[i + 1] === "/")) {
      const nl = text.indexOf("\n", i);
      i = nl < 0 ? text.length : nl - 1;
    } else if (c === ";") {
      push(i);
      start = i + 1;
    } else if (c === "\n") {
      blank.lastIndex = i + 1;
      if (blank.exec(text)) {
        push(i);
        start = blank.lastIndex;
        i = start - 1;
      }
    }
  }
  push(text.length);
  return out;
}

/** 在控制台里查询一个索引的请求。 */
export const searchRequestText = (index: string) => `GET /${enc(index)}/_search\n{\n  "query": {\n    "match_all": {}\n  }\n}\n`;

/** JSON 文本缩进两格，不是 JSON 时原样返回。 */
export function prettyJson(text: string): string {
  try {
    return reformatJson(text);
  } catch {
    return text;
  }
}

/** 文本里的 JSON 请求体逐个格式化（NDJSON 每行一个时保持每行一个）。 */
export function formatBody(body: string, ndjson: boolean): string {
  if (!ndjson) return prettyJson(body);
  return body
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      try {
        return reformatJson(l, 0);
      } catch {
        return l;
      }
    })
    .join("\n");
}

type Listener = (connId: string) => void;
const listeners = new Set<Listener>();

/** 索引、别名或映射被修改（对话框、控制台的写请求），对象树和索引列表据此刷新。 */
export function notifySearchChanged(connId: string) {
  for (const l of listeners) l(connId);
}

export function onSearchChanged(fn: Listener): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/** 各连接的索引列表和映射，对象树、索引列表和文档页共用。 */
interface SearchState {
  lists: Record<string, IndexList>;
  /** 键是 连接 ID + \0 + 索引。 */
  mappings: Record<string, SearchMapping>;
  loading: Record<string, boolean>;
  errors: Record<string, unknown>;
}

let state: SearchState = { lists: {}, mappings: {}, loading: {}, errors: {} };
const subs = new Set<() => void>();
const update = (fn: (s: SearchState) => SearchState) => {
  state = fn(state);
  for (const s of subs) s();
};
const mapKey = (connId: string, index: string) => `${connId}\u0000${index}`;

export const searchStore = {
  subscribe(fn: () => void) {
    subs.add(fn);
    return () => {
      subs.delete(fn);
    };
  },
  get: () => state,
  mapping: (connId: string, index: string) => state.mappings[mapKey(connId, index)],
  async loadIndices(connId: string, force = false) {
    if (!force && (state.lists[connId] || state.loading[connId])) return state.lists[connId];
    update((s) => ({ ...s, loading: { ...s.loading, [connId]: true } }));
    try {
      const list = await searchApi.indices(connId);
      update((s) => ({ ...s, lists: { ...s.lists, [connId]: list }, loading: { ...s.loading, [connId]: false }, errors: { ...s.errors, [connId]: undefined } }));
      return list;
    } catch (e) {
      update((s) => ({ ...s, loading: { ...s.loading, [connId]: false }, errors: { ...s.errors, [connId]: e } }));
      throw e;
    }
  },
  async loadMapping(connId: string, index: string, force = false) {
    const k = mapKey(connId, index);
    if (!force && state.mappings[k]) return state.mappings[k];
    update((s) => ({ ...s, loading: { ...s.loading, [k]: true } }));
    try {
      const m = await searchApi.mapping(connId, index, force);
      update((s) => ({ ...s, mappings: { ...s.mappings, [k]: m }, loading: { ...s.loading, [k]: false } }));
      return m;
    } catch (e) {
      update((s) => ({ ...s, loading: { ...s.loading, [k]: false } }));
      throw e;
    }
  },
  /** 连接关闭或修改后清掉缓存。 */
  forget(connId: string) {
    const mine = `${connId}\u0000`;
    const drop = <T>(r: Record<string, T>) => Object.fromEntries(Object.entries(r).filter(([k]) => k !== connId && !k.startsWith(mine)));
    update((s) => ({ lists: drop(s.lists), mappings: drop(s.mappings), loading: drop(s.loading), errors: drop(s.errors) }));
  },
  isLoading: (connId: string, index?: string) => !!state.loading[index === undefined ? connId : mapKey(connId, index)],
};

export function useSearchStore(): SearchState {
  return useSyncExternalStore(searchStore.subscribe, searchStore.get);
}

// 修改了索引、别名或映射后重新读取列表，映射下次用到时再读。
onSearchChanged((connId) => {
  const mine = `${connId}\u0000`;
  update((s) => ({ ...s, mappings: Object.fromEntries(Object.entries(s.mappings).filter(([k]) => !k.startsWith(mine))) }));
  if (state.lists[connId]) searchStore.loadIndices(connId, true).catch(() => {});
});

/** 健康状态的颜色。 */
export function healthClass(h: string): string {
  switch (h.toLowerCase()) {
    case "green":
      return "bg-emerald-500";
    case "yellow":
      return "bg-amber-400";
    case "red":
      return "bg-red-500";
    default:
      return "bg-muted/40";
  }
}
