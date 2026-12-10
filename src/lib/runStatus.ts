import { useSyncExternalStore } from "react";

/** 标签最近一次执行的语句，显示在底部栏。 */
export interface RunStatus {
  sql: string;
  state: "running" | "done" | "cancelled" | "error";
  error?: string;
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
