import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ErrorCode, errorCode } from "./api";
import { cacheKey, useDb } from "./db";
import { bytesEq, bytesId, kvApi, type Bytes, type KeyEntry } from "./kv";
import { useConns, useToast } from "./store";
import { DEFAULT_KV_CONFIG, type Connection, type KvConfig } from "./types";

/** 每次扫描拿到的键数。 */
export const SCAN_PAGE = 500;

/** 连接的 Redis 选项，没有设置时用默认值。 */
export const kvConfig = (c: Pick<Connection, "kv"> | undefined): KvConfig => ({ ...DEFAULT_KV_CONFIG, ...c?.kv });

/** 一个数据库的扫描状态。keys 只增不减地追加，version 变化表示内容变了。 */
export interface KvScan {
  keys: KeyEntry[];
  /** 下一次扫描的游标，"0" 且 started 时已扫描完。 */
  cursor: string;
  started: boolean;
  done: boolean;
  running: boolean;
  pattern: string;
  /** 只列出这种类型，为空时全部。 */
  type: string;
  /** 精确搜索：pattern 是转义后的完整键名，直接查这一个键，不扫描。 */
  exact: boolean;
  version: number;
}

const emptyScan = (pattern = "", type = "", exact = false): KvScan => ({
  keys: [],
  cursor: "0",
  started: false,
  done: false,
  running: false,
  pattern,
  type,
  exact: exact && pattern !== "",
  version: 0,
});

/** 把键名里的通配符转义成普通字符。 */
export const globEscape = (s: string) => s.replace(/[*?[\]\\]/g, "\\$&");
const globUnescape = (s: string) => s.replace(/\\(.)/gs, "$1");

/** 搜索框里的文字换成扫描条件：默认匹配名称里含有这段文字的键（可以再用 * ? 通配），exact 时只匹配完整的键名。 */
export const searchPattern = (text: string, exact: boolean) => (!text ? "" : exact ? globEscape(text) : `*${text}*`);

/** 筛选条件在搜索框里显示的文字，searchPattern 的反向。 */
export function searchText(s: Pick<KvScan, "pattern" | "exact">): string {
  if (s.exact) return globUnescape(s.pattern);
  return s.pattern.length >= 2 && s.pattern.startsWith("*") && s.pattern.endsWith("*") ? s.pattern.slice(1, -1) : s.pattern;
}

/** 精确搜索：直接查这个键，不存在或类型不符时为 null。 */
async function lookup(connId: string, db: number, pattern: string, type: string): Promise<KeyEntry | null> {
  const key = globUnescape(pattern);
  try {
    const info = await kvApi.keyInfo(connId, db, key);
    return !type || info.type === type ? { key, type: info.type } : null;
  } catch (e) {
    if (errorCode(e) === ErrorCode.kvKeyNotFound) return null;
    throw e;
  }
}

interface KvCtx {
  scans: Record<string, KvScan>;
  /** 各数据库的键数（INFO keyspace），键为连接 ID。 */
  counts: Record<string, Record<number, number>>;
  scanOf: (connId: string, db: number) => KvScan | undefined;
  /** first 从头扫描；more 再扫描一批；all 扫描到结束，可以用 stop 停止。 */
  load: (connId: string, db: number, mode: "first" | "more" | "all") => Promise<void>;
  stop: (connId: string, db: number) => void;
  /** exact 时 pattern 是转义后的完整键名（见 searchPattern）。 */
  setFilter: (connId: string, db: number, pattern: string, type: string, exact?: boolean) => void;
  loadCounts: (connId: string) => Promise<void>;
  /** 界面上删掉、加上、改名一个键，不重新扫描。 */
  removeKeys: (connId: string, db: number, keys: Bytes[]) => void;
  addKey: (connId: string, db: number, entry: KeyEntry) => void;
  renameKey: (connId: string, db: number, from: Bytes, to: Bytes) => void;
  forget: (connId: string) => void;
  /** 键被删除或改名后通知，打开着的键标签据此关闭或改标题。 */
  onKeyEvent: (fn: (e: KeyEvent) => void) => () => void;
}

export type KeyEvent =
  | { type: "removed"; connId: string; db: number; keys: Bytes[] }
  | { type: "renamed"; connId: string; db: number; from: Bytes; to: Bytes };

const KvContext = createContext<KvCtx>(null!);
export const useKv = () => useContext(KvContext);

