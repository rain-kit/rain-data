/** 控制台结果的表格和聚合树：从响应里解析，不访问服务器。 */
import { cellOf, docColumns, docGrid, type SearchHit } from "./search";
import type { Cell, Column } from "./types";

export interface ResultTable {
  columns: Column[];
  rows: Cell[][];
  /** SQL、PPL、ES|QL 和 _cat 的结果默认显示为表格。 */
  preferred: boolean;
}

const SQL_NUMERIC = new Set(["integer", "long", "short", "byte", "double", "float", "half_float", "scaled_float", "unsigned_long", "int", "bigint", "smallint", "tinyint", "real", "decimal", "counter_long", "counter_double", "counter_integer"]);

const tableOfColumns = (cols: { name: string; type?: string }[], rows: unknown[][]): ResultTable => ({
  columns: cols.map((c) => ({ name: c.name, typeName: c.type ?? "", numeric: SQL_NUMERIC.has((c.type ?? "").toLowerCase()) })),
  rows: rows.map((r) => cols.map((_, i) => cellOf(r[i]))),
  preferred: true,
});

/** 数组里的扁平对象（_cat 的 format=json）：键按第一次出现的顺序作为列。 */
function tableOfObjects(list: Record<string, unknown>[]): ResultTable {
  const names: string[] = [];
  const seen = new Set<string>();
  for (const o of list)
    for (const k of Object.keys(o))
      if (!seen.has(k)) {
        seen.add(k);
        names.push(k);
      }
  const numeric = names.map((n) => list.every((o) => o[n] === undefined || o[n] === null || o[n] === "" || (typeof o[n] !== "object" && !isNaN(Number(o[n])))));
  return {
    columns: names.map((name, i) => ({ name, typeName: "", numeric: numeric[i] })),
    rows: list.map((o) => names.map((n) => cellOf(o[n]))),
    preferred: true,
  };
}

/** _cat 接口带 ?v 时的文本表格：第一行是列名，各行按空白拆开，列数对不上时不当表格。 */
function tableOfCatText(text: string): ResultTable | null {
  const lines = text.split("\n").filter((l) => l.trim());
  if (lines.length < 1) return null;
  const header = lines[0].trim().split(/\s+/);
  const rows = lines.slice(1).map((l) => l.trim().split(/\s+/));
  if (header.length < 2 || rows.some((r) => r.length !== header.length)) return null;
  const numeric = header.map((_, i) => rows.length > 0 && rows.every((r) => r[i] === "" || !isNaN(Number(r[i]))));
  return { columns: header.map((name, i) => ({ name, typeName: "", numeric: numeric[i] })), rows, preferred: true };
}

const isCat = (path: string) => /^\/?_cat(\/|$|\?)/.test(path);
const catVerbose = (path: string) => /[?&]v(=true)?(&|$)/.test(path);

/** 响应能不能显示为表格：搜索结果、_cat、SQL / PPL / ES|QL。json 是解析好的响应体，不是 JSON 时为 undefined。 */
export function tableOf(path: string, text: string, json: unknown): ResultTable | null {
  if (json === undefined) return isCat(path) && catVerbose(path) ? tableOfCatText(text) : null;
  if (Array.isArray(json)) return json.length && json.every((x) => x && typeof x === "object" && !Array.isArray(x)) ? tableOfObjects(json as Record<string, unknown>[]) : null;
  if (!json || typeof json !== "object") return null;
  const o = json as Record<string, unknown>;
  // ES SQL（columns + rows）、ES|QL（columns + values）、OpenSearch SQL / PPL（schema + datarows）。
  const cols = (o.columns ?? o.schema) as { name: string; type?: string }[] | undefined;
  const rows = (o.rows ?? o.values ?? o.datarows) as unknown[][] | undefined;
  if (Array.isArray(cols) && Array.isArray(rows) && cols.every((c) => c && typeof c.name === "string")) return tableOfColumns(cols, rows);
  const hits = (o.hits as { hits?: SearchHit[] } | undefined)?.hits;
  if (Array.isArray(hits)) {
    const g = docGrid(hits, docColumns(hits, null), null);
    return { ...g, preferred: false };
  }
  return null;
}

export interface AggNode {
  /** 聚合名或桶的 key。 */
  label: string;
  bucket: boolean;
  docCount?: number;
  /** 指标聚合的值（value、value_as_string，或 stats 之类的多个值）。 */
  value?: string;
  children: AggNode[];
}

const META = new Set(["key", "key_as_string", "doc_count", "from", "to", "from_as_string", "to_as_string", "doc_count_error_upper_bound", "sum_other_doc_count", "meta"]);

function metricValue(a: Record<string, unknown>): string | undefined {
  if ("value_as_string" in a) return String(a.value_as_string);
  if ("value" in a) return a.value === null ? "null" : typeof a.value === "object" ? JSON.stringify(a.value) : String(a.value);
  if ("values" in a && a.values && typeof a.values === "object") return JSON.stringify(a.values);
  const nums = Object.entries(a).filter(([k, v]) => !META.has(k) && (typeof v === "number" || v === null));
  return nums.length ? nums.map(([k, v]) => `${k}: ${v}`).join(", ") : undefined;
}

function aggNodes(aggs: Record<string, unknown>): AggNode[] {
  const out: AggNode[] = [];
  for (const [name, raw] of Object.entries(aggs)) {
    if (META.has(name) || !raw || typeof raw !== "object" || Array.isArray(raw)) continue;
    const a = raw as Record<string, unknown>;
    if ("buckets" in a) {
      const b = a.buckets;
      const list: Record<string, unknown>[] = Array.isArray(b)
        ? (b as Record<string, unknown>[])
        : Object.entries((b ?? {}) as Record<string, Record<string, unknown>>).map(([key, v]) => ({ key, ...v }));
      out.push({
        label: name,
        bucket: false,
        children: list.map((x) => ({
          label: String(x.key_as_string ?? x.key ?? [x.from_as_string ?? x.from, x.to_as_string ?? x.to].filter((v) => v !== undefined).join(" ~ ")),
          bucket: true,
          docCount: typeof x.doc_count === "number" ? x.doc_count : undefined,
          children: aggNodes(x),
        })),
      });
    } else if ("hits" in a) {
      const hits = ((a.hits as { hits?: unknown[] })?.hits ?? []) as SearchHit[];
      out.push({ label: name, bucket: false, value: hits.map((h) => h._id).join(", "), children: [] });
    } else if (typeof a.doc_count === "number") {
      // 单桶聚合（filter、nested、global 等）。
      out.push({ label: name, bucket: false, docCount: a.doc_count, children: aggNodes(a) });
    } else out.push({ label: name, bucket: false, value: metricValue(a), children: [] });
  }
  return out;
}

/** 搜索结果里的聚合，没有时为 null。 */
export function aggsOf(json: unknown): AggNode[] | null {
  const aggs = json && typeof json === "object" && !Array.isArray(json) ? (json as Record<string, unknown>).aggregations : undefined;
  if (!aggs || typeof aggs !== "object") return null;
  const nodes = aggNodes(aggs as Record<string, unknown>);
  return nodes.length ? nodes : null;
}
