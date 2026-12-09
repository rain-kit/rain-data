import { useSyncExternalStore } from "react";
import { fileApi } from "./api";
import type { SavedQuery, SavedQueryInfo } from "./types";

/** 查询标签关联的保存的查询。 */
export interface SavedRef {
  id: string;
  name: string;
}

/** 保存后（含改名）或删除后通知，打开着的标签据此更新标题或取消关联。 */
export type SavedQueryEvent = { type: "saved"; query: SavedQueryInfo } | { type: "removed"; id: string };

/** 已读取的连接的查询列表，键是连接 ID。 */
let lists: Record<string, SavedQueryInfo[]> = {};
const loading = new Set<string>();
const listeners = new Set<() => void>();
const eventListeners = new Set<(e: SavedQueryEvent) => void>();

const emit = (e: SavedQueryEvent) => eventListeners.forEach((fn) => fn(e));

async function reload(connId: string) {
  loading.add(connId);
  try {
    const list = await fileApi.savedQueries(connId);
    lists = { ...lists, [connId]: list };
    listeners.forEach((fn) => fn());
  } finally {
    loading.delete(connId);
  }
}

/** 保存的查询：按连接读取一次后缓存，修改后重新读取这个连接的列表。 */
export const savedQueries = {
  /** 还没读取时读取，force 时重新读取。 */
  load(connId: string, force = false) {
    if (!force && (lists[connId] || loading.has(connId))) return;
    reload(connId).catch(() => {});
  },
  get: (id: string): Promise<SavedQuery> => fileApi.savedQuery(id),
  async save(query: Omit<SavedQuery, "updatedAt">) {
    const info = await fileApi.saveQuery(query);
    await reload(info.connId).catch(() => {});
    emit({ type: "saved", query: info });
    return info;
  },
  async rename(id: string, name: string) {
    const info = await fileApi.renameQuery(id, name);
    await reload(info.connId).catch(() => {});
    emit({ type: "saved", query: info });
    return info;
  },
  async remove(query: SavedQueryInfo) {
    await fileApi.deleteQuery(query.id);
    await reload(query.connId).catch(() => {});
    emit({ type: "removed", id: query.id });
  },
  /** 连接删除后后端已删除它的查询，这里去掉缓存。 */
  forget(connId: string) {
    if (!(connId in lists)) return;
    const rest = { ...lists };
    delete rest[connId];
    lists = rest;
    listeners.forEach((fn) => fn());
  },
  onEvent(fn: (e: SavedQueryEvent) => void) {
    eventListeners.add(fn);
    return () => {
      eventListeners.delete(fn);
    };
  },
};

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

/** 已读取的各连接的查询列表，没读取过的连接没有这一项。 */
export function useSavedQueries() {
  return useSyncExternalStore(subscribe, () => lists);
}
