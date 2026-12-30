import { createContext, useSyncExternalStore } from "react";
import type { Cell } from "./types";

/** 标签内容所在的标签 key，表格据此把选区统计显示到底部栏。 */
export const TabKeyContext = createContext<string | null>(null);

/** 标签最近一次执行的语句，显示在底部栏。 */
export interface RunStatus {
  sql: string;
  state: "running" | "done" | "cancelled" | "error";
  error?: string;
  /** 执行多条语句时正在执行第几条（从 1 开始）和总条数。 */
  progress?: { current: number; total: number };
}

/** 放在组件状态之外：查询返回结果时每一帧都会更新，只让底部栏重新渲染。 */
const statuses = new Map<string, RunStatus>();
const listeners = new Set<() => void>();

export function setRunStatus(tabKey: string, status: RunStatus | null) {
  if (status) statuses.set(tabKey, status);
  else if (!statuses.delete(tabKey)) return;
  listeners.forEach((f) => f());
}

const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
};

export function useRunStatus(tabKey: string | null): RunStatus | null {
  return useSyncExternalStore(subscribe, () => (tabKey ? (statuses.get(tabKey) ?? null) : null));
}

/** 标签的附加信息（如 Redis 键的长度、编码、内存），显示在底部栏。 */
export interface TabFact {
  label: string;
  value: string;
}

const facts = new Map<string, TabFact[]>();

export function setTabFacts(tabKey: string, list: TabFact[] | null) {
  if (list?.length) facts.set(tabKey, list);
  else if (!facts.delete(tabKey)) return;
  listeners.forEach((f) => f());
}

export function useTabFacts(tabKey: string | null): TabFact[] | null {
  return useSyncExternalStore(subscribe, () => (tabKey ? (facts.get(tabKey) ?? null) : null));
}

/** 表格里选中多个单元格时的统计，显示在底部栏右侧。 */
export interface RangeStats {
  /** 选中的行数。 */
  rows: number;
  /** 选中的都是数字列（空值不算）时为求和、平均值，有非数字的列或值时都是 "0"。 */
  sum: string;
  avg: string;
}

/** 只选中一个单元格并且内容是字符串时的字符数，显示在同一个位置。 */
export interface TextStats {
  chars: number;
}

export type SelStats = RangeStats | TextStats;

const selStats = new Map<string, SelStats>();

function sameStats(a: SelStats, b: SelStats): boolean {
  if ("chars" in a) return "chars" in b && a.chars === b.chars;
  return !("chars" in b) && a.rows === b.rows && a.sum === b.sum && a.avg === b.avg;
}

export function setSelStats(tabKey: string, s: SelStats | null) {
  const cur = selStats.get(tabKey);
  if (s ? cur && sameStats(cur, s) : !cur) return;
  if (s) selStats.set(tabKey, s);
  else selStats.delete(tabKey);
  listeners.forEach((f) => f());
}

export function useSelStats(tabKey: string | null): SelStats | null {
  return useSyncExternalStore(subscribe, () => (tabKey ? (selStats.get(tabKey) ?? null) : null));
}

const NUMBER_RE = /^[+-]?(\d+\.?\d*|\.\d+)(e[+-]?\d+)?$/i;
const DECIMAL_RE = /^([+-]?)(\d+)(?:\.(\d+))?$/;
/** 数字类型的特殊值。 */
const SPECIAL_NUMBER_RE = /^[+-]?(nan|inf|infinity)$/i;
const BOOL_RE = /^(true|false)$/i;
/** 日期，后面可以有时间和时区（偏移或 Asia/Shanghai 这样的区域名）。 */
const DATE_RE =
  /^[+-]?\d{4,}-\d{2}-\d{2}([ T]\d{2}:\d{2}(:\d{2}(\.\d+)?)?( ?(Z|UTC|[+-]\d{1,2}(:?\d{2}){0,2}|[A-Za-z_]+\/[\w+/-]+))?)?( BC)?$/;
/** 时间和时长，前面可以有天数，后面可以有时区偏移。 */
const TIME_RE = /^[+-]?(\d+ )?\d{1,3}:\d{2}:\d{2}(\.\d+)?( ?(Z|[+-]\d{2}(:?\d{2}){0,2}))?$/;

/**
 * 内容是不是字符串：按内容判断，和列的类型无关，数字、布尔值、日期和时间不算。
 * 只有 PostgreSQL 布尔列的 t、f 单看内容分不出来，要看 typeName。
 */
export function isPlainText(text: string, typeName: string): boolean {
  if (/^[tf]$/.test(text) && /^bool/i.test(typeName)) return false;
  return ![NUMBER_RE, SPECIAL_NUMBER_RE, BOOL_RE, DATE_RE, TIME_RE].some((re) => re.test(text));
}

/** 平均值比原值多保留的小数位。 */
const AVG_DIGITS = 6;

/** 定点数转成文本，去掉小数末尾的 0。 */
function fixed(v: bigint, scale: number): string {
  const neg = v < 0n;
  const s = (neg ? -v : v).toString().padStart(scale + 1, "0");
  const int = s.slice(0, s.length - scale);
  const frac = s.slice(s.length - scale).replace(/0+$/, "");
  return `${neg ? "-" : ""}${int}${frac ? `.${frac}` : ""}`;
}

/**
 * 选中单元格的求和和平均值。numeric 是单元格所在的列是不是数字类型；空值跳过，
 * 有非数字的列或值时都是 "0"。都是普通小数时按定点数精确计算，有科学计数法时按浮点数。
 */
export function cellStats(cells: { value: Cell; numeric: boolean }[]): { sum: string; avg: string } {
  const zero = { sum: "0", avg: "0" };
  const nums: string[] = [];
  for (const { value, numeric } of cells) {
    if (value === null) continue;
    if (!numeric || typeof value !== "string" || !NUMBER_RE.test(value.trim())) return zero;
    nums.push(value.trim());
  }
  if (!nums.length) return zero;
  const parts = nums.map((s) => DECIMAL_RE.exec(s));
  if (parts.every(Boolean)) {
    const scale = Math.max(...parts.map((m) => m![3]?.length ?? 0));
    let total = 0n;
    for (const m of parts) {
      const v = BigInt(m![2] + (m![3] ?? "").padEnd(scale, "0"));
      total += m![1] === "-" ? -v : v;
    }
    const n = BigInt(nums.length);
    const scaled = total * 10n ** BigInt(AVG_DIGITS);
    const half = (scaled < 0n ? -scaled : scaled) * 2n + n;
    const avg = (half / (2n * n)) * (scaled < 0n ? -1n : 1n);
    return { sum: fixed(total, scale), avg: fixed(avg, scale + AVG_DIGITS) };
  }
  const total = nums.reduce((a, s) => a + Number(s), 0);
  return { sum: String(total), avg: String(total / nums.length) };
}
