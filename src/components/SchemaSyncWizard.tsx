import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  Bookmark,
  Camera,
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  CircleCheck,
  CircleX,
  Columns3,
  Copy,
  GitCompareArrows,
  Info,
  KeyRound,
  Link2,
  ListChecks,
  ListTree,
  Loader2,
  Minus,
  Play,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  Square,
  Trash2,
  TriangleAlert,
  X,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { errorMessage, fileApi, profileApi, runLogApi, schemaSyncApi, transferApi } from "../lib/api";
import { useDb } from "../lib/db";
import { fileName, fileStamp, formatDateTime, formatDuration, formatNumber, KIND_LABEL } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { OBJECT_KINDS, objId, objLabel } from "../lib/objects";
import { roundProgress, useRunSlot } from "../lib/runs";
import { useSettings, useSqlConns, useToast } from "../lib/store";
import type {
  DiffStatus,
  I18nMsg,
  ObjectDiff,
  ObjectKind,
  Profile,
  RunStatus,
  SchemaCompareOptions,
  SchemaCompareResult,
  SchemaObjectSelection,
  SchemaPlanResult,
  SchemaReadProgress,
  SchemaRunEvent,
  SchemaRunResult,
  SchemaSyncConfig,
  SnapshotInfo,
  TableItemDiff,
  TableItemKind,
  TransferEndpoint,
} from "../lib/types";
import type { ObjTarget } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import SqlEditor, { SqlViewer } from "./SqlEditor";
import { FilePicker, ProductionWarning, ProgressBar, Steps } from "./TransferDialogs";
import { EndPicker, endpointOf, endpointText, keepConn } from "./TransferWizard";
import { Button, Confirm, cx, Dialog, Field, IconButton, Input, Menu, Segmented, SwitchRow, Tag } from "./ui";

/** 与后端 CompareOptions 的默认值一致。 */
const DEFAULT_OPTIONS: SchemaCompareOptions = {
  comments: true,
  charset: true,
  autoIncrement: false,
  tableOptions: true,
  primaryKey: true,
  indexes: true,
  foreignKeys: true,
  checks: true,
  partitions: true,
  ignoreCase: false,
  ignoreWhitespace: true,
};

const TABLE_ITEM_KINDS: TableItemKind[] = ["column", "primaryKey", "index", "foreignKey", "check", "option"];

const STATUS_COLOR: Record<DiffStatus, string> = {
  create: "text-emerald-600 dark:text-emerald-400",
  alter: "text-amber-600 dark:text-amber-400",
  drop: "text-red-600 dark:text-red-400",
  same: "text-muted",
};

const STATUS_BADGE: Record<DiffStatus, string> = {
  create: "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
  alter: "bg-amber-500/12 text-amber-600 dark:text-amber-400",
  drop: "bg-red-500/12 text-red-600 dark:text-red-400",
  same: "bg-subtle text-muted",
};

const STATUS_MARK: Record<DiffStatus, string> = {
  create: "+",
  alter: "~",
  drop: "−",
  same: "=",
};

const ITEM_ICON: Record<TableItemKind, ReactNode> = {
  column: <Columns3 size={12} className="shrink-0" />,
  primaryKey: <KeyRound size={12} className="shrink-0" />,
  index: <ListTree size={12} className="shrink-0" />,
  foreignKey: <Link2 size={12} className="shrink-0" />,
  check: <ShieldCheck size={12} className="shrink-0" />,
  option: <SlidersHorizontal size={12} className="shrink-0" />,
};

type StatusFilter = "diff" | DiffStatus;

const diffId = (d: ObjectDiff) => objId(d);
/** 有语句或有可勾选表细项的对象才能参与同步。 */
const selectable = (d: ObjectDiff) => d.status !== "same" && (d.steps.length > 0 || d.items.length > 0);
/** 默认勾选：删除对象和整体报错的对象不自动勾选，交由用户确认。 */
const defaultChecked = (diffs: ObjectDiff[]) =>
  new Set(diffs.filter((d) => d.status !== "same" && d.status !== "drop" && d.steps.length > 0 && !d.error).map(diffId));

/** 取某张表当前已勾选的细项集合；未记录局部子集时表示勾选全部细项。 */
function getPickedSet(d: ObjectDiff, isChecked: boolean, picked: Record<string, string[]>): Set<string> {
  if (!isChecked || !selectable(d) || !d.items.length) return new Set();
  const sub = picked[diffId(d)];
  return new Set(sub ?? d.items.map((it) => it.id));
}

function objectCheckState(d: ObjectDiff, checked: Set<string>, picked: Record<string, string[]>): "none" | "some" | "all" {
  const id = diffId(d);
  if (!selectable(d) || !checked.has(id)) return "none";
  const sub = picked[id];
  if (d.items.length > 0 && sub && sub.length > 0 && sub.length < d.items.length) return "some";
  return "all";
}

/**
 * 在单张表内切换若干细项，自动联动依赖项（requires）：
 * - 勾选某项时，自动勾上它依赖的前置项（例如新建索引依赖新建列，删除列依赖先删除其索引）；
 * - 取消勾选某项时，自动取消所有依赖它的项；
 * - 对新建表（create），保证至少包含列定义：全部列取消时整张表取消勾选，只勾索引/外键时自动带上列。
 */
function resolveTableItemSelection(d: ObjectDiff, current: Set<string>, ids: string[], on: boolean): Set<string> {
  const byId = new Map(d.items.map((it) => [it.id, it]));
  const depMap = new Map<string, string[]>();
  for (const it of d.items) {
    for (const req of it.requires) {
      const arr = depMap.get(req);
      if (arr) arr.push(it.id);
      else depMap.set(req, [it.id]);
    }
  }
  const next = new Set(current);
  const hasCols = d.items.some((it) => it.kind === "column");
  if (on) {
    const queue = ids.filter((x) => byId.has(x));
    for (const x of queue) next.add(x);
    if (d.status === "create" && hasCols && [...next].every((x) => byId.get(x)?.kind !== "column")) {
      for (const it of d.items) {
        if (it.kind === "column" && !next.has(it.id)) {
          next.add(it.id);
          queue.push(it.id);
        }
      }
    }
    while (queue.length > 0) {
      const cur = queue.shift()!;
      for (const req of byId.get(cur)?.requires ?? []) {
        if (byId.has(req) && !next.has(req)) {
          next.add(req);
          queue.push(req);
        }
      }
    }
  } else {
    const queue = [...ids];
    for (const x of queue) next.delete(x);
    while (queue.length > 0) {
      const cur = queue.shift()!;
      for (const dep of depMap.get(cur) ?? []) {
        if (next.has(dep)) {
          next.delete(dep);
          queue.push(dep);
        }
      }
    }
    if (d.status === "create" && hasCols && [...next].every((x) => byId.get(x)?.kind !== "column")) {
      next.clear();
    }
  }
  return next;
}

function buildSelections(list: ObjectDiff[], checked: Set<string>, picked: Record<string, string[]>): SchemaObjectSelection[] {
  return list
    .filter((d) => selectable(d) && checked.has(diffId(d)))
    .map((d) => {
      const id = diffId(d);
      const sub = d.items.length > 0 ? picked[id] : undefined;
      return {
        kind: d.kind,
        name: d.name,
        table: d.table,
        args: d.args,
        items: sub && sub.length < d.items.length ? sub : null,
      };
    });
}

interface DiffRow {
  left: string | null;
  right: string | null;
  leftNo: number | null;
  rightNo: number | null;
  changed: boolean;
}

/** 按行比较两段定义，左右对齐并附带各自真实行号；空白差异不算不同。 */
function lineDiff(source: string, target: string): DiffRow[] {
  const a = source ? source.split("\n") : [];
  const b = target ? target.split("\n") : [];
  const norm = (s: string) => s.trim().replace(/\s+/g, " ");
  const na = a.map(norm);
  const nb = b.map(norm);
  const n = a.length;
  const m = b.length;
  const raw: { left: string | null; right: string | null; changed: boolean }[] = [];

  if (n * m > 4_000_000) {
    for (let i = 0; i < Math.max(n, m); i++) raw.push({ left: a[i] ?? null, right: b[i] ?? null, changed: na[i] !== nb[i] });
  } else {
    const dp = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--) dp[i][j] = na[i] === nb[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    let left: string[] = [];
    let right: string[] = [];
    const flush = () => {
      for (let k = 0; k < Math.max(left.length, right.length); k++) {
        raw.push({ left: left[k] ?? null, right: right[k] ?? null, changed: true });
      }
      left = [];
      right = [];
    };
    let i = 0;
    let j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && na[i] === nb[j]) {
        flush();
        raw.push({ left: a[i++], right: b[j++], changed: false });
      } else if (j >= m || (i < n && dp[i + 1][j] >= dp[i][j + 1])) left.push(a[i++]);
      else right.push(b[j++]);
    }
    flush();
  }

  let ln = 0;
  let rn = 0;
  return raw.map((r) => ({
    left: r.left,
    right: r.right,
    leftNo: r.left !== null ? ++ln : null,
    rightNo: r.right !== null ? ++rn : null,
    changed: r.changed,
  }));
}

