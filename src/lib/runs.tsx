import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Confirm } from "../components/ui";
import { useI18n } from "./i18n";
import type { Profile } from "./types";

/** 一个打开着的传输或同步向导。progress 为 null 表示没有在执行。 */
export interface RunSlot {
  id: string;
  kind: Profile["kind"];
  title: string;
  hidden: boolean;
  progress: number | null;
  restore: () => void;
}

/** 放在模块里，进度变化只通知订阅者，不重绘整个界面。 */
let tasks: RunSlot[] = [];
const listeners = new Set<() => void>();

function emit(next: RunSlot[]) {
  tasks = next;
  listeners.forEach((fn) => fn());
}

function upsert(task: RunSlot) {
  const i = tasks.findIndex((t) => t.id === task.id);
  if (i >= 0 && same(tasks[i], task)) return;
  const next = tasks.slice();
  if (i >= 0) next[i] = task;
  else next.push(task);
  emit(next);
}

function remove(id: string) {
  if (!tasks.some((t) => t.id === id)) return;
  emit(tasks.filter((t) => t.id !== id));
}

function same(a: RunSlot, b: RunSlot) {
  return a.kind === b.kind && a.title === b.title && a.hidden === b.hidden && a.progress === b.progress && a.restore === b.restore;
}

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

export function useRunTasks(): RunSlot[] {
  return useSyncExternalStore(subscribe, () => tasks, () => tasks);
}

/** 挂上关闭确认。向导自己用 useRunSlot 登记，不依赖这个组件。 */
export function RunHub({ children }: { children: ReactNode }) {
  return (
    <>
      {children}
      <CloseGuard />
    </>
  );
}

export function useRunHub() {
  const list = useRunTasks();
  const runningCount = list.reduce((n, t) => n + (t.progress !== null ? 1 : 0), 0);
  return { tasks: list, runningCount };
}

/** 进度收成 0–1，避免每次推送都因为浮点误差刷新顶栏。 */
export function roundProgress(n: number): number {
  if (!Number.isFinite(n) || n <= 0) return 0;
  if (n >= 1) return 1;
  return Math.round(n * 1000) / 1000;
}

/** 向导挂载期间登记，卸载时移除。restore 用 ref 保持引用稳定。 */
export function useRunSlot(slot: Omit<RunSlot, "restore"> & { restore: () => void }) {
  const restoreRef = useRef(slot.restore);
  restoreRef.current = slot.restore;
  const restore = useCallback(() => restoreRef.current(), []);
  const { id, kind, title, hidden, progress } = slot;
  useEffect(() => {
    upsert({ id, kind, title, hidden, progress, restore });
  }, [id, kind, title, hidden, progress, restore]);
  useEffect(() => () => remove(id), [id]);
}

/** 有任务在运行时，关闭窗口先确认。确认后这次关闭不再拦截。 */
function CloseGuard() {
  const { t } = useI18n();
  const { runningCount } = useRunHub();
  const count = useRef(runningCount);
  count.current = runningCount;
  const allow = useRef(false);
  const [ask, setAsk] = useState(false);
  useEffect(() => {
    if (!isTauri()) return;
    let un: (() => void) | undefined;
    let dead = false;
    getCurrentWindow()
      .onCloseRequested((e) => {
        if (allow.current || count.current === 0) return;
        e.preventDefault();
        setAsk(true);
      })
      .then((f) => {
        if (dead) f();
        else un = f;
      });
    return () => {
      dead = true;
      un?.();
    };
  }, []);
  return (
    <Confirm
      open={ask}
      title={t("run.closeTitle")}
      message={t("run.closeMessage", { n: runningCount })}
      danger
      confirmText={t("common.close")}
      onConfirm={() => {
        allow.current = true;
        setAsk(false);
        getCurrentWindow().close();
      }}
      onClose={() => setAsk(false)}
    />
  );
}
