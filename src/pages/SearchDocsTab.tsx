import { ChevronLeft, ChevronRight, Copy, FileDown, FileUp, Filter, ListChecks, Loader2, PanelRight, Pencil, Plus, RefreshCw, Sigma, SquareTerminal, Trash2, TriangleAlert, X } from "lucide-react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useEffect, useMemo, useRef, useState } from "react";
import DocGrid from "../components/DocGrid";
import FilterBuilder from "../components/FilterBuilder";
import type { GridHandle } from "../components/ResultGrid";
import SearchDialog, { type SearchTask } from "../components/SearchDialogs";
import { SqlViewer } from "../components/SqlEditor";
import { Button, cx, IconButton, Input, Menu, Segmented, Select, TextArea, type MenuItem } from "../components/ui";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { activeSorts, newSort, type FilterNode, type FilterOp, type SortRule } from "../lib/filter";
import { formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { MessageKey } from "../locales/zh-CN";
import type { RunStatus } from "../lib/runStatus";
import {
  docFilter,
  enc,
  filterFields,
  findField,
  isEmptyFilter,
  isNumericType,
  onSearchChanged,
  searchApi,
  searchOpsFor,
  searchStore,
  useSearchStore,
  type DocFilter,
  type DocFilterNode,
  type DocsPage,
  type SearchHit,
  type SortKey,
} from "../lib/search";
import { useToast } from "../lib/store";
import type { Column, ConnView } from "../lib/types";

const PAGE_SIZES = [20, 50, 100, 200, 500, 1000];
const SIZE_KEY = "search.docs.size";
const FILTER_OPEN_KEY = "search.docs.filterOpen";
const EMPTY_FILTER_KEY = JSON.stringify({ nodes: [] } satisfies DocFilter);

/** 搜索引擎才有的运算符和“有值”“没有值”的名称；其余和表数据筛选一样用 =、IN、BETWEEN 等写法。 */
const OP_LABEL: Partial<Record<FilterOp, MessageKey>> = {
  match: "search.op.match",
  matchPhrase: "search.op.matchPhrase",
  queryString: "search.op.queryString",
  startsWith: "search.op.startsWith",
  wildcard: "search.op.wildcard",
  regexp: "search.op.regexp",
  notNull: "search.op.notNull",
  isNull: "search.op.isNull",
};

const countRules = (nodes: DocFilterNode[]): number => nodes.reduce((n, x) => n + (x.kind === "rule" ? 1 : countRules(x.children)), 0);
const sortKeyText = (s: SortKey[]) => JSON.stringify(s.map((k) => [k.field, k.desc]));

/** 一页的位置：PIT 翻页用上一页最后一条的 sort，否则用 from。 */
type Cursor = { after?: unknown[] | null; from?: number };
/** 生效的条件：手写的 query 或筛选条件。 */
type Applied = { query?: unknown; filter?: DocFilter };
type LoadOpts = { applied?: Applied; sort?: SortKey[]; source?: string[]; size?: number };

/** 选择取回 _source 的哪些顶层字段，点“应用”后重新读取。 */
function SourcePicker({ fields, value, onApply }: { fields: string[]; value: string[]; onApply: (v: string[]) => void }) {
  const { t } = useI18n();
  const [picked, setPicked] = useState(() => new Set(value));
  const [q, setQ] = useState("");
  const shown = fields.filter((f) => f.toLowerCase().includes(q.trim().toLowerCase()));
  const toggle = (f: string, on: boolean) =>
    setPicked((s) => {
      const n = new Set(s);
      if (on) n.add(f);
      else n.delete(f);
      return n;
    });
  return (
    <div className="flex flex-col gap-1.5 p-1.5 text-xs">
      <Input value={q} placeholder={t("search.filter.fieldSearch")} onChange={(e) => setQ(e.target.value)} />
      <div className="max-h-64 overflow-y-auto">
        {shown.map((f) => (
          <label key={f} className="flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 hover:bg-subtle">
            <input type="checkbox" className="size-3.5 accent-accent" checked={picked.has(f)} onChange={(e) => toggle(f, e.target.checked)} />
            <span className="truncate font-mono">{f}</span>
          </label>
        ))}
      </div>
      <div className="flex items-center gap-1.5 border-t border-line pt-1.5">
        <span className="flex-1 text-muted">{t("search.docs.sourceHint")}</span>
        <Button size="sm" onClick={() => setPicked(new Set())}>
          {t("search.docs.sourceAll")}
        </Button>
        <Button size="sm" variant="primary" onClick={() => onApply(fields.filter((f) => picked.has(f)))}>
          {t("search.filter.apply")}
        </Button>
      </div>
    </div>
  );
}

/** 浏览一个索引（或别名、数据流）里的文档。 */
export default function SearchDocsTab({
  conn,
  index,
  onBusy,
  onOpenConsole,
  onStatus,
}: {
  conn: ConnView;
  index: string;
  onBusy: (busy: boolean) => void;
  onOpenConsole: (text: string) => void;
  onStatus: (s: RunStatus | null) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const info = db.states[conn.id]?.info?.search;
  const store = useSearchStore();
  const mapping = store.mappings[`${conn.id}\u0000${index}`] ?? null;
  const fields = useMemo(() => filterFields(mapping?.fields ?? []), [mapping]);
  const browse = useMemo(() => crypto.randomUUID(), []);
  const grid = useRef<GridHandle>(null);

  const [panelOpen, setPanelOpen] = useState(() => localStorage.getItem(FILTER_OPEN_KEY) !== "0");
  const [nodes, setNodes] = useState<FilterNode[]>([]);
  const [sorts, setSorts] = useState<SortRule[]>([]);
  /** 快速搜索（query_string），和条件或 DSL 同时生效。 */
  const [text, setText] = useState("");
  const [dslMode, setDslMode] = useState(false);
  const [dsl, setDsl] = useState("");
  /** 改过 DSL；没改过时 DSL 只是当前条件的展示，应用时仍按条件。 */
  const [dslDirty, setDslDirty] = useState(false);
  const [dslError, setDslError] = useState("");
  const [applied, setApplied] = useState<Applied>({});
  const [appliedKey, setAppliedKey] = useState(EMPTY_FILTER_KEY);
  const [sort, setSort] = useState<SortKey[]>([]);
  /** 只取这些顶层字段的 _source，为空时取完整的。 */
  const [source, setSource] = useState<string[]>([]);
  const [size, setSize] = useState(() => {
    const n = Number(localStorage.getItem(SIZE_KEY));
    return PAGE_SIZES.includes(n) ? n : 50;
  });
  const [page, setPage] = useState<DocsPage | null>(null);
  const [cursors, setCursors] = useState<Cursor[]>([{}]);
  const [loading, setLoading] = useState(false);
  const [counting, setCounting] = useState(false);
  const [view, setView] = useState<"table" | "json">("table");
  const [detail, setDetail] = useState<SearchHit | null>(null);
  const [showDetail, setShowDetail] = useState(true);
  const [task, setTask] = useState<SearchTask | null>(null);
  const seq = useRef(0);
  const ro = !!conn.readOnly;

  /** 最近一次的等价请求，读取时先显示它，读完后换成新的。 */
  const lastRequest = useRef<unknown>(undefined);
  const requestText = (body: unknown) => `GET /${enc(index)}/_search${body === undefined ? "" : `\n${JSON.stringify(body, null, 2)}`}`;
  const status = (state: RunStatus["state"], error?: string) => onStatus({ sql: requestText(lastRequest.current), state, error });

  /** 读取一页。fresh 为 true 时条件变了，重新打开 PIT。 */
  const load = async (cursor: Cursor, fresh: boolean, opts?: LoadOpts) => {
    const my = ++seq.current;
    const a = opts?.applied ?? applied;
    setLoading(true);
    onBusy(true);
    status("running");
    try {
      const p = await searchApi.docs(conn.id, {
        browse,
        index,
        query: a.query,
        filter: a.filter,
        sort: opts?.sort ?? sort,
        source: opts?.source ?? source,
        size: opts?.size ?? size,
        after: cursor.after ?? null,
        from: cursor.from ?? 0,
        fresh,
      });
      if (my !== seq.current) return false;
      lastRequest.current = p.request;
      setPage(p);
      setDetail((d) => (d ? (p.hits.find((h) => h._id === d._id && h._index === d._index) ?? null) : null));
      for (const w of p.warnings ?? []) toast.info(w);
      status("done");
      return true;
    } catch (e) {
      if (my !== seq.current) return false;
      lastRequest.current = undefined;
      status("error", errorMessage(e));
      toast.error(e);
      return false;
    } finally {
      if (my === seq.current) {
        setLoading(false);
        onBusy(false);
      }
    }
  };

  const first = (opts?: LoadOpts) => {
    setCursors([{}]);
    return load({}, true, opts);
  };

  useEffect(() => {
    searchStore.loadMapping(conn.id, index).catch(() => {});
    first();
    return () => {
      searchApi.docsClose(conn.id, browse).catch(() => {});
      onStatus(null);
    };
  }, []);

  // 映射或索引被修改后重新读取映射。
  useEffect(
    () =>
      onSearchChanged((id) => {
        if (id === conn.id) searchStore.loadMapping(conn.id, index, true).catch(() => {});
      }),
    [],
  );

  const columns = useMemo<Column[]>(() => fields.map((f) => ({ name: f.path, typeName: f.type, numeric: isNumericType(f.type) })), [fields]);
  const sortColumns = useMemo<Column[]>(
    () => [
      ...fields.filter((f) => f.sortField && !f.multi).map((f) => ({ name: f.path, typeName: f.type, numeric: isNumericType(f.type) })),
      { name: "_score", typeName: "float", numeric: true },
    ],
    [fields],
  );
  const typeOf = (path: string) => fields.find((f) => f.path === path)?.type ?? "";
  const sortFieldOf = (column: string) => (column === "_score" ? column : findField(mapping?.fields ?? [], column)?.sortField);

  const draftFilter = useMemo(() => docFilter(nodes, fields, text), [nodes, fields, text]);
  const draftSort = useMemo(
    () =>
      activeSorts(sorts).flatMap((s): SortKey[] => {
        const field = sortFieldOf(s.column);
        return field ? [{ field, desc: s.desc, column: s.column }] : [];
      }),
    [sorts, mapping],
  );
  const useDsl = dslMode && dslDirty;
  const draftKey = useDsl ? JSON.stringify({ dsl: dsl.trim(), text: text.trim() }) : JSON.stringify(draftFilter);
  const unapplied = draftKey !== appliedKey || sortKeyText(draftSort) !== sortKeyText(sort);
  const appliedRules = applied.query !== undefined ? 1 : applied.filter ? countRules(applied.filter.nodes) + (applied.filter.text ? 1 : 0) : 0;
  const hasApplied = appliedRules > 0 || sort.length > 0;
  const activeCount = appliedRules + sort.length;
  const canClear = hasApplied || nodes.length > 0 || sorts.length > 0 || !!text.trim() || !!dsl.trim();

  const togglePanel = () =>
    setPanelOpen((v) => {
      localStorage.setItem(FILTER_OPEN_KEY, v ? "0" : "1");
      return !v;
    });

  const applyAll = () => {
    let next: Applied;
    if (useDsl) {
      let query: unknown;
      if (dsl.trim()) {
        try {
          query = JSON.parse(dsl);
        } catch {
          setDslError(t("err.searchBodyInvalid"));
          return;
        }
      }
      const q = text.trim();
      if (q) query = { bool: { must: [{ query_string: { query: q, lenient: true } }, ...(query === undefined ? [] : [query])] } };
      next = query === undefined ? {} : { query };
    } else next = isEmptyFilter(draftFilter) ? {} : { filter: draftFilter };
    setDslError("");
    setApplied(next);
    setAppliedKey(draftKey);
    setSort(draftSort);
    first({ applied: next, sort: draftSort });
  };

  const clearAll = () => {
    setNodes([]);
    setSorts([]);
    setText("");
    setDsl("");
    setDslDirty(false);
    setDslError("");
    setApplied({});
    setAppliedKey(EMPTY_FILTER_KEY);
    setSort([]);
    first({ applied: {}, sort: [] });
  };

  const onDslModeChange = (on: boolean) => {
    if (on && !dslDirty) {
      const q = page?.request?.query;
      setDsl(q && typeof q === "object" ? JSON.stringify(q, null, 2) : "");
    }
    setDslMode(on);
  };

  const cur = cursors[cursors.length - 1];
  const from = cur.from ?? 0;
  const pageNo = cursors.length;
  const hits = page?.hits ?? [];
  const nextCursor: Cursor | null = !page || hits.length < size ? null : page.pit ? (page.next ? { after: page.next } : null) : { from: from + size };
  const blocked = !!nextCursor && !page?.pit && page?.window !== undefined && from + size >= page.window;

  const next = async () => {
    if (!nextCursor || blocked) return;
    if (await load(nextCursor, false)) setCursors((c) => [...c, nextCursor]);
  };
  const prev = async () => {
    if (cursors.length < 2) return;
    const list = cursors.slice(0, -1);
    if (await load(list[list.length - 1], false)) setCursors(list);
  };

  const onSort = (column: string, desc: boolean | null) => {
    let next: SortKey[] = [];
    if (desc !== null) {
      const field = sortFieldOf(column);
      if (!field) return toast.info(t("search.docs.cannotSort", { name: column }));
      next = [{ field, desc, column }];
    }
    setSorts(desc === null ? [] : [newSort(column, desc)]);
    setSort(next);
    first({ sort: next });
  };

  const exactCount = async () => {
    if (!page) return;
    setCounting(true);
    try {
      const total = await searchApi.count(conn.id, index, applied.query, applied.filter);
      setPage((p) => (p ? { ...p, total, exact: true } : p));
    } catch (e) {
      toast.error(e);
    } finally {
      setCounting(false);
    }
  };

  const consoleText = () => {
    let body: unknown = page?.request;
    if (useDsl && dsl.trim()) {
      try {
        body = { ...(page?.request ?? {}), query: JSON.parse(dsl) };
      } catch {
        /* 用上一次执行的请求 */
      }
    }
    return `${requestText(body ?? { query: { match_all: {} } })}\n`;
  };

  const reload = () => load(cur, false);
  const selectedHits = () => {
    const rows = grid.current?.rangeRows() ?? [];
    return rows.map((r) => hits[r]).filter(Boolean);
  };
  const edit = async (hit?: SearchHit) => {
    // 只取了部分字段时先读出完整的文档，避免保存时丢掉其他字段。
    if (hit && source.length) {
      try {
        const q = hit._routing ? `?routing=${encodeURIComponent(hit._routing)}` : "";
        const full = await searchApi.get<SearchHit>(conn.id, `/${enc(hit._index)}/_doc/${encodeURIComponent(hit._id)}${q}`);
        hit = { ...hit, _source: full._source, _seq_no: full._seq_no, _primary_term: full._primary_term };
      } catch (e) {
        return toast.error(e);
      }
    }
    setTask({ type: "editDoc", conn, index, hit, onSaved: () => reload() });
  };
  const remove = (list: SearchHit[]) => list.length && setTask({ type: "deleteDocs", conn, hits: list, onDone: () => reload() });

  const cellMenu = (r: number): MenuItem[] => {
    const hit = hits[r];
    if (!hit) return [];
    return [
      { label: t("search.doc.view"), icon: <PanelRight size={14} />, divider: true, onClick: () => (setDetail(hit), setShowDetail(true)) },
      { label: t("search.doc.copyJson"), icon: <Copy size={14} />, onClick: () => writeText(JSON.stringify(hit._source ?? {}, null, 2)).catch(toast.error) },
      { label: t("search.doc.copyId"), onClick: () => writeText(hit._id).catch(toast.error) },
      { label: t("common.edit"), icon: <Pencil size={14} />, divider: true, disabled: ro, onClick: () => edit(hit) },
      { label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, disabled: ro, onClick: () => remove(selectedHits().length > 1 ? selectedHits() : [hit]) },
    ];
  };

  const totalText = page ? (page.exact ? formatNumber(page.total) : `${formatNumber(page.total)}+`) : "";

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="max-w-72 truncate font-mono text-[13px] font-medium" title={index}>
          {index}
        </span>
        <IconButton label={t("common.copy")} size="sm" className="-ml-1.5" onClick={() => writeText(index).then(() => toast.success(t("common.copied")), toast.error)}>
          <Copy size={13} />
        </IconButton>
        <span className="mx-0.5 h-3.5 w-px bg-line" />
        <Button
          size="sm"
          variant="ghost"
          icon={<Filter size={13.5} />}
          onClick={togglePanel}
          className={cx((panelOpen || hasApplied) && "bg-accent/10 text-accent hover:bg-accent/16")}
        >
          {t("filter.panelToggle")}
          {hasApplied && (
            <span className="ml-0.5 inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 text-[10px] font-semibold text-white tabular-nums">
              {activeCount}
            </span>
          )}
        </Button>
        {!panelOpen && hasApplied && (
          <IconButton label={t("table.clearFilter")} size="sm" onClick={clearAll}>
            <X size={14} />
          </IconButton>
        )}
        <Input
          className="h-7 w-64 min-w-32 shrink text-[13px]"
          value={text}
          placeholder={t("search.filter.quickPlaceholder")}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              applyAll();
            }
          }}
        />
        <span className="flex-1" />
        <IconButton label={t("common.refresh")} size="sm" onClick={reload} disabled={loading}>
          {loading ? <Loader2 size={15} className="animate-spin" /> : <RefreshCw size={15} />}
        </IconButton>
        <IconButton
          label={t("search.transfer.export")}
          size="sm"
          onClick={() =>
            setTask({
              type: "exportDocs",
              conn,
              index,
              query: applied.query,
              filter: applied.filter,
              sort,
              fields: source,
              count: page?.exact ? page.total : undefined,
            })
          }
        >
          <FileDown size={15} />
        </IconButton>
        <IconButton label={t("search.transfer.import")} size="sm" disabled={ro} onClick={() => setTask({ type: "importDocs", conn, index, onDone: () => first() })}>
          <FileUp size={15} />
        </IconButton>
        <Button size="sm" icon={<Plus size={14} />} disabled={ro} onClick={() => edit()}>
          {t("search.doc.new")}
        </Button>
        <Button size="sm" icon={<Trash2 size={14} />} disabled={ro || !hits.length} onClick={() => remove(selectedHits())}>
          {t("search.doc.deleteSelected")}
        </Button>
        <Menu
          panelClassName="w-64"
          trigger={(open) => (
            <Button size="sm" icon={<ListChecks size={14} />} className={source.length ? "text-accent" : undefined} disabled={!mapping?.fields.length} onClick={open}>
              {source.length ? t("search.docs.sourceSome", { n: source.length }) : t("search.docs.sourceAll")}
            </Button>
          )}
          footer={
            <SourcePicker
              fields={(mapping?.fields ?? []).filter((f) => !f.multi).map((f) => f.path)}
              value={source}
              onApply={(v) => {
                setSource(v);
                first({ source: v });
              }}
            />
          }
        />
        <Select
          size="sm"
          className="w-28"
          value={String(size)}
          options={PAGE_SIZES.map((n) => ({ value: String(n), label: t("search.docs.perPage", { n }) }))}
          onChange={(v) => {
            const n = Number(v);
            setSize(n);
            localStorage.setItem(SIZE_KEY, String(n));
            first({ size: n });
          }}
        />
        <Segmented
          value={view}
          onChange={setView}
          options={[
            { value: "table" as const, label: t("search.docs.table") },
            { value: "json" as const, label: "JSON" },
          ]}
        />
        <IconButton
          label={t("search.doc.detail")}
          size="sm"
          className={showDetail ? "bg-accent/10 text-accent" : undefined}
          onClick={() => setShowDetail((v) => !v)}
        >
          <PanelRight size={15} />
        </IconButton>
      </div>
      {panelOpen && (
        <FilterBuilder
          columns={columns}
          opsOf={(c) => searchOpsFor(typeOf(c))}
          opLabel={(op) => (OP_LABEL[op] ? t(OP_LABEL[op]) : undefined)}
          lead=""
          sortColumns={sortColumns}
          orderLabel="sort"
          sqlMode={dslMode}
          onSqlModeChange={onDslModeChange}
          textMode={{
            label: "Query DSL",
            editor: (
              <div className="flex flex-col gap-1">
                <TextArea
                  className="h-32 resize-y font-mono text-xs"
                  value={dsl}
                  invalid={!!dslError}
                  spellCheck={false}
                  placeholder='{ "match_all": {} }'
                  onChange={(e) => {
                    setDsl(e.target.value);
                    setDslDirty(true);
                    setDslError("");
                  }}
                />
                <span className={cx("text-xs", dslError ? "text-red-600 dark:text-red-400" : "text-muted")}>{dslError || t("search.filter.dslHint")}</span>
              </div>
            ),
          }}
          nodes={nodes}
          onNodesChange={(n) => {
            setNodes(n);
            setDslDirty(false);
          }}
          rawFilter=""
          onRawFilterChange={() => {}}
          sorts={sorts}
          onSortsChange={setSorts}
          previewOrder={draftSort.map((s) => `${s.field}:${s.desc ? "desc" : "asc"}`).join(", ")}
          unapplied={unapplied}
          canClear={canClear}
          onApply={applyAll}
          onClear={clearAll}
          onRefresh={reload}
          refreshing={loading}
          actions={
            <Button size="sm" variant="ghost" icon={<SquareTerminal size={14} />} onClick={() => onOpenConsole(consoleText())}>
              {t("search.filter.openInConsole")}
            </Button>
          }
        />
      )}
      {info && !info.features.pit && (
        <div className="flex shrink-0 items-center gap-2 border-b border-line bg-amber-500/10 px-3 py-1.5 text-xs text-amber-700 dark:text-amber-300">
          <TriangleAlert size={13} className="shrink-0" />
          {t("search.docs.noPit", { n: formatNumber(page?.window ?? 10000) })}
        </div>
      )}
      {mapping?.sourceDisabled && (
        <div className="flex shrink-0 items-center gap-2 border-b border-line bg-amber-500/10 px-3 py-1.5 text-xs text-amber-700 dark:text-amber-300">
          <TriangleAlert size={13} className="shrink-0" />
          {t("search.docs.sourceDisabled")}
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          {view === "table" ? (
            <DocGrid
              ref={grid}
              connId={conn.id}
              index={index}
              hits={hits}
              mapping={mapping}
              rowOffset={page?.pit ? (pageNo - 1) * size : from}
              sort={sort}
              onSort={onSort}
              onActivate={(r) => {
                setDetail(hits[r] ?? null);
                setShowDetail(true);
              }}
              cellMenu={cellMenu}
              onRefresh={reload}
              refreshing={loading}
              idWarning={page?.idSort ? t("search.warn.idSort") : undefined}
            />
          ) : (
            <SqlViewer kind={conn.kind} language="json" value={JSON.stringify(hits, null, 2)} className="flex-1" />
          )}
        </div>
        {showDetail && detail && (
          <aside className="flex w-[380px] shrink-0 flex-col border-l border-line">
            <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2">
              <span className="min-w-0 flex-1 truncate font-mono text-xs font-medium" title={detail._id}>
                {detail._id}
              </span>
              <IconButton label={t("common.edit")} size="sm" disabled={ro} onClick={() => edit(detail)}>
                <Pencil size={14} />
              </IconButton>
              <IconButton label={t("common.delete")} size="sm" disabled={ro} onClick={() => remove([detail])}>
                <Trash2 size={14} />
              </IconButton>
              <IconButton label={t("common.close")} size="sm" onClick={() => setDetail(null)}>
                <X size={14} />
              </IconButton>
            </div>
            <dl className="grid shrink-0 grid-cols-[auto_1fr] gap-x-3 gap-y-1 border-b border-line px-3 py-2 text-xs">
              {(["_index", "_seq_no", "_primary_term", "_version", "_routing", "_score"] as const).map((k) =>
                detail[k] === undefined || detail[k] === null ? null : (
                  <div key={k} className="contents">
                    <dt className="font-mono text-muted">{k}</dt>
                    <dd className="truncate font-mono">{String(detail[k])}</dd>
                  </div>
                ),
              )}
            </dl>
            <SqlViewer kind={conn.kind} language="json" compact value={JSON.stringify(detail._source ?? {}, null, 2)} className="min-h-0 flex-1" />
          </aside>
        )}
      </div>
      <div className="flex h-9 shrink-0 items-center gap-2 border-t border-line px-3 text-xs text-muted">
        {page?.pit && (
          <span className="flex items-center gap-1" title={t("search.docs.pitHint")}>
            <Sigma size={12} />
            PIT
          </span>
        )}
        <span className="flex-1" />
        {page && (
          <span className="flex shrink-0 items-center gap-1 tabular-nums">
            {t("search.docs.total", { total: totalText })}
            {!page.exact && (
              <button type="button" className="text-accent hover:underline disabled:opacity-50" disabled={counting} onClick={exactCount}>
                {counting ? <Loader2 size={12} className="animate-spin" /> : t("search.docs.exactCount")}
              </button>
            )}
          </span>
        )}
        {hits.length > 0 && (
          <span className="ml-1 shrink-0 tabular-nums">
            {t("search.docs.range", {
              from: formatNumber((page?.pit ? (pageNo - 1) * size : from) + 1),
              to: formatNumber((page?.pit ? (pageNo - 1) * size : from) + hits.length),
            })}
          </span>
        )}
        {page && <span className="mr-2 ml-1 shrink-0 tabular-nums">{formatDuration(page.took)}</span>}
        <IconButton label={t("search.docs.prev")} size="sm" disabled={loading || cursors.length < 2} onClick={prev}>
          <ChevronLeft size={15} />
        </IconButton>
        <span className="tabular-nums">{t("search.docs.page", { n: pageNo })}</span>
        <span title={blocked ? t("err.searchWindow") : undefined}>
          <IconButton label={t("search.docs.next")} size="sm" disabled={loading || !nextCursor || blocked} onClick={next}>
            <ChevronRight size={15} />
          </IconButton>
        </span>
      </div>
      <SearchDialog task={task} onClose={() => setTask(null)} />
    </div>
  );
}