/** 两侧 DDL 并排对比：双栏同步滚动、带行号和增删标记，长行横向滚动不折断标识符。 */
function DdlCompare({ diff, onCopy }: { diff: ObjectDiff; onCopy: (sql: string) => void }) {
  const { t } = useI18n();
  const rows = useMemo(() => lineDiff(diff.sourceDdl, diff.targetDdl), [diff.sourceDdl, diff.targetDdl]);
  const leftRef = useRef<HTMLDivElement>(null);
  const rightRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (leftRef.current) {
      leftRef.current.scrollTop = 0;
      leftRef.current.scrollLeft = 0;
    }
    if (rightRef.current) {
      rightRef.current.scrollTop = 0;
      rightRef.current.scrollLeft = 0;
    }
  }, [diff]);

  const syncScroll = (from: HTMLDivElement | null, to: HTMLDivElement | null) => {
    if (!from || !to) return;
    if (to.scrollTop !== from.scrollTop) to.scrollTop = from.scrollTop;
    if (to.scrollLeft !== from.scrollLeft) to.scrollLeft = from.scrollLeft;
  };

  const added = useMemo(() => rows.filter((r) => r.changed && r.left !== null).length, [rows]);
  const removed = useMemo(() => rows.filter((r) => r.changed && r.right !== null).length, [rows]);

  const renderSide = (side: "left" | "right") => {
    const ddl = side === "left" ? diff.sourceDdl : diff.targetDdl;
    if (!ddl) {
      return <div className="px-3 py-2.5 text-xs text-muted">{t("sync.none")}</div>;
    }
    return (
      <div className="w-max min-w-full py-1 font-mono text-[12px] leading-5">
        {rows.map((r, i) => {
          const text = side === "left" ? r.left : r.right;
          const no = side === "left" ? r.leftNo : r.rightNo;
          const tint =
            text === null
              ? "bg-subtle/55"
              : r.changed
                ? side === "left"
                  ? "bg-emerald-500/12"
                  : "bg-red-500/12"
                : "";
          const mark = text === null || !r.changed ? "" : side === "left" ? "+" : "−";
          return (
            <div key={i} className={cx("flex h-5 items-center", tint)}>
              <span className="w-9 shrink-0 pr-2 text-right text-[11px] text-muted/65 tabular-nums select-none">{no ?? ""}</span>
              <span
                className={cx(
                  "w-4 shrink-0 text-center text-[11px] font-semibold select-none",
                  side === "left" ? "text-emerald-600 dark:text-emerald-400" : "text-red-600 dark:text-red-400",
                )}
              >
                {mark}
              </span>
              <span className="pr-4 whitespace-pre select-text">{text ?? ""}</span>
            </div>
          );
        })}
      </div>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <div className="grid shrink-0 grid-cols-2 border-b border-line bg-subtle/45 text-xs">
        <div className="flex h-7.5 items-center justify-between gap-2 px-3">
          <div className="flex items-center gap-2 font-medium text-muted">
            <span>{t("sync.sourceDdl")}</span>
            {added > 0 && <span className="font-mono text-[11px] text-emerald-600 dark:text-emerald-400">+{added}</span>}
          </div>
          {diff.sourceDdl && (
            <IconButton label={t("common.copy")} size="sm" className="!size-6" onClick={() => onCopy(diff.sourceDdl)}>
              <Copy size={12} />
            </IconButton>
          )}
        </div>
        <div className="flex h-7.5 items-center justify-between gap-2 border-l border-line px-3">
          <div className="flex items-center gap-2 font-medium text-muted">
            <span>{t("sync.targetDdl")}</span>
            {removed > 0 && <span className="font-mono text-[11px] text-red-600 dark:text-red-400">−{removed}</span>}
          </div>
          {diff.targetDdl && (
            <IconButton label={t("common.copy")} size="sm" className="!size-6" onClick={() => onCopy(diff.targetDdl)}>
              <Copy size={12} />
            </IconButton>
          )}
        </div>
      </div>
      <div className="grid min-h-0 flex-1 grid-cols-2">
        <div ref={leftRef} onScroll={() => syncScroll(leftRef.current, rightRef.current)} className="min-h-0 overflow-auto">
          {renderSide("left")}
        </div>
        <div
          ref={rightRef}
          onScroll={() => syncScroll(rightRef.current, leftRef.current)}
          className="min-h-0 overflow-auto border-l border-line"
        >
          {renderSide("right")}
        </div>
      </div>
    </div>
  );
}