export const scanKey = (connId: string, db: number) => cacheKey(connId, String(db));

export function KvProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const db = useDb();
  const dbRef = useRef(db);
  dbRef.current = db;
  const { conns } = useConns();
  const connsRef = useRef(conns);
  connsRef.current = conns;
  const [scans, setScans] = useState<Record<string, KvScan>>({});
  const scansRef = useRef(scans);
  const [counts, setCounts] = useState<Record<string, Record<number, number>>>({});
  /** 每次重新扫描或停止时加一，旧的扫描循环看到不一致就退出。 */
  const gen = useRef<Record<string, number>>({});
  /** 已经列出的键，避免 SCAN 重复返回的键出现两次。 */
  const seen = useRef<Record<string, Set<string>>>({});

  const put = (k: string, s: KvScan | null) => {
    const next = { ...scansRef.current };
    if (s) next[k] = s;
    else delete next[k];
    scansRef.current = next;
    setScans(next);
  };

  const fail = (connId: string, e: unknown) => {
    if (errorCode(e) === ErrorCode.sessionNotFound) dbRef.current.forget(connId);
    else toast.error(e);
  };

  const load = useCallback(async (connId: string, dbNo: number, mode: "first" | "more" | "all") => {
    const k = scanKey(connId, dbNo);
    let s = scansRef.current[k];
    if (s?.running && mode !== "first") return;
    if (!s || mode === "first") {
      s = emptyScan(s?.pattern, s?.type, s?.exact);
      seen.current[k] = new Set();
    } else if (s.done) return;
    const g = (gen.current[k] = (gen.current[k] ?? 0) + 1);
    put(k, { ...s, running: true });
    try {
      if (s.exact) {
        const entry = await lookup(connId, dbNo, s.pattern, s.type);
        if (gen.current[k] !== g) return;
        const latest = scansRef.current[k];
        if (entry) {
          (seen.current[k] ??= new Set()).add(bytesId(entry.key));
          latest.keys.push(entry);
        }
        put(k, { ...latest, started: true, done: true, version: latest.version + 1 });
        return;
      }
      const count = kvConfig(connsRef.current.find((c) => c.id === connId)).scanCount;
      for (;;) {
        const cur = scansRef.current[k];
        const page = await kvApi.scan(connId, dbNo, {
          cursor: cur.cursor,
          pattern: cur.pattern,
          type: cur.type || null,
          count,
          target: SCAN_PAGE,
        });
        if (gen.current[k] !== g) return;
        const latest = scansRef.current[k];
        const ids = (seen.current[k] ??= new Set());
        for (const e of page.keys) {
          const id = bytesId(e.key);
          if (ids.has(id)) continue;
          ids.add(id);
          latest.keys.push(e);
        }
        const done = page.cursor === "0";
        put(k, { ...latest, cursor: page.cursor, started: true, done, version: latest.version + 1 });
        if (mode !== "all" || done) break;
      }
    } catch (e) {
      if (gen.current[k] === g) fail(connId, e);
    } finally {
      if (gen.current[k] === g && scansRef.current[k]) put(k, { ...scansRef.current[k], running: false });
    }
  }, []);

  const stop = useCallback((connId: string, dbNo: number) => {
    const k = scanKey(connId, dbNo);
    gen.current[k] = (gen.current[k] ?? 0) + 1;
    const s = scansRef.current[k];
    if (s?.running) put(k, { ...s, running: false });
  }, []);

  const setFilter = useCallback(
    (connId: string, dbNo: number, pattern: string, type: string, exact = false) => {
      const k = scanKey(connId, dbNo);
      gen.current[k] = (gen.current[k] ?? 0) + 1;
      put(k, emptyScan(pattern, type, exact));
      load(connId, dbNo, "first");
    },
    [load],
  );

  const loadCounts = useCallback(async (connId: string) => {
    try {
      const list = await kvApi.keyspace(connId);
      setCounts((m) => ({ ...m, [connId]: Object.fromEntries(list.map((d) => [d.db, d.keys])) }));
    } catch (e) {
      fail(connId, e);
    }
  }, []);

  const edit = (connId: string, dbNo: number, f: (s: KvScan, ids: Set<string>) => KeyEntry[]) => {
    const k = scanKey(connId, dbNo);
    const s = scansRef.current[k];
    if (!s) return;
    const ids = (seen.current[k] ??= new Set());
    put(k, { ...s, keys: f(s, ids), version: s.version + 1 });
  };

  const listeners = useRef(new Set<(e: KeyEvent) => void>());
  const emit = (e: KeyEvent) => listeners.current.forEach((f) => f(e));
  const onKeyEvent = useCallback((fn: (e: KeyEvent) => void) => {
    listeners.current.add(fn);
    return () => {
      listeners.current.delete(fn);
    };
  }, []);

  const removeKeys = useCallback((connId: string, dbNo: number, keys: Bytes[]) => {
    const gone = new Set(keys.map(bytesId));
    edit(connId, dbNo, (s, ids) => {
      for (const id of gone) ids.delete(id);
      return s.keys.filter((e) => !gone.has(bytesId(e.key)));
    });
    emit({ type: "removed", connId, db: dbNo, keys });
  }, []);

  const addKey = useCallback((connId: string, dbNo: number, entry: KeyEntry) => {
    edit(connId, dbNo, (s, ids) => {
      if (ids.has(bytesId(entry.key))) return s.keys;
      ids.add(bytesId(entry.key));
      return [...s.keys, entry];
    });
  }, []);

  const renameKey = useCallback((connId: string, dbNo: number, from: Bytes, to: Bytes) => {
    edit(connId, dbNo, (s, ids) => {
      // 原来的键还没扫描到时不登记新名字，否则后面扫描到它会被当成已有的跳过。
      if (!ids.delete(bytesId(from))) return s.keys;
      const dup = ids.has(bytesId(to));
      ids.add(bytesId(to));
      return s.keys.flatMap((e) => (bytesEq(e.key, from) ? [{ ...e, key: to }] : dup && bytesEq(e.key, to) ? [] : [e]));
    });
    emit({ type: "renamed", connId, db: dbNo, from, to });
  }, []);

  const forget = useCallback((connId: string) => {
    const prefix = connId + "\u0000";
    for (const k of Object.keys(scansRef.current)) {
      if (!k.startsWith(prefix)) continue;
      gen.current[k] = (gen.current[k] ?? 0) + 1;
      delete seen.current[k];
      put(k, null);
    }
    setCounts((m) => {
      const next = { ...m };
      delete next[connId];
      return next;
    });
  }, []);

  // 连接关闭或失效后扫描结果不再有效。
  useEffect(() => {
    const ids = new Set([...Object.keys(scansRef.current).map((k) => k.split("\u0000")[0]), ...Object.keys(counts)]);
    for (const id of ids) if (db.states[id]?.status !== "open") forget(id);
  }, [db.states]);

  const scanOf = useCallback((connId: string, dbNo: number) => scans[scanKey(connId, dbNo)], [scans]);

  const value = useMemo(
    () => ({ scans, counts, scanOf, load, stop, setFilter, loadCounts, removeKeys, addKey, renameKey, forget, onKeyEvent }),
    [scans, counts, scanOf, load, stop, setFilter, loadCounts, removeKeys, addKey, renameKey, forget, onKeyEvent],
  );
  return <KvContext.Provider value={value}>{children}</KvContext.Provider>;
}

/** 按分隔符分组的键：文件夹和键，count 是文件夹下的键数（只统计已扫描的部分）。键的 name 是完整的键名。 */
export interface KeyNode {
  folders: Map<string, KeyNode>;
  keys: { entry: KeyEntry; name: string }[];
  count: number;
}

export function buildKeyTree(keys: KeyEntry[], label: (k: Bytes) => string, sep: string): KeyNode {
  const root: KeyNode = { folders: new Map(), keys: [], count: 0 };
  for (const entry of keys) {
    const name = label(entry.key);
    const parts = sep ? name.split(sep) : [name];
    let node = root;
    node.count++;
    for (let i = 0; i < parts.length - 1; i++) {
      let next = node.folders.get(parts[i]);
      if (!next) {
        next = { folders: new Map(), keys: [], count: 0 };
        node.folders.set(parts[i], next);
      }
      next.count++;
      node = next;
    }
    node.keys.push({ entry, name });
  }
  const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
  const sort = (node: KeyNode) => {
    node.keys.sort((a, b) => cmp(a.name, b.name));
    node.folders = new Map([...node.folders].sort((a, b) => cmp(a[0], b[0])));
    node.folders.forEach(sort);
  };
  sort(root);
  return root;
}
