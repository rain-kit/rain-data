import { ChevronLeft, ChevronRight, Copy, FileDown, FileUp, ListChecks, Loader2, PanelRight, Pencil, Plus, RefreshCw, Sigma, Trash2, TriangleAlert, X } from "lucide-react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useEffect, useMemo, useRef, useState } from "react";
import DocGrid from "../components/DocGrid";
import type { GridHandle } from "../components/ResultGrid";
import SearchDialog, { type SearchTask } from "../components/SearchDialogs";
import SearchFilter, { type FilterMode } from "../components/SearchFilter";
import { SqlViewer } from "../components/SqlEditor";
import { Button, IconButton, Input, Menu, Segmented, Select, type MenuItem } from "../components/ui";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { RunStatus } from "../lib/runStatus";
import {
  enc,
  filterFields,
  findField,
  onSearchChanged,
  searchApi,
  searchStore,
  useSearchStore,
  type DocFilter,
  type DocsPage,
  type SearchHit,
  type SortKey,
} from "../lib/search";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

const PAGE_SIZES = [20, 50, 100, 200, 500, 1000];
const SIZE_KEY = "search.docs.size";
const EMPTY_FILTER: DocFilter = { logic: "and", rules: [] };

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

  const [filter, setFilter] = useState<DocFilter>(EMPTY_FILTER);
  const [mode, setMode] = useState<FilterMode>("filter");
  const [dsl, setDsl] = useState("");
  const [dslError, setDslError] = useState("");
  const [applied, setApplied] = useState<Applied>({});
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

  const status = (state: RunStatus["state"], error?: string) => onStatus({ sql: `GET /${index}/_search`, state, error });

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
      setPage(p);
      setDetail((d) => (d ? (p.hits.find((h) => h._id === d._id && h._index === d._index) ?? null) : null));
      for (const w of p.warnings ?? []) toast.info(w);
      status("done");
      return true;
    } catch (e) {
      if (my !== seq.current) return false;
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

  const apply = () => {
    let next: Applied;
    if (mode === "dsl") {
      if (!dsl.trim()) next = {};
      else {
        try {
          next = { query: JSON.parse(dsl) };
        } catch {
          setDslError(t("err.searchBodyInvalid"));
          return;
        }
      }
    } else next = { filter };
    setDslError("");
    setApplied(next);
    first({ applied: next });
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
      const field = column === "_score" ? column : findField(mapping?.fields ?? [], column)?.sortField;
      if (!field) return toast.info(t("search.docs.cannotSort", { name: column }));
      next = [{ field, desc, column }];
    }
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
    if (mode === "dsl" && dsl.trim()) {
      try {
        body = { ...(page?.request ?? {}), query: JSON.parse(dsl) };
      } catch {
        /* 用上一次执行的请求 */
      }
    }
    return `GET /${enc(index)}/_search\n${JSON.stringify(body ?? { query: { match_all: {} } }, null, 2)}\n`;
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
      <SearchFilter
        fields={fields}
        filter={filter}
        onChange={setFilter}
        mode={mode}
        onMode={(m) => {
          if (m === "dsl" && !dsl.trim() && page?.request && typeof page.request.query === "object") setDsl(JSON.stringify(page.request.query, null, 2));
          setMode(m);
        }}
        dsl={dsl}
        onDsl={(v) => {
          setDsl(v);
          setDslError("");
        }}
        dslError={dslError}
        onApply={apply}
        onOpenConsole={() => onOpenConsole(consoleText())}
      />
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