/** 表内细项对比与单独勾选视图（字段、主键、索引、外键、约束、表属性）。 */
function TableItemsCompare({
  diff,
  pickedSet,
  highlightItemId,
  onToggleItems,
}: {
  diff: ObjectDiff;
  pickedSet: Set<string>;
  highlightItemId: string;
  onToggleItems: (ids: string[], on: boolean) => void;
}) {
  const { t, tm } = useI18n();
  const [kindFilter, setKindFilter] = useState<"all" | TableItemKind>("all");

  const presentKinds = useMemo(
    () => TABLE_ITEM_KINDS.filter((k) => diff.items.some((it) => it.kind === k)),
    [diff.items],
  );

  useEffect(() => {
    if (kindFilter !== "all" && !presentKinds.includes(kindFilter)) setKindFilter("all");
  }, [diff, kindFilter, presentKinds]);

  const visibleItems = useMemo(
    () => (kindFilter === "all" ? diff.items : diff.items.filter((it) => it.kind === kindFilter)),
    [diff.items, kindFilter],
  );

  const visibleIds = useMemo(() => visibleItems.map((it) => it.id), [visibleItems]);
  const visiblePickedCount = visibleItems.filter((it) => pickedSet.has(it.id)).length;

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {presentKinds.length > 1 && (
        <div className="flex shrink-0 flex-wrap items-center gap-1 border-b border-line bg-subtle/25 px-3 py-1.5">
          <button
            type="button"
            onClick={() => setKindFilter("all")}
            className={cx(
              "inline-flex h-6 items-center gap-1 rounded-md px-2 text-xs transition-colors",
              kindFilter === "all" ? "bg-accent/12 font-medium text-accent" : "text-muted hover:bg-subtle hover:text-ink",
            )}
          >
            <span>{t("sync.itemAll")}</span>
            <span className="text-[11px] opacity-75 tabular-nums">{diff.items.length}</span>
          </button>
          {presentKinds.map((k) => {
            const group = diff.items.filter((it) => it.kind === k);
            const onCount = group.filter((it) => pickedSet.has(it.id)).length;
            return (
              <button
                key={k}
                type="button"
                onClick={() => setKindFilter(k)}
                className={cx(
                  "inline-flex h-6 items-center gap-1 rounded-md px-2 text-xs transition-colors",
                  kindFilter === k ? "bg-accent/12 font-medium text-accent" : "text-muted hover:bg-subtle hover:text-ink",
                )}
              >
                {ITEM_ICON[k]}
                <span>{t(`sync.item.${k}`)}</span>
                <span className="text-[11px] opacity-75 tabular-nums">
                  {onCount}/{group.length}
                </span>
              </button>
            );
          })}
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-auto">
        <table className="w-full border-collapse text-left text-xs">
          <thead className="sticky top-0 z-10 border-b border-line bg-subtle text-[11px] font-medium text-muted">
            <tr>
              <th className="w-8 px-2.5 py-1.5 text-center">
                <input
                  type="checkbox"
                  className="accent-[var(--color-accent)]"
                  disabled={!selectable(diff) || !visibleIds.length}
                  checked={visibleIds.length > 0 && visiblePickedCount === visibleIds.length}
                  ref={(el) => {
                    if (el) el.indeterminate = visiblePickedCount > 0 && visiblePickedCount < visibleIds.length;
                  }}
                  onChange={() => onToggleItems(visibleIds, visiblePickedCount < visibleIds.length)}
                />
              </th>
              <th className="w-24 px-2 py-1.5 whitespace-nowrap">{t("sync.colKind")}</th>
              <th className="w-16 px-2 py-1.5 whitespace-nowrap">{t("sync.colAction")}</th>
              <th className="w-36 px-2 py-1.5 whitespace-nowrap">{t("sync.colName")}</th>
              <th className="px-2.5 py-1.5">{t("sync.sourceDdl")}</th>
              <th className="border-l border-line px-2.5 py-1.5">{t("sync.targetDdl")}</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-line/60">
            {visibleItems.map((it: TableItemDiff) => {
              const on = pickedSet.has(it.id);
              const active = highlightItemId === it.id;
              return (
                <tr
                  key={it.id}
                  onClick={() => selectable(diff) && onToggleItems([it.id], !on)}
                  className={cx(
                    "cursor-pointer align-top transition-colors hover:bg-subtle/60",
                    active && "bg-accent/8",
                    !on && "opacity-60",
                  )}
                >
                  <td className="px-2.5 py-2 text-center" onClick={(e) => e.stopPropagation()}>
                    <input
                      type="checkbox"
                      className="accent-[var(--color-accent)]"
                      disabled={!selectable(diff)}
                      checked={on}
                      onChange={() => onToggleItems([it.id], !on)}
                    />
                  </td>
                  <td className="px-2 py-2 whitespace-nowrap text-muted">
                    <span className="inline-flex items-center gap-1.5">
                      {ITEM_ICON[it.kind]}
                      <span>{t(`sync.item.${it.kind}`)}</span>
                    </span>
                  </td>
                  <td className="px-2 py-2 whitespace-nowrap">
                    <span className={cx("inline-flex rounded px-1.5 py-0.5 text-[11px] font-medium", STATUS_BADGE[it.status])}>
                      {t(`sync.action.${it.status}`)}
                    </span>
                  </td>
                  <td className="max-w-[11rem] px-2 py-2">
                    <div className="flex items-center gap-1">
                      <span className="truncate font-mono font-medium select-text" title={it.name || undefined}>
                        {it.name || t(`sync.item.${it.kind}`)}
                      </span>
                      {it.dataLoss && (
                        <span title={tm(it.dataLoss)} className="shrink-0 text-red-500">
                          <TriangleAlert size={12} />
                        </span>
                      )}
                    </div>
                  </td>
                  <td className="max-w-0 px-2.5 py-2 select-text" onClick={(e) => e.stopPropagation()}>
                    {it.sourceDef ? (
                      <div
                        className={cx(
                          "overflow-x-auto font-mono text-[11.5px] leading-4.5 whitespace-pre",
                          it.status === "create"
                            ? "text-emerald-700 dark:text-emerald-300"
                            : "text-ink",
                        )}
                      >
                        {it.sourceDef}
                      </div>
                    ) : (
                      <span className="text-muted/60">—</span>
                    )}
                    {it.dataLoss && on && (
                      <div className="mt-1 flex items-center gap-1 text-[11px] text-red-600 dark:text-red-400">
                        <TriangleAlert size={11} className="shrink-0" />
                        <span>{tm(it.dataLoss)}</span>
                      </div>
                    )}
                  </td>
                  <td className="max-w-0 border-l border-line px-2.5 py-2 select-text" onClick={(e) => e.stopPropagation()}>
                    {it.targetDef ? (
                      <div
                        className={cx(
                          "overflow-x-auto font-mono text-[11.5px] leading-4.5 whitespace-pre",
                          it.status === "drop" ? "text-red-700 dark:text-red-300" : "text-muted",
                        )}
                      >
                        {it.targetDef}
                      </div>
                    ) : (
                      <span className="text-muted/60">—</span>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/** 结构同步向导：选择源（连接或结构快照）和目标，比较并按对象或表内字段/索引等细项勾选，生成部署脚本后执行并自动复查。 */
export function SchemaSyncWizard({
  target: initial,
  profile: initialProfile,
  direct = false,
  sessionId,
  hidden = false,
  onMinimize,
  onRestore,
  onClose,
  onDone,
}: {
  /** 预选的源。目标连接不预选，由用户选择。 */
  target: ObjTarget | null;
  /** 打开后载入的配置。 */
  profile?: Profile<SchemaSyncConfig>;
  /** 载入配置后直接比较，停在确认执行的那一步。 */
  direct?: boolean;
  sessionId: string;
  hidden?: boolean;
  onMinimize?: () => void;
  onRestore?: () => void;
  onClose: () => void;
  onDone: (target: ObjTarget) => void;
}) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const db = useDb();
  const conns = useSqlConns();
  const { settings } = useSettings();

  const [step, setStep] = useState(0);
  const [srcMode, setSrcMode] = useState<"db" | "snapshot">("db");
  const [source, setSource] = useState<TransferEndpoint>(() => endpointOf(initial));
  const [snapshot, setSnapshot] = useState<SnapshotInfo | null>(null);
  const [target, setTarget] = useState<TransferEndpoint>(() => endpointOf(null));
  const [options, setOptions] = useState<SchemaCompareOptions>(DEFAULT_OPTIONS);
  const [kinds, setKinds] = useState<ObjectKind[]>(OBJECT_KINDS);
  const [progress, setProgress] = useState<SchemaReadProgress | null>(null);
  const [comparing, setComparing] = useState(false);
  const [planning, setPlanning] = useState(false);
  const [result, setResult] = useState<SchemaCompareResult | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  /** 仅当某张表只勾选了部分细项时记录已选细项 ID；全选时不存。 */
  const [pickedItems, setPickedItems] = useState<Record<string, string[]>>({});
  const [expandedTables, setExpandedTables] = useState<Set<string>>(new Set());
  const [collapsedKinds, setCollapsedKinds] = useState<Set<ObjectKind>>(new Set());
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("diff");
  const [search, setSearch] = useState("");
  const [focus, setFocus] = useState("");
  const [highlightItemId, setHighlightItemId] = useState("");
  const [detailTab, setDetailTab] = useState<"items" | "ddl">("items");
  const [previewOpen, setPreviewOpen] = useState(true);
  const [focusPlan, setFocusPlan] = useState<SchemaPlanResult | null>(null);
  const [script, setScript] = useState("");
  const [initialScript, setInitialScript] = useState("");
  const [planCounts, setPlanCounts] = useState({ statements: 0, drops: 0, losses: 0 });
  const [scriptVersion, setScriptVersion] = useState(0);
  const [goOn, setGoOn] = useState(false);
  const [running, setRunning] = useState(false);
  const [runTotal, setRunTotal] = useState(0);
  const [runRows, setRunRows] = useState<Extract<SchemaRunEvent, { type: "stmt" }>[]>([]);
  const [runResult, setRunResult] = useState<SchemaRunResult | null>(null);
  const [after, setAfter] = useState<SchemaCompareResult | null>(null);
  const [confirm, setConfirm] = useState<"loss" | "production" | null>(null);
  const [snapSaving, setSnapSaving] = useState(false);
  const task = useRef<string | null>(null);
  const stmtRef = useRef<Extract<SchemaRunEvent, { type: "stmt" }>[]>([]);
  /** 直接运行：配置载入且两端可用后自动比较，只触发一次。 */
  const pendingDirect = useRef(false);
  const directStarted = useRef(false);
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;
  const [profile, setProfile] = useState<Profile<SchemaSyncConfig> | null>(null);
  const [profiles, setProfiles] = useState<Profile<SchemaSyncConfig>[]>([]);
  const [naming, setNaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const runEnd = useRef<HTMLDivElement>(null);

  const resultId = result?.id;
  useEffect(
    () => () => {
      if (resultId) schemaSyncApi.close(resultId).catch(() => {});
    },
    [resultId],
  );

  const srcConn = srcMode === "db" ? conns.find((c) => c.id === source.connId) : undefined;
  const dstConn = conns.find((c) => c.id === target.connId);
  const endReady = (c: typeof dstConn, e: TransferEndpoint) => !!c && !!e.database && (!c.caps.schemas || !!e.schema);
  const srcReady = srcMode === "db" ? endReady(srcConn, source) : !!snapshot;
  const dstReady = endReady(dstConn, target);
  const srcKind = srcMode === "db" ? srcConn?.kind : snapshot?.kind;
  const activeKind = result?.kind ?? srcKind ?? dstConn?.kind ?? "mysql";
  const kindMismatch = !!srcKind && !!dstConn && srcKind !== dstConn.kind;
  const dstConns = useMemo(
    () => conns.filter((c) => !srcKind || c.kind === srcKind || c.id === target.connId),
    [conns, srcKind, target.connId],
  );
  const canCompare = srcReady && dstReady && !kindMismatch && kinds.length > 0;
  const dstTarget: ObjTarget | null = dstConn ? { conn: dstConn, database: target.database, schema: target.schema } : null;
  const busy = comparing || running || snapSaving;

  const diffs = result?.diffs ?? [];
  const selectableDiffs = useMemo(() => diffs.filter(selectable), [diffs]);
  const selected = useMemo(() => diffs.filter((d) => checked.has(diffId(d)) && selectable(d)), [diffs, checked]);
  const focused = diffs.find((d) => diffId(d) === focus);
  const count = (s: DiffStatus) => diffs.filter((d) => d.status === s).length;
  const diffTotal = diffs.filter((d) => d.status !== "same").length;

  const filteredDiffs = useMemo(() => {
    const q = search.trim().toLowerCase();
    return diffs.filter((d) => {
      if (statusFilter === "diff" ? d.status === "same" : d.status !== statusFilter) return false;
      if (!q) return true;
      if (d.name.toLowerCase().includes(q) || objLabel(d).toLowerCase().includes(q) || d.table.toLowerCase().includes(q)) {
        return true;
      }
      return d.items.some(
        (it) =>
          it.name.toLowerCase().includes(q) ||
          it.sourceDef.toLowerCase().includes(q) ||
          it.targetDef.toLowerCase().includes(q),
      );
    });
  }, [diffs, statusFilter, search]);

  const reloadProfiles = () => profileApi.list<SchemaSyncConfig>("structureSync").then(setProfiles).catch(toast.error);
  useEffect(() => {
    reloadProfiles();
  }, []);

  useEffect(() => {
    runEnd.current?.scrollIntoView({ block: "nearest" });
  }, [runRows.length]);

  /** 当前聚焦对象在右侧底部的实时 SQL 与风险预览（精确反映表内细项勾选状态）。 */
  const focusChecked = focused ? checked.has(diffId(focused)) : false;
  const focusSubKey = focused ? (pickedItems[diffId(focused)] ?? []).join("\0") : "";
  useEffect(() => {
    if (step !== 1 || !resultId || !focused || focused.status === "same") {
      setFocusPlan(null);
      return;
    }
    if (!focusChecked) {
      setFocusPlan({
        script: "",
        preview: "",
        statements: 0,
        notes: [],
        dataLoss: [],
        error: focused.error,
        drops: 0,
        losses: 0,
      });
      return;
    }
    let cancelled = false;
    const sel = buildSelections([focused], checked, pickedItems);
    if (!sel.length) {
      setFocusPlan(null);
      return;
    }
    schemaSyncApi
      .plan(resultId, sel)
      .then((p) => {
        if (!cancelled) setFocusPlan(p);
      })
      .catch(() => {
        if (!cancelled) setFocusPlan(null);
      });
    return () => {
      cancelled = true;
    };
  }, [step, resultId, focused, focusChecked, focusSubKey]);

  const copyText = async (text: string) => {
    if (!text) return;
    try {
      await writeText(text);
      toast.success(t("common.copied"));
    } catch (e) {
      toast.error(e);
    }
  };

  const swapEndpoints = () => {
    if (srcMode !== "db") return;
    const prevSrc = source;
    const prevDst = target;
    setSource(prevDst);
    setTarget(prevSrc);
  };

  const applyTablePickedSet = (
    d: ObjectDiff,
    nextSet: Set<string>,
    nextChecked: Set<string>,
    nextPicked: Record<string, string[]>,
  ) => {
    const id = diffId(d);
    if (nextSet.size === 0) {
      nextChecked.delete(id);
      delete nextPicked[id];
    } else if (nextSet.size >= d.items.length) {
      nextChecked.add(id);
      delete nextPicked[id];
    } else {
      nextChecked.add(id);
      nextPicked[id] = d.items.filter((it) => nextSet.has(it.id)).map((it) => it.id);
    }
  };

  const toggleObjectList = (objs: ObjectDiff[], on: boolean) => {
    const nextChecked = new Set(checked);
    const nextPicked = { ...pickedItems };
    for (const d of objs) {
      if (!selectable(d)) continue;
      const id = diffId(d);
      if (on) nextChecked.add(id);
      else nextChecked.delete(id);
      delete nextPicked[id];
    }
    setChecked(nextChecked);
    setPickedItems(nextPicked);
  };

  const toggleTableItems = (d: ObjectDiff, itemIds: string[], on: boolean) => {
    if (!selectable(d) || !d.items.length) return;
    const id = diffId(d);
    const cur = getPickedSet(d, checked.has(id), pickedItems);
    const resolved = resolveTableItemSelection(d, cur, itemIds, on);
    const nextChecked = new Set(checked);
    const nextPicked = { ...pickedItems };
    applyTablePickedSet(d, resolved, nextChecked, nextPicked);
    setChecked(nextChecked);
    setPickedItems(nextPicked);
  };

  const applyPreset = (
    mode:
      | "default"
      | "safe"
      | "all"
      | "none"
      | "columnsOnly"
      | "indexesAndFks"
      | "uncheckIndexes"
      | "uncheckForeignKeys"
      | "uncheckChecksAndOptions",
  ) => {
    if (mode === "default") {
      setChecked(defaultChecked(diffs));
      setPickedItems({});
      return;
    }
    if (mode === "all") {
      setChecked(new Set(selectableDiffs.map(diffId)));
      setPickedItems({});
      return;
    }
    if (mode === "none") {
      setChecked(new Set());
      setPickedItems({});
      return;
    }

    const nextChecked = new Set(checked);
    const nextPicked = { ...pickedItems };

    if (mode === "safe") {
      nextChecked.clear();
      for (const k of Object.keys(nextPicked)) delete nextPicked[k];
      for (const d of selectableDiffs) {
        if (d.status === "drop" || d.error || (d.items.length === 0 && d.dataLoss.length > 0)) continue;
        if (!d.items.length) {
          nextChecked.add(diffId(d));
          continue;
        }
        const allIds = new Set(d.items.map((it) => it.id));
        const unsafe = d.items
          .filter((it) => it.dataLoss !== null || (it.kind === "column" && it.status === "drop"))
          .map((it) => it.id);
        const safeSet = unsafe.length ? resolveTableItemSelection(d, allIds, unsafe, false) : allIds;
        applyTablePickedSet(d, safeSet, nextChecked, nextPicked);
      }
    } else if (mode === "columnsOnly") {
      for (const d of selectableDiffs) {
        if (!d.items.length) continue;
        const targetIds = d.items.filter((it) => it.kind === "column" || it.kind === "primaryKey").map((it) => it.id);
        const resolved = resolveTableItemSelection(d, new Set(), targetIds, true);
        applyTablePickedSet(d, resolved, nextChecked, nextPicked);
      }
    } else if (mode === "indexesAndFks") {
      for (const d of selectableDiffs) {
        if (!d.items.length) continue;
        const targetIds = d.items.filter((it) => it.kind === "index" || it.kind === "foreignKey").map((it) => it.id);
        const resolved = targetIds.length ? resolveTableItemSelection(d, new Set(), targetIds, true) : new Set<string>();
        applyTablePickedSet(d, resolved, nextChecked, nextPicked);
      }
    } else {
      const dropKinds: TableItemKind[] =
        mode === "uncheckIndexes"
          ? ["index"]
          : mode === "uncheckForeignKeys"
            ? ["foreignKey"]
            : ["check", "option"];
      for (const d of selectableDiffs) {
        const id = diffId(d);
        if (!d.items.length || !nextChecked.has(id)) continue;
        const cur = getPickedSet(d, true, nextPicked);
        const removeIds = d.items.filter((it) => dropKinds.includes(it.kind)).map((it) => it.id);
        if (!removeIds.length) continue;
        const resolved = resolveTableItemSelection(d, cur, removeIds, false);
        applyTablePickedSet(d, resolved, nextChecked, nextPicked);
      }
    }

    setChecked(nextChecked);
    setPickedItems(nextPicked);
  };

  const buildConfig = (): SchemaSyncConfig => ({
    source: srcMode === "db" ? { ...source, snapshot: "" } : { connId: "", database: "", schema: "", snapshot: snapshot?.path ?? "" },
    target,
    options,
    kinds,
  });

  /** 比较并更新结果；出错或停止时返回 null。 */
  const compareNow = async (): Promise<SchemaCompareResult | null> => {
    if (srcMode === "db" && !(await db.open(source.connId))) return null;
    if (!(await db.open(target.connId))) return null;
    const id = transferApi.newTask();
    task.current = id;
    setComparing(true);
    setProgress(null);
    try {
      const r = await schemaSyncApi.compare(id, buildConfig(), setProgress);
      if (r.cancelled) {
        schemaSyncApi.close(r.id).catch(() => {});
        toast.info(t("transfer.cancelled"));
        return null;
      }
      setResult(r);
      setChecked(defaultChecked(r.diffs));
      setPickedItems({});
      setHighlightItemId("");
      const alterTables = r.diffs.filter((d) => d.status === "alter" && d.items.length > 0);
      setExpandedTables(new Set(alterTables.length <= 8 ? alterTables.map(diffId) : alterTables.slice(0, 3).map(diffId)));
      const hasAnyDiff = r.diffs.some((d) => d.status !== "same");
      setStatusFilter(hasAnyDiff ? "diff" : "same");
      const first = r.diffs.find((d) => d.status !== "same") ?? r.diffs[0];
      setFocus((f) => {
        const nextFocus = r.diffs.some((d) => diffId(d) === f) ? f : first ? diffId(first) : "";
        const nextObj = r.diffs.find((d) => diffId(d) === nextFocus);
        if (nextObj) setDetailTab(nextObj.items.length > 0 ? "items" : "ddl");
        return nextFocus;
      });
      return r;
    } catch (e) {
      toast.error(e);
      return null;
    } finally {
      task.current = null;
      setComparing(false);
      setProgress(null);
    }
  };

  const compare = async () => {
    setAfter(null);
    setRunResult(null);
    setRunRows([]);
    if (await compareNow()) setStep(1);
  };

  const toScript = async () => {
    if (!result) return;
    setPlanning(true);
    try {
      const selections = buildSelections(diffs, checked, pickedItems);
      const planned = await schemaSyncApi.plan(result.id, selections);
      if (planned.error && !planned.script.trim()) {
        toast.error(tm(planned.error));
        return;
      }
      setScript(planned.script);
      setInitialScript(planned.script);
      setPlanCounts({ statements: planned.statements, drops: planned.drops, losses: planned.losses });
      setScriptVersion((v) => v + 1);
      setRunResult(null);
      setRunRows([]);
      setAfter(null);
      setStep(2);
    } catch (e) {
      toast.error(e);
    } finally {
      setPlanning(false);
    }
  };

  const scriptLog = (rows: Extract<SchemaRunEvent, { type: "stmt" }>[]) =>
    rows
      .map((e) => {
        const lines = [e.sql];
        if (e.error) lines.push(errorMessage(e.error));
        return lines.join("\n");
      })
      .join("\n\n");

  const remember = (startedAt: number, status: RunStatus, rowsN: number, errors: number, elapsedMs: number, text: string, thrown: boolean) => {
    const name = profile?.name || t("sync.title");
    void runLogApi
      .add({
        startedAt,
        elapsedMs,
        kind: "structureSync",
        profileName: profile?.name ?? "",
        source: srcMode === "db" ? endpointText(source, conns) : fileName(snapshot?.path ?? ""),
        target: endpointText(target, conns),
        result: status,
        rows: rowsN,
        errors,
        log: text,
      })
      .catch(toast.error);
    if (!hiddenRef.current || thrown) return;
    if (status === "success") toast.success(t("run.finished", { name }));
    else if (status === "stopped") toast.info(t("run.finishedStopped", { name }));
    else toast.error(t("run.finishedFailed", { name }));
  };

  const run = async () => {
    setConfirm(null);
    if (!(await db.open(target.connId))) return;
    const id = transferApi.newTask();
    task.current = id;
    const startedAt = Date.now();
    setRunning(true);
    setRunTotal(0);
    stmtRef.current = [];
    setRunRows([]);
    setRunResult(null);
    setAfter(null);
    try {
      const r = await schemaSyncApi.run(id, { ...target, script, continueOnError: goOn }, (e) => {
        if (e.type === "plan") setRunTotal(e.total);
        else
          setRunRows((l) => {
            const next = [...l, e];
            stmtRef.current = next;
            return next;
          });
      });
      setRunResult(r);
      remember(
        startedAt,
        r.cancelled ? "stopped" : r.errors > 0 ? "failed" : "success",
        r.statements,
        r.errors,
        r.elapsedMs,
        scriptLog(stmtRef.current),
        false,
      );
      if (dstTarget) onDone(dstTarget);
      if (r.cancelled) return;
      task.current = null;
      setRunning(false);
      setAfter(await compareNow());
    } catch (e) {
      toast.error(e);
      remember(startedAt, "failed", stmtRef.current.length, 1, Date.now() - startedAt, scriptLog(stmtRef.current) || errorMessage(e), true);
    } finally {
      task.current = null;
      setRunning(false);
    }
  };

  const drops = planCounts.drops;
  const losses = planCounts.losses;
  const startRun = () => (drops || losses ? setConfirm("loss") : dstConn?.production ? setConfirm("production") : run());

  const saveScript = async () => {
    try {
      const path = await fileApi.saveSql(null, `sync-${fileStamp(Date.now())}`, script);
      if (path) toast.success(t("sync.scriptSaved", { file: fileName(path) }));
    } catch (e) {
      toast.error(e);
    }
  };

  const pickSnapshot = async () => {
    try {
      const info = await schemaSyncApi.pickSnapshot();
      if (info) setSnapshot(info);
    } catch (e) {
      toast.error(e);
    }
  };

  const saveSnapshot = async () => {
    if (!srcReady || srcMode !== "db" || !(await db.open(source.connId))) return;
    try {
      const name = [srcConn?.name, srcConn?.caps.databases ? source.database : "", source.schema, fileStamp(Date.now())].filter(Boolean).join("-");
      const path = await schemaSyncApi.pickSnapshotSave(name);
      if (!path) return;
      const id = transferApi.newTask();
      task.current = id;
      setSnapSaving(true);
      const info = await schemaSyncApi.saveSnapshot(id, { ...source, path }, setProgress);
      if (info) toast.success(t("sync.snapshotSaved", { file: fileName(info.path) }));
      else toast.info(t("transfer.cancelled"));
    } catch (e) {
      toast.error(e);
    } finally {
      task.current = null;
      setSnapSaving(false);
      setProgress(null);
    }
  };

  const loadProfile = async (p: Profile<SchemaSyncConfig>, quiet = false) => {
    const c = p.config;
    const src = keepConn(c.source, conns);
    const dst = keepConn(c.target, conns);
    const missing = src !== c.source || dst !== c.target;
    if (missing) toast.error(t("profile.connMissing"));
    else if (!quiet) toast.success(t("profile.loaded", { name: p.name }));
    let snapshotOk = !c.source.snapshot;
    if (!c.source.snapshot) {
      setSrcMode("db");
      setSource({ connId: src.connId, database: src.database, schema: src.schema });
    } else {
      setSrcMode("snapshot");
      try {
        setSnapshot(await schemaSyncApi.snapshotInfo(c.source.snapshot));
        snapshotOk = true;
      } catch (e) {
        setSnapshot(null);
        toast.error(e);
      }
    }
    setTarget(dst);
    setOptions({ ...DEFAULT_OPTIONS, ...c.options });
    setKinds(c.kinds.length ? c.kinds : OBJECT_KINDS);
    setProfile(p);
    setResult(null);
    setStep(0);
    pendingDirect.current = direct && quiet && !missing && snapshotOk;
  };

  useEffect(() => {
    if (!pendingDirect.current || directStarted.current) return;
    if (!srcReady || !dstReady || kindMismatch) {
      if (profile && pendingDirect.current) {
        directStarted.current = true;
        pendingDirect.current = false;
      }
      return;
    }
    directStarted.current = true;
    pendingDirect.current = false;
    void (async () => {
      const r = await compareNow();
      if (!r) return;
      const initChecked = defaultChecked(r.diffs);
      const selections = buildSelections(r.diffs, initChecked, {});
      try {
        const planned = await schemaSyncApi.plan(r.id, selections);
        setScript(planned.script);
        setInitialScript(planned.script);
        setPlanCounts({ statements: planned.statements, drops: planned.drops, losses: planned.losses });
        setScriptVersion((v) => v + 1);
        setRunResult(null);
        setRunRows([]);
        setAfter(null);
        setStep(2);
      } catch (e) {
        toast.error(e);
        setStep(1);
      }
    })();
  }, [srcReady, dstReady, kindMismatch, source.connId, source.database, source.schema, target.connId, target.database, target.schema, snapshot?.path, profile]);

  useEffect(() => {
    if (initialProfile) loadProfile(initialProfile, true);
  }, []);

  const saveProfile = async (name: string, id: string) => {
    setNaming(null);
    try {
      const p = await profileApi.save<SchemaSyncConfig>({ id, name, kind: "structureSync", updatedAt: 0, config: buildConfig() });
      setProfile(p);
      toast.success(t("profile.saved", { name: p.name }));
      reloadProfiles();
    } catch (e) {
      toast.error(e);
    }
  };

  const deleteProfile = async () => {
    setDeleting(false);
    if (!profile) return;
    try {
      await profileApi.remove(profile.id);
      setProfile(null);
      reloadProfiles();
    } catch (e) {
      toast.error(e);
    }
  };

  const setOpt = <K extends keyof SchemaCompareOptions>(k: K, v: SchemaCompareOptions[K]) => setOptions((o) => ({ ...o, [k]: v }));
  const caps = dstConn?.caps;
  const progressText =
    progress && t("sync.reading", { side: t(`sync.side.${progress.side}`), done: progress.done, total: progress.total, object: progress.object });

  const sourceLabel = srcMode === "db" ? endpointText(source, conns) : fileName(snapshot?.path ?? "");
  const targetLabel = endpointText(target, conns);

  let body: ReactNode;
  if (step === 0) {
    const showPartitions = (srcKind ?? dstConn?.kind) !== "sqlite";
    const allKindsOn = kinds.length === OBJECT_KINDS.length;
    body = (
      <div className="flex flex-col gap-4">
        <div className="grid grid-cols-[1fr_auto_1fr] items-stretch gap-3">
          <section className="flex flex-col gap-3 rounded-xl border border-line bg-subtle/20 p-3.5">
            <div className="flex min-h-[34px] items-center justify-between gap-2">
              <span className="text-sm font-medium">{t("transfer.source")}</span>
              <div className="flex items-center gap-1.5">
                {srcMode === "db" && (
                  <Button
                    size="sm"
                    variant="ghost"
                    icon={<Camera size={13} />}
                    disabled={!srcReady || busy}
                    onClick={saveSnapshot}
                  >
                    {t("sync.saveSnapshot")}
                  </Button>
                )}
                <Segmented
                  value={srcMode}
                  onChange={setSrcMode}
                  options={[
                    { value: "db", label: t("sync.sourceDb") },
                    { value: "snapshot", label: t("sync.sourceSnapshot") },
                  ]}
                />
              </div>
            </div>
            {srcMode === "db" ? (
              <EndPicker value={source} conns={conns} peer={target} onChange={(p) => setSource((s) => ({ ...s, ...p }))} />
            ) : (
              <Field label={t("sync.snapshotFile")}>
                <FilePicker path={snapshot?.path ?? ""} onPick={pickSnapshot} />
                {snapshot && (
                  <span className="mt-1 text-xs text-muted">
                    {t("sync.snapshotInfo", {
                      kind: KIND_LABEL[snapshot.kind],
                      name: [snapshot.database, snapshot.schema].filter(Boolean).join(" · "),
                      time: formatDateTime(snapshot.createdAt),
                      tables: formatNumber(snapshot.tables),
                      objects: formatNumber(snapshot.objects),
                    })}
                  </span>
                )}
              </Field>
            )}
          </section>
          <div className="flex items-center justify-center">
            {srcMode === "db" ? (
              <IconButton label={t("sync.swapEnds")} size="md" onClick={swapEndpoints}>
                <ArrowLeftRight size={16} />
              </IconButton>
            ) : (
              <ArrowRight size={16} className="text-muted" />
            )}
          </div>
          <section className="flex flex-col gap-3 rounded-xl border border-line bg-subtle/20 p-3.5">
            <div className="flex min-h-[34px] items-center justify-between gap-2">
              <span className="text-sm font-medium">{t("transfer.target")}</span>
              {dstConn?.readOnly && <Tag>{t("conn.readOnly")}</Tag>}
            </div>
            <EndPicker
              value={target}
              conns={dstConns}
              peer={srcMode === "db" ? source : { connId: "", database: snapshot?.database ?? "", schema: snapshot?.schema ?? "" }}
              follow
              onChange={(p) => setTarget((s) => ({ ...s, ...p }))}
            />
          </section>
        </div>

        {kindMismatch && <div className="text-xs text-red-600 dark:text-red-400">{t("err.syncKindMismatch")}</div>}

        <div className="rounded-xl border border-line px-3.5 py-3">
          <div className="mb-2.5 flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-muted">{t("sync.kinds")}</span>
            <button
              type="button"
              onClick={() => setKinds(allKindsOn ? [] : OBJECT_KINDS)}
              className="text-xs text-accent hover:underline"
            >
              {t(allKindsOn ? "filter.clearAll" : "transfer.selectAll")}
            </button>
          </div>
          <div className="flex flex-wrap gap-2">
            {OBJECT_KINDS.map((k) => {
              const active = kinds.includes(k);
              return (
                <button
                  key={k}
                  type="button"
                  onClick={() => setKinds((l) => (l.includes(k) ? l.filter((x) => x !== k) : OBJECT_KINDS.filter((x) => x === k || l.includes(x))))}
                  className={cx(
                    "inline-flex h-7.5 items-center gap-1.5 rounded-lg border px-2.5 text-xs transition-colors",
                    active ? "border-accent/55 bg-accent/10 font-medium text-ink" : "border-line text-muted hover:bg-subtle hover:text-ink",
                  )}
                >
                  <ObjectIcon kind={k} />
                  <span>{t(`obj.kind.${k}`)}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="grid grid-cols-2 gap-3.5">
          <div className="flex flex-col gap-2.5 rounded-xl border border-line p-3.5">
            <div className="text-xs font-medium text-muted">{t("sync.optGroupItems")}</div>
            <SwitchRow title={t("sync.opt.primaryKey")} checked={options.primaryKey} onChange={(v) => setOpt("primaryKey", v)} />
            <SwitchRow title={t("sync.opt.indexes")} checked={options.indexes} onChange={(v) => setOpt("indexes", v)} />
            <SwitchRow title={t("sync.opt.foreignKeys")} checked={options.foreignKeys} onChange={(v) => setOpt("foreignKeys", v)} />
            <SwitchRow title={t("sync.opt.checks")} checked={options.checks} onChange={(v) => setOpt("checks", v)} />
            {showPartitions && (
              <SwitchRow title={t("sync.opt.partitions")} checked={options.partitions} onChange={(v) => setOpt("partitions", v)} />
            )}
            <SwitchRow
              title={t("sync.opt.tableOptions")}
              desc={t("sync.opt.tableOptionsDesc")}
              checked={options.tableOptions}
              onChange={(v) => setOpt("tableOptions", v)}
            />
            {(caps?.tableOptions ?? true) && (
              <SwitchRow title={t("sync.opt.autoIncrement")} checked={options.autoIncrement} onChange={(v) => setOpt("autoIncrement", v)} />
            )}
          </div>
          <div className="flex flex-col gap-2.5 rounded-xl border border-line p-3.5">
            <div className="text-xs font-medium text-muted">{t("sync.optGroupRules")}</div>
            {(caps?.comments ?? true) && (
              <SwitchRow title={t("sync.opt.comments")} checked={options.comments} onChange={(v) => setOpt("comments", v)} />
            )}
            {(caps?.charset ?? true) && (
              <SwitchRow title={t("sync.opt.charset")} checked={options.charset} onChange={(v) => setOpt("charset", v)} />
            )}
            <SwitchRow title={t("sync.opt.ignoreCase")} checked={options.ignoreCase} onChange={(v) => setOpt("ignoreCase", v)} />
            <SwitchRow
              title={t("sync.opt.ignoreWhitespace")}
              desc={t("sync.opt.ignoreWhitespaceDesc")}
              checked={options.ignoreWhitespace}
              onChange={(v) => setOpt("ignoreWhitespace", v)}
            />
          </div>
        </div>

        {dstTarget && <ProductionWarning target={dstTarget} />}
      </div>
    );
  } else if (step === 1) {
    const visibleSelectable = filteredDiffs.filter(selectable);
    const visibleAllCount = visibleSelectable.filter((d) => objectCheckState(d, checked, pickedItems) === "all").length;
    const visibleAnyCount = visibleSelectable.filter((d) => objectCheckState(d, checked, pickedItems) !== "none").length;
    const expandableVisible = filteredDiffs.filter((d) => d.items.length > 0);
    const allExpanded = expandableVisible.length > 0 && expandableVisible.every((d) => expandedTables.has(diffId(d)));

    const filterPills: { key: StatusFilter; label: string; count: number; dot?: string }[] = [
      { key: "diff", label: t("sync.filterAllDiff"), count: diffTotal },
      { key: "alter", label: t("sync.status.alter"), count: count("alter"), dot: "bg-amber-500" },
      { key: "create", label: t("sync.status.create"), count: count("create"), dot: "bg-emerald-500" },
      { key: "drop", label: t("sync.status.drop"), count: count("drop"), dot: "bg-red-500" },
      { key: "same", label: t("sync.status.same"), count: count("same"), dot: "bg-muted" },
    ];

    const focusedHasItems = !!focused && focused.items.length > 0;
    const activeDetailTab = focusedHasItems ? detailTab : "ddl";
    const focusedPickedSet = focused ? getPickedSet(focused, checked.has(diffId(focused)), pickedItems) : new Set<string>();
    const activeError: I18nMsg | null = focusPlan ? focusPlan.error : (focused?.error ?? null);
    const activeLosses: I18nMsg[] = focusPlan ? focusPlan.dataLoss : (focused?.dataLoss ?? []);
    const activeNotes: I18nMsg[] = focusPlan ? focusPlan.notes : (focused?.notes ?? []);

    body = (
      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1">
            {filterPills
              .filter((p) => p.key === "diff" || p.count > 0 || statusFilter === p.key)
              .map((p) => {
                const active = statusFilter === p.key;
                return (
                  <button
                    key={p.key}
                    type="button"
                    onClick={() => setStatusFilter(p.key)}
                    className={cx(
                      "inline-flex h-7 items-center gap-1.5 rounded-lg border px-2.5 text-xs transition-colors",
                      active
                        ? "border-accent/50 bg-accent/10 font-medium text-ink"
                        : "border-line bg-surface text-muted hover:bg-subtle hover:text-ink",
                    )}
                  >
                    {p.dot && <span className={cx("size-1.5 rounded-full", p.dot)} />}
                    <span>{p.label}</span>
                    <span className="text-[11px] opacity-75 tabular-nums">{p.count}</span>
                  </button>
                );
              })}
          </div>

          <div className="flex items-center gap-2">
            <div className="relative w-52">
              <Search size={13} className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
              <input
                type="text"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder={t("sync.searchPlaceholder")}
                className="h-7 w-full rounded-lg border border-line bg-surface pr-7 pl-7 text-xs outline-none focus:border-accent"
              />
              {search && (
                <button
                  type="button"
                  onClick={() => setSearch("")}
                  className="absolute top-1/2 right-2 -translate-y-1/2 text-muted hover:text-ink"
                >
                  <X size={12} />
                </button>
              )}
            </div>
            <Menu
              trigger={(open) => (
                <Button size="sm" icon={<ListChecks size={13} />} onClick={open}>
                  {t("sync.batchSelect")}
                  <ChevronDown size={12} className="text-muted" />
                </Button>
              )}
              items={[
                { label: t("sync.selectDefault"), onClick: () => applyPreset("default") },
                { label: t("sync.selectSafe"), onClick: () => applyPreset("safe") },
                { label: t("sync.selectAll"), onClick: () => applyPreset("all") },
                { label: t("sync.selectNone"), onClick: () => applyPreset("none") },
                { label: t("sync.selectColumnsOnly"), divider: true, onClick: () => applyPreset("columnsOnly") },
                { label: t("sync.selectIndexesAndFks"), onClick: () => applyPreset("indexesAndFks") },
                { label: t("sync.uncheckIndexes"), divider: true, onClick: () => applyPreset("uncheckIndexes") },
                { label: t("sync.uncheckForeignKeys"), onClick: () => applyPreset("uncheckForeignKeys") },
                { label: t("sync.uncheckChecksAndOptions"), onClick: () => applyPreset("uncheckChecksAndOptions") },
              ]}
            />
          </div>
        </div>

        <div className="grid h-[min(34rem,calc(100vh-15.5rem))] min-h-[24rem] grid-cols-[22.5rem_1fr] gap-3.5">
          {/* 左侧：按对象类型分组 + 表内细项树 */}
          <div className="flex min-h-0 flex-col overflow-hidden rounded-xl border border-line bg-surface">
            <div className="flex h-8.5 shrink-0 items-center gap-2 border-b border-line bg-subtle/40 px-2.5 text-xs">
              <input
                type="checkbox"
                className="accent-[var(--color-accent)]"
                disabled={!visibleSelectable.length}
                checked={visibleSelectable.length > 0 && visibleAllCount === visibleSelectable.length}
                ref={(el) => {
                  if (el) el.indeterminate = visibleAnyCount > 0 && visibleAllCount < visibleSelectable.length;
                }}
                onChange={() => toggleObjectList(visibleSelectable, visibleAllCount < visibleSelectable.length)}
              />
              <span className="min-w-0 flex-1 truncate text-muted tabular-nums">
                {diffs.every((d) => d.status === "same")
                  ? t("sync.allSame")
                  : t("sync.selectedSummary", {
                      n: selected.length,
                      total: selectableDiffs.length,
                      time: formatDuration(result?.elapsedMs ?? 0),
                    })}
              </span>
              {expandableVisible.length > 0 && (
                <IconButton
                  label={t(allExpanded ? "sync.collapseTables" : "sync.expandTables")}
                  size="sm"
                  className="!size-6"
                  onClick={() =>
                    setExpandedTables((prev) => {
                      const next = new Set(prev);
                      for (const d of expandableVisible) {
                        if (allExpanded) next.delete(diffId(d));
                        else next.add(diffId(d));
                      }
                      return next;
                    })
                  }
                >
                  {allExpanded ? <ChevronsDownUp size={13} /> : <ChevronsUpDown size={13} />}
                </IconButton>
              )}
            </div>

            <div className="min-h-0 flex-1 overflow-y-auto py-1 select-none">
              {!filteredDiffs.length ? (
                <div className="px-3 py-6 text-center text-xs text-muted">
                  {diffs.every((d) => d.status === "same") && !search ? t("sync.allSame") : t("sync.noMatch")}
                </div>
              ) : (
                OBJECT_KINDS.filter((k) => filteredDiffs.some((d) => d.kind === k)).map((k) => {
                  const group = filteredDiffs.filter((d) => d.kind === k);
                  const groupSel = group.filter(selectable);
                  const groupAll = groupSel.filter((d) => objectCheckState(d, checked, pickedItems) === "all").length;
                  const groupAny = groupSel.filter((d) => objectCheckState(d, checked, pickedItems) !== "none").length;
                  const kindOpen = !collapsedKinds.has(k);
                  return (
                    <div key={k} className="mb-0.5">
                      <div className="flex h-7 items-center gap-1.5 px-2 text-xs font-medium">
                        <button
                          type="button"
                          className="text-muted hover:text-ink"
                          onClick={() =>
                            setCollapsedKinds((prev) => {
                              const next = new Set(prev);
                              if (!next.delete(k)) next.add(k);
                              return next;
                            })
                          }
                        >
                          {kindOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                        </button>
                        <input
                          type="checkbox"
                          className="accent-[var(--color-accent)]"
                          disabled={!groupSel.length}
                          checked={groupSel.length > 0 && groupAll === groupSel.length}
                          ref={(el) => {
                            if (el) el.indeterminate = groupAny > 0 && groupAll < groupSel.length;
                          }}
                          onChange={() => toggleObjectList(groupSel, groupAll < groupSel.length)}
                        />
                        <ObjectIcon kind={k} />
                        <span className="min-w-0 flex-1 truncate">{t(`obj.kind.${k}`)}</span>
                        <span className="text-[11px] font-normal text-muted tabular-nums">{group.length}</span>
                      </div>

                      {kindOpen &&
                        group.map((d) => {
                          const id = diffId(d);
                          const hasItems = d.items.length > 0;
                          const q = search.trim().toLowerCase();
                          const matchedSubItems =
                            hasItems && q
                              ? d.items.some(
                                  (it) =>
                                    it.name.toLowerCase().includes(q) ||
                                    it.sourceDef.toLowerCase().includes(q) ||
                                    it.targetDef.toLowerCase().includes(q),
                                )
                              : false;
                          const tableOpen = hasItems && (expandedTables.has(id) || matchedSubItems);
                          const state = objectCheckState(d, checked, pickedItems);
                          const pickedSet = getPickedSet(d, checked.has(id), pickedItems);
                          return (
                            <div key={id}>
                              <div
                                className={cx(
                                  "flex h-7 cursor-pointer items-center gap-1.5 pr-2 pl-5 text-xs hover:bg-subtle",
                                  focus === id && !highlightItemId && "bg-accent/10",
                                )}
                                onClick={() => {
                                  setFocus(id);
                                  setHighlightItemId("");
                                  if (d.items.length > 0 && d.status === "alter") setDetailTab("items");
                                }}
                              >
                                {hasItems ? (
                                  <button
                                    type="button"
                                    className="flex size-4 shrink-0 items-center justify-center rounded text-muted hover:bg-subtle hover:text-ink"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      setExpandedTables((prev) => {
                                        const next = new Set(prev);
                                        if (!next.delete(id)) next.add(id);
                                        return next;
                                      });
                                    }}
                                  >
                                    {tableOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                                  </button>
                                ) : (
                                  <span className="size-4 shrink-0" />
                                )}
                                <input
                                  type="checkbox"
                                  className="accent-[var(--color-accent)]"
                                  disabled={!selectable(d)}
                                  checked={state === "all"}
                                  ref={(el) => {
                                    if (el) el.indeterminate = state === "some";
                                  }}
                                  onClick={(e) => e.stopPropagation()}
                                  onChange={() => toggleObjectList([d], state !== "all")}
                                />
                                <span className={cx("w-3 shrink-0 text-center font-mono text-[11px] font-bold", STATUS_COLOR[d.status])}>
                                  {STATUS_MARK[d.status]}
                                </span>
                                <span className="min-w-0 flex-1 truncate font-mono text-xs" title={objLabel(d)}>
                                  {objLabel(d)}
                                </span>
                                {d.table && <span className="max-w-20 truncate text-[11px] text-muted">{d.table}</span>}
                                {hasItems && d.status !== "same" && (
                                  <span
                                    className={cx(
                                      "rounded px-1 text-[10px] leading-4 tabular-nums",
                                      state === "some" ? "bg-accent/15 font-medium text-accent" : "text-muted",
                                    )}
                                  >
                                    {state === "some" ? `${pickedSet.size}/${d.items.length}` : d.items.length}
                                  </span>
                                )}
                                {d.error && <CircleX size={12} className="shrink-0 text-red-600 dark:text-red-400" />}
                                {d.dataLoss.length > 0 && <TriangleAlert size={12} className="shrink-0 text-red-500" />}
                              </div>

                              {tableOpen && (
                                <div className="border-l border-line/70 ml-7">
                                  {TABLE_ITEM_KINDS.filter((ik) => d.items.some((it) => it.kind === ik)).map((ik) => {
                                    const subItems = d.items.filter(
                                      (it) =>
                                        it.kind === ik &&
                                        (!q ||
                                          !matchedSubItems ||
                                          it.name.toLowerCase().includes(q) ||
                                          it.sourceDef.toLowerCase().includes(q) ||
                                          it.targetDef.toLowerCase().includes(q)),
                                    );
                                    if (!subItems.length) return null;
                                    const allCatItems = d.items.filter((it) => it.kind === ik);
                                    const catIds = allCatItems.map((it) => it.id);
                                    const catOn = allCatItems.filter((it) => pickedSet.has(it.id)).length;
                                    return (
                                      <div key={ik}>
                                        <div className="flex h-6 items-center gap-1.5 pr-2 pl-2.5 text-[11px] text-muted">
                                          <input
                                            type="checkbox"
                                            className="accent-[var(--color-accent)]"
                                            disabled={!selectable(d)}
                                            checked={catOn === catIds.length}
                                            ref={(el) => {
                                              if (el) el.indeterminate = catOn > 0 && catOn < catIds.length;
                                            }}
                                            onChange={() => toggleTableItems(d, catIds, catOn < catIds.length)}
                                          />
                                          {ITEM_ICON[ik]}
                                          <span className="flex-1 truncate">{t(`sync.item.${ik}`)}</span>
                                          <span className="text-[10px] tabular-nums">
                                            {catOn}/{catIds.length}
                                          </span>
                                        </div>
                                        {subItems.map((it) => {
                                          const itemOn = pickedSet.has(it.id);
                                          return (
                                            <div
                                              key={it.id}
                                              onClick={() => {
                                                setFocus(id);
                                                setHighlightItemId(it.id);
                                                setDetailTab("items");
                                              }}
                                              className={cx(
                                                "flex h-6 cursor-pointer items-center gap-1.5 pr-2 pl-6 text-[11.5px] hover:bg-subtle/80",
                                                focus === id && highlightItemId === it.id && "bg-accent/10",
                                                !itemOn && "opacity-60",
                                              )}
                                            >
                                              <input
                                                type="checkbox"
                                                className="accent-[var(--color-accent)]"
                                                disabled={!selectable(d)}
                                                checked={itemOn}
                                                onClick={(e) => e.stopPropagation()}
                                                onChange={() => toggleTableItems(d, [it.id], !itemOn)}
                                              />
                                              <span
                                                className={cx(
                                                  "w-2.5 shrink-0 text-center font-mono text-[11px] font-bold",
                                                  STATUS_COLOR[it.status],
                                                )}
                                              >
                                                {STATUS_MARK[it.status]}
                                              </span>
                                              <span className="min-w-0 flex-1 truncate font-mono" title={it.name || t(`sync.item.${ik}`)}>
                                                {it.name || t(`sync.item.${ik}`)}
                                              </span>
                                              {it.dataLoss && <TriangleAlert size={11} className="shrink-0 text-red-500" />}
                                            </div>
                                          );
                                        })}
                                      </div>
                                    );
                                  })}
                                </div>
                              )}
                            </div>
                          );
                        })}
                    </div>
                  );
                })
              )}
            </div>
          </div>

          {/* 右侧：细项表 / DDL 对比 + 实时同步语句预览 */}
          <div className="flex min-h-0 flex-col gap-3">
            {!focused ? (
              <div className="flex flex-1 items-center justify-center rounded-xl border border-dashed border-line text-xs text-muted">
                {t("sync.pickObject")}
              </div>
            ) : (
              <>
                <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-line bg-surface">
                  <div className="flex h-9.5 shrink-0 items-center justify-between gap-2 border-b border-line bg-subtle/35 px-3">
                    <div className="flex min-w-0 items-center gap-2">
                      <ObjectIcon kind={focused.kind} />
                      <span className="truncate font-mono text-[13px] font-medium select-text">{objLabel(focused)}</span>
                      {focused.table && <span className="truncate text-xs text-muted">({focused.table})</span>}
                      <span className={cx("shrink-0 rounded px-1.5 py-0.5 text-[11px] font-medium", STATUS_BADGE[focused.status])}>
                        {t(`sync.status.${focused.status}`)}
                      </span>
                    </div>
                    {focusedHasItems && (
                      <div className="inline-flex h-7 rounded-lg bg-subtle p-0.5 text-xs">
                        <button
                          type="button"
                          onClick={() => setDetailTab("items")}
                          className={cx(
                            "rounded-md px-2.5 transition-colors",
                            activeDetailTab === "items" ? "bg-surface font-medium text-ink shadow-sm" : "text-muted hover:text-ink",
                          )}
                        >
                          {t("sync.tabItems")} ({focusedPickedSet.size}/{focused.items.length})
                        </button>
                        <button
                          type="button"
                          onClick={() => setDetailTab("ddl")}
                          className={cx(
                            "rounded-md px-2.5 transition-colors",
                            activeDetailTab === "ddl" ? "bg-surface font-medium text-ink shadow-sm" : "text-muted hover:text-ink",
                          )}
                        >
                          {t("sync.tabDdl")}
                        </button>
                      </div>
                    )}
                  </div>

                  {activeDetailTab === "items" && focusedHasItems ? (
                    <TableItemsCompare
                      diff={focused}
                      pickedSet={focusedPickedSet}
                      highlightItemId={highlightItemId}
                      onToggleItems={(ids, on) => toggleTableItems(focused, ids, on)}
                    />
                  ) : (
                    <DdlCompare diff={focused} onCopy={copyText} />
                  )}
                </div>

                {focused.status !== "same" && (
                  <div className="flex shrink-0 flex-col overflow-hidden rounded-xl border border-line bg-surface">
                    <div className="flex h-8 items-center justify-between gap-2 border-b border-line bg-subtle/35 px-3 text-xs">
                      <button
                        type="button"
                        onClick={() => setPreviewOpen((v) => !v)}
                        className="flex items-center gap-1.5 font-medium text-ink"
                      >
                        {previewOpen ? <ChevronDown size={13} className="text-muted" /> : <ChevronRight size={13} className="text-muted" />}
                        <span>{t("sync.sqlPreview")}</span>
                        {focusPlan && focusPlan.statements > 0 && (
                          <span className="font-normal text-muted tabular-nums">{t("sync.stmtCount", { n: focusPlan.statements })}</span>
                        )}
                      </button>
                      {focusPlan?.preview && (
                        <IconButton label={t("common.copy")} size="sm" className="!size-6" onClick={() => copyText(focusPlan.preview)}>
                          <Copy size={12} />
                        </IconButton>
                      )}
                    </div>

                    {(activeError || activeLosses.length > 0 || activeNotes.length > 0) && (
                      <div className="flex max-h-24 flex-col gap-1 overflow-y-auto border-b border-line bg-subtle/15 px-3 py-1.5 text-xs">
                        {activeError && (
                          <div className="flex items-start gap-1.5 text-red-600 dark:text-red-400">
                            <CircleX size={12} className="mt-0.5 shrink-0" />
                            <span className="select-text">{tm(activeError)}</span>
                          </div>
                        )}
                        {activeLosses.map((m, i) => (
                          <div key={`l${i}`} className="flex items-start gap-1.5 text-red-600 dark:text-red-400">
                            <TriangleAlert size={12} className="mt-0.5 shrink-0" />
                            <span className="select-text">{tm(m)}</span>
                          </div>
                        ))}
                        {activeNotes.map((m, i) => (
                          <div key={`n${i}`} className="flex items-start gap-1.5 text-muted">
                            <Info size={12} className="mt-0.5 shrink-0" />
                            <span className="select-text">{tm(m)}</span>
                          </div>
                        ))}
                      </div>
                    )}

                    {previewOpen &&
                      (!focusChecked || !focusPlan?.preview ? (
                        <div className="px-3 py-2.5 text-xs text-muted">{t(!focusChecked ? "sync.objectUnchecked" : "sync.scriptEmpty")}</div>
                      ) : (
                        <div className="h-28 overflow-hidden">
                          <SqlViewer kind={activeKind} value={focusPlan.preview} fontSize={12} compact className="h-full" />
                        </div>
                      ))}
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      </div>
    );
  } else {
    const failed = runRows.filter((r) => r.error);
    const remaining = after ? after.diffs.filter((d) => d.status !== "same").length : 0;
    const modified = script !== initialScript;
    body = (
      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
          <span className="text-muted">{script ? t("sync.scriptHint") : t("sync.scriptEmpty")}</span>
          <div className="flex items-center gap-1.5">
            {planCounts.statements > 0 && (
              <span className="mr-1 text-muted tabular-nums">{t("sync.stmtCount", { n: planCounts.statements })}</span>
            )}
            {modified && (
              <Button
                size="sm"
                variant="ghost"
                icon={<RotateCcw size={12} />}
                disabled={running}
                onClick={() => {
                  setScript(initialScript);
                  setScriptVersion((v) => v + 1);
                }}
              >
                {t("sync.resetScript")}
              </Button>
            )}
            <Button size="sm" variant="ghost" icon={<Copy size={12} />} disabled={!script.trim()} onClick={() => copyText(script)}>
              {t("common.copy")}
            </Button>
          </div>
        </div>
        <div className="relative h-80 overflow-hidden rounded-xl border border-line">
          <SqlEditor
            key={scriptVersion}
            kind={activeKind}
            initial={script}
            tables={{}}
            fontSize={settings?.editor.fontSize ?? 13}
            fontFamily={settings?.editor.fontFamily}
            onChange={setScript}
            onRun={() => {}}
            onRunAll={() => {}}
          />
        </div>
        <SwitchRow title={t("transfer.continueOnError")} desc={t("transfer.continueOnErrorDesc")} checked={goOn} disabled={running} onChange={setGoOn} />
        {dstConn?.readOnly && <div className="text-xs text-amber-600 dark:text-amber-400">{t("sync.readOnly")}</div>}
        {dstTarget && <ProductionWarning target={dstTarget} />}
        {(running || runRows.length > 0) && (
          <div className="flex flex-col gap-2">
            {running && <ProgressBar value={runTotal ? runRows.length / runTotal : null} />}
            <div className="text-xs text-muted">
              {runResult
                ? runResult.cancelled
                  ? t("transfer.cancelled")
                  : t("sync.runDone", {
                      n: formatNumber(runResult.statements),
                      errors: formatNumber(runResult.errors),
                      time: formatDuration(runResult.elapsedMs),
                    })
                : t("sync.runProgress", { done: runRows.length, total: runTotal, errors: failed.length })}
            </div>
            <div className="max-h-44 overflow-auto rounded-xl border border-line py-1 text-xs">
              {runRows.map((r) => (
                <div key={r.index} className="flex w-max min-w-full gap-2 px-3 py-0.5">
                  {r.error ? (
                    <CircleX size={12} className="mt-0.5 shrink-0 text-red-600 dark:text-red-400" />
                  ) : (
                    <CircleCheck size={12} className="mt-0.5 shrink-0 text-emerald-600 dark:text-emerald-400" />
                  )}
                  <span className="w-16 shrink-0 text-muted tabular-nums">{t("transfer.line", { n: r.line })}</span>
                  <div className="select-text">
                    <pre className="font-mono text-[11px] whitespace-nowrap">{r.sql}</pre>
                    {r.error && <div className="whitespace-nowrap text-red-600 dark:text-red-400">{errorMessage(r.error)}</div>}
                  </div>
                  <span className="shrink-0 text-muted tabular-nums">{formatDuration(r.elapsedMs)}</span>
                </div>
              ))}
              <div ref={runEnd} />
            </div>
          </div>
        )}
        {after && (
          <div
            className={cx(
              "flex items-center gap-2 text-xs",
              remaining ? "text-amber-600 dark:text-amber-400" : "text-emerald-600 dark:text-emerald-400",
            )}
          >
            {remaining ? <TriangleAlert size={13} /> : <CircleCheck size={13} />}
            <span className="flex-1">{remaining ? t("sync.afterDiff", { n: remaining }) : t("sync.afterSame")}</span>
            {remaining > 0 && (
              <Button size="sm" variant="ghost" onClick={() => setStep(1)}>
                {t("sync.viewResult")}
              </Button>
            )}
          </div>
        )}
      </div>
    );
  }

  const title = profile ? `${t("sync.title")} · ${profile.name}` : t("sync.title");
  const steps = [t("transfer.stepEnds"), t("sync.stepCompare"), t("sync.stepScript")];
  useRunSlot({
    id: sessionId,
    kind: "structureSync",
    title,
    hidden,
    progress: running ? roundProgress(runTotal ? runRows.length / runTotal : 0) : null,
    restore: onRestore ?? (() => {}),
  });

  return (
    <Dialog
      open={!hidden}
      onClose={busy ? undefined : onClose}
      title={title}
      width="max-w-6xl"
      divided
      footer={
        busy ? (
          <>
            <span className="flex min-w-0 flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="shrink-0 animate-spin" />
              <span className="truncate">{running ? t("sync.running") : (progressText ?? t("common.loading"))}</span>
            </span>
            {running && onMinimize && (
              <Button icon={<Minus size={14} />} onClick={onMinimize}>
                {t("run.background")}
              </Button>
            )}
            <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
              {t("query.stop")}
            </Button>
          </>
        ) : (
          <>
            <div className="mr-auto">
              <Menu
                trigger={(open) => (
                  <Button icon={<Bookmark size={14} />} onClick={open}>
                    {t("profile.title")}
                  </Button>
                )}
                items={[
                  ...(profiles.length
                    ? profiles.map((p) => ({ label: p.name, checked: p.id === profile?.id, onClick: () => loadProfile(p) }))
                    : [{ label: t("profile.none"), disabled: true, onClick: () => {} }]),
                  {
                    label: t("profile.save"),
                    icon: <Save size={14} />,
                    divider: true,
                    disabled: !srcReady || !dstReady,
                    onClick: () => (profile ? saveProfile(profile.name, profile.id) : setNaming("")),
                  },
                  { label: t("profile.saveAs"), icon: <Save size={14} />, disabled: !srcReady || !dstReady, onClick: () => setNaming(profile?.name ?? "") },
                  { label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, disabled: !profile, onClick: () => setDeleting(true) },
                ]}
              />
            </div>
            <Button onClick={onClose}>{t(runResult ? "common.close" : "common.cancel")}</Button>
            {step > 0 && (
              <Button icon={<ArrowLeft size={14} />} onClick={() => setStep(step - 1)}>
                {t("transfer.back")}
              </Button>
            )}
            {step === 0 && (
              <Button variant="primary" icon={<GitCompareArrows size={14} />} disabled={!canCompare} onClick={compare}>
                {t("sync.compare")}
              </Button>
            )}
            {step === 1 && (
              <>
                <Button icon={<RefreshCw size={14} />} onClick={compare}>
                  {t("sync.recompare")}
                </Button>
                <Button variant="primary" disabled={!selected.length || planning} onClick={toScript}>
                  {t("sync.toScript", { n: selected.length })}
                  <ArrowRight size={14} />
                </Button>
              </>
            )}
            {step === 2 && (
              <>
                <Button icon={<Save size={14} />} disabled={!script.trim()} onClick={saveScript}>
                  {t("sync.saveScript")}
                </Button>
                <Button
                  variant={dstConn?.production || drops || losses ? "danger" : "primary"}
                  icon={<Play size={14} />}
                  disabled={!script.trim() || !!dstConn?.readOnly}
                  onClick={startRun}
                >
                  {t("sync.run")}
                </Button>
              </>
            )}
          </>
        )
      }
    >
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div className="[&>div]:mb-0">
          <Steps steps={steps} step={step} />
        </div>
        {step > 0 && sourceLabel && targetLabel && (
          <div className="flex max-w-md items-center gap-1.5 truncate rounded-lg border border-line bg-subtle/35 px-2.5 py-1 text-xs text-muted">
            <span className="truncate font-mono text-ink" title={sourceLabel}>
              {sourceLabel}
            </span>
            <ArrowRight size={12} className="shrink-0" />
            <span className="truncate font-mono text-ink" title={targetLabel}>
              {targetLabel}
            </span>
          </div>
        )}
      </div>
      {body}
      <Confirm
        open={confirm === "loss"}
        title={t("sync.confirmTitle")}
        message={t("sync.confirmLoss", { drops, losses })}
        danger
        onConfirm={() => (dstConn?.production ? setConfirm("production") : run())}
        onClose={() => setConfirm((c) => (c === "loss" ? null : c))}
      />
      <Confirm
        open={confirm === "production"}
        title={t("conn.productionConfirmTitle")}
        message={t("sync.productionRun", { name: dstConn?.name ?? "" })}
        danger
        onConfirm={run}
        onClose={() => setConfirm((c) => (c === "production" ? null : c))}
      />
      <Confirm
        open={deleting}
        title={t("profile.delete")}
        message={t("profile.deleteMessage", { name: profile?.name ?? "" })}
        danger
        onConfirm={deleteProfile}
        onClose={() => setDeleting(false)}
      />
      <Dialog
        open={naming !== null}
        onClose={() => setNaming(null)}
        title={t("profile.save")}
        footer={
          <>
            <Button onClick={() => setNaming(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!naming?.trim()} onClick={() => naming?.trim() && saveProfile(naming.trim(), "")}>
              {t("common.save")}
            </Button>
          </>
        }
      >
        <Field label={t("profile.name")}>
          <Input
            autoFocus
            value={naming ?? ""}
            onChange={(e) => setNaming(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && naming?.trim() && saveProfile(naming.trim(), "")}
          />
        </Field>
      </Dialog>
    </Dialog>
  );
}
