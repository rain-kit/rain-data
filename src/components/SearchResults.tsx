import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Braces, ChevronDown, ChevronRight, Copy, Download, ListTree, Loader2, Maximize2, Minimize2, Pin, PinOff, Table2, TriangleAlert, X } from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { formatBytes, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { prettyJson, type ConsoleCall } from "../lib/search";
import { aggsOf, tableOf, type AggNode } from "../lib/searchResult";
import { useToast } from "../lib/store";
import type { DbKind } from "../lib/types";
import ResultGrid from "./ResultGrid";
import { SqlViewer } from "./SqlEditor";
import { cx, IconButton } from "./ui";

type ViewMode = "json" | "table" | "aggs";

/** 同时显示的结果最多几列，超过时关掉最早的未固定的一列。 */
export const MAX_RESULTS = 8;
/** 超过这么大的响应不再格式化，原样显示。 */
const PRETTY_LIMIT = 2 * 1024 * 1024;
const MIN_WIDTH = 240;

export type ResultLayout = "row" | "column";

export interface ResultItem {
  key: number;
  call: ConsoleCall;
  /** 只读请求：截断后可以重新执行并保存完整的响应。 */
  read: boolean;
  /** 固定的结果不会被再次执行同一个请求替换，也不会因为超过上限被关掉。 */
  pinned?: boolean;
  running?: boolean;
  status?: number;
  elapsedMs?: number;
  body?: string;
  contentType?: string;
  truncated?: boolean;
  size?: number;
  warnings?: string[];
  error?: string;
}

const statusClass = (s: number) =>
  s >= 500
    ? "bg-red-500/15 text-red-700 dark:text-red-300"
    : s >= 400
      ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
      : "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300";

/** 控制台的结果：每个请求一栏，并排或上下堆叠显示。 */
export default function SearchResults({
  kind,
  items,
  layout,
  focused,
  onFocus,
  onPin,
  onClose,
  onSave,
}: {
  kind: DbKind;
  items: ResultItem[];
  layout: ResultLayout;
  /** 和编辑器光标所在的请求对应的一栏。 */
  focused: number | null;
  onFocus: (key: number) => void;
  onPin: (key: number) => void;
  onClose: (key: number) => void;
  onSave: (item: ResultItem) => void;
}) {
  const { t } = useI18n();
  const [widths, setWidths] = useState<Record<number, number>>({});
  const [maximized, setMaximized] = useState<number | null>(null);
  const shown = maximized !== null && items.some((i) => i.key === maximized) ? items.filter((i) => i.key === maximized) : items;
  if (!items.length) return <div className="flex h-full items-center justify-center text-xs text-muted">{t("search.console.empty")}</div>;
  const row = layout === "row";
  return (
    <div className={cx("flex h-full min-h-0", row ? "overflow-x-auto" : "flex-col overflow-y-auto")}>
      {shown.map((it) => (
        <Column
          key={it.key}
          kind={kind}
          item={it}
          row={row}
          single={shown.length === 1}
          width={row && shown.length > 1 ? widths[it.key] : undefined}
          focused={focused === it.key}
          maximized={maximized === it.key}
          onResize={(w) => setWidths((m) => ({ ...m, [it.key]: w }))}
          onFocus={() => onFocus(it.key)}
          onPin={() => onPin(it.key)}
          onMaximize={() => setMaximized((m) => (m === it.key ? null : it.key))}
          onClose={() => onClose(it.key)}
          onSave={() => onSave(it)}
        />
      ))}
    </div>
  );
}

function Column({
  kind,
  item,
  row,
  single,
  width,
  focused,
  maximized,
  onResize,
  onFocus,
  onPin,
  onMaximize,
  onClose,
  onSave,
}: {
  kind: DbKind;
  item: ResultItem;
  row: boolean;
  single: boolean;
  width?: number;
  focused: boolean;
  maximized: boolean;
  onResize: (width: number) => void;
  onFocus: () => void;
  onPin: () => void;
  onMaximize: () => void;
  onClose: () => void;
  onSave: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const el = useRef<HTMLDivElement>(null);
  const text = useMemo(() => {
    if (item.error) return item.error;
    const body = item.body ?? "";
    return !item.truncated && body.length <= PRETTY_LIMIT && (item.contentType ?? "").includes("json") ? prettyJson(body) : body;
  }, [item.body, item.error, item.truncated, item.contentType]);
  const parsed = useMemo(() => {
    const body = item.body ?? "";
    if (item.error || item.running || item.truncated || !body || body.length > PRETTY_LIMIT) return null;
    let json: unknown;
    if ((item.contentType ?? "").includes("json"))
      try {
        json = JSON.parse(body);
      } catch {
        json = undefined;
      }
    return { table: tableOf(item.call.path, body, json), aggs: aggsOf(json) };
  }, [item.body, item.error, item.running, item.truncated, item.contentType, item.call.path]);
  const [picked, setPicked] = useState<ViewMode | null>(null);
  const modes: ViewMode[] = ["json", ...(parsed?.table ? (["table"] as const) : []), ...(parsed?.aggs ? (["aggs"] as const) : [])];
  const mode: ViewMode = picked && modes.includes(picked) ? picked : parsed?.table?.preferred ? "table" : "json";

  const startResize = (e: React.PointerEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const start = e.clientX;
    const base = el.current?.offsetWidth ?? MIN_WIDTH;
    const move = (ev: PointerEvent) => onResize(Math.max(MIN_WIDTH, base + ev.clientX - start));
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  return (
    <div
      ref={el}
      onMouseDown={onFocus}
      style={width ? { width } : undefined}
      className={cx(
        "relative flex min-h-0 flex-col border-line",
        row ? "border-r last:border-r-0" : "min-h-[220px] border-b last:border-b-0",
        row && (width ? "flex-none" : single ? "min-w-0 flex-1" : "min-w-[320px] flex-1"),
        !row && "flex-1",
      )}
    >
      <div className={cx("flex h-8 shrink-0 items-center gap-2 border-b border-line px-2 text-xs", focused ? "bg-accent/10" : "bg-subtle/40")}>
        {item.pinned && <Pin size={12} className="shrink-0 text-accent" />}
        <span className="shrink-0 font-mono font-medium">{item.call.method}</span>
        <span className="min-w-0 flex-1 truncate font-mono text-muted" title={item.call.path}>
          {item.call.path}
        </span>
        {item.running && <Loader2 size={12} className="shrink-0 animate-spin text-muted" />}
        {item.status !== undefined && <span className={cx("shrink-0 rounded px-1.5 py-px font-mono text-[11px]", statusClass(item.status))}>{item.status}</span>}
        {item.elapsedMs !== undefined && <span className="shrink-0 text-muted tabular-nums">{formatDuration(item.elapsedMs)}</span>}
        {item.size !== undefined && <span className="shrink-0 text-muted tabular-nums">{formatBytes(item.size)}</span>}
        {modes.length > 1 && (
          <span className="flex shrink-0 items-center rounded-md border border-line">
            {modes.map((m) => (
              <IconButton key={m} label={t(`search.console.view.${m}`)} size="sm" className={cx("size-6 rounded-[5px]", mode === m && "bg-accent/15 text-accent")} onClick={() => setPicked(m)}>
                {m === "json" ? <Braces size={13} /> : m === "table" ? <Table2 size={13} /> : <ListTree size={13} />}
              </IconButton>
            ))}
          </span>
        )}
        <IconButton
          label={t("common.copy")}
          size="sm"
          className="size-6"
          disabled={!text}
          onClick={() => writeText(text).then(() => toast.success(t("common.copied")), toast.error)}
        >
          <Copy size={13} />
        </IconButton>
        <IconButton label={t("search.console.saveResponse")} size="sm" className="size-6" disabled={item.running || !item.body || (item.truncated && !item.read)} onClick={onSave}>
          <Download size={13} />
        </IconButton>
        <IconButton label={t(item.pinned ? "search.console.unpin" : "search.console.pin")} size="sm" className={cx("size-6", item.pinned && "text-accent")} onClick={onPin}>
          {item.pinned ? <PinOff size={13} /> : <Pin size={13} />}
        </IconButton>
        <IconButton label={t(maximized ? "search.console.restore" : "search.console.maximize")} size="sm" className="size-6" onClick={onMaximize}>
          {maximized ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
        </IconButton>
        <IconButton label={t("common.close")} size="sm" className="size-6" onClick={onClose}>
          <X size={13} />
        </IconButton>
      </div>
      {item.truncated && (
        <div className="flex shrink-0 items-center gap-1.5 border-b border-line bg-amber-500/10 px-2 py-1 text-[11px] text-amber-700 dark:text-amber-300">
          <TriangleAlert size={12} className="shrink-0" />
          {t(item.read ? "search.console.truncated" : "search.console.truncatedWrite", { size: formatBytes(item.size ?? 0) })}
        </div>
      )}
      {item.error ? (
        <div className="selectable min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-[12.5px] whitespace-pre-wrap break-all text-red-600 dark:text-red-400">{item.error}</div>
      ) : mode === "table" && parsed?.table ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <ResultGrid columns={parsed.table.columns} rows={parsed.table.rows} />
        </div>
      ) : mode === "aggs" && parsed?.aggs ? (
        <AggTree nodes={parsed.aggs} />
      ) : (
        <SqlViewer kind={kind} language="json" compact value={text} className="min-h-0 flex-1" />
      )}
      {item.warnings?.map((w, i) => (
        <div key={i} className="shrink-0 border-t border-line bg-amber-500/10 px-2 py-1 text-[11px] text-amber-700 dark:text-amber-300">
          {w}
        </div>
      ))}
      {row && !single && <div className="absolute inset-y-0 -right-0.5 z-10 w-1 cursor-col-resize hover:bg-accent/40" onPointerDown={startResize} />}
    </div>
  );
}

/** 聚合结果：聚合名、桶的 key、文档数和指标值，按层级缩进，可以展开和收起。 */
function AggTree({ nodes }: { nodes: AggNode[] }) {
  const { t } = useI18n();
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  const rows: { node: AggNode; depth: number; id: string }[] = [];
  const walk = (list: AggNode[], depth: number, prefix: string) =>
    list.forEach((n, i) => {
      const id = `${prefix}/${i}`;
      rows.push({ node: n, depth, id });
      if (!collapsed.has(id)) walk(n.children, depth + 1, id);
    });
  walk(nodes, 0, "");
  const toggle = (id: string) =>
    setCollapsed((s) => {
      const next = new Set(s);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  return (
    <div className="selectable min-h-0 flex-1 overflow-auto">
      <table className="w-full border-collapse text-[12.5px]">
        <thead className="sticky top-0 bg-surface text-[11px] text-muted">
          <tr className="border-b border-line text-left">
            <th className="px-2 py-1 font-medium">{t("search.console.agg.key")}</th>
            <th className="w-28 px-2 py-1 text-right font-medium">doc_count</th>
            <th className="px-2 py-1 font-medium">{t("search.console.agg.value")}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(({ node, depth, id }) => (
            <tr key={id} className="border-b border-line/50 hover:bg-subtle">
              <td className="px-2 py-1" style={{ paddingLeft: 8 + depth * 16 }}>
                <span className="flex items-center gap-1">
                  {node.children.length ? (
                    <button className="text-muted" onClick={() => toggle(id)}>
                      {collapsed.has(id) ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
                    </button>
                  ) : (
                    <span className="w-3" />
                  )}
                  <span className={cx("font-mono", !node.bucket && "font-medium")}>{node.label}</span>
                </span>
              </td>
              <td className="px-2 py-1 text-right tabular-nums">{node.docCount === undefined ? "" : formatNumber(node.docCount)}</td>
              <td className="px-2 py-1 font-mono break-all">{node.value ?? ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
