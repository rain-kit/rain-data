import {
  Braces,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  Download,
  Filter,
  ListChecks,
  Loader2,
  Minus,
  PanelRight,
  Pencil,
  Plus,
  Rows3,
  Sigma,
  SquareStack,
  Trash2,
  TriangleAlert,
  Undo2,
  X,
} from "lucide-react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useEffect, useMemo, useRef, useState } from "react";
import DocGrid from "../components/DocGrid";
import FilterBuilder from "../components/FilterBuilder";
import RecordForm from "../components/RecordForm";
import type { CellMark, GridEdit, GridHandle } from "../components/ResultGrid";
import SearchDialog, { type SearchTask } from "../components/SearchDialogs";
import { SqlViewer } from "../components/SqlEditor";
import { Button, Confirm, cx, IconButton, Input, Menu, TextArea, type MenuItem } from "../components/ui";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { activeSorts, newSort, type FilterNode, type FilterOp, type SortRule } from "../lib/filter";
import { formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { MessageKey } from "../locales/zh-CN";
import type { RunStatus } from "../lib/runStatus";
import {
  ALL_FIELDS,
  docColumns,
  docFilter,
  docGrid,
  enc,
  fieldValue,
  filterFields,
  findField,
  isEmptyFilter,
  isNumericType,
  META_COLUMNS,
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
import { useSettings, useToast } from "../lib/store";
import type { Cell, Column, ConnView, EditValue } from "../lib/types";

const DEFAULT_PAGE_SIZE = 500;
/** 后端一次最多取的文档数，见 service/search.rs 的 docs。 */
const MAX_PAGE_SIZE = 10_000;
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
const cellOfEdit = (v: EditValue): Cell => (v.t === "text" ? v.v : null);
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
  onDirty,
  onStatus,
}: {
  conn: ConnView;
  index: string;
  onBusy: (busy: boolean) => void;
  /** 有未提交的修改时为 true，标签标题带星号，关闭前确认。 */
  onDirty: (dirty: boolean) => void;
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
  const { settings } = useSettings();
  const size = Math.min(settings?.data.pageSize ?? DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE);
  const [page, setPage] = useState<DocsPage | null>(null);
  const [cursors, setCursors] = useState<Cursor[]>([{}]);
  const [loading, setLoading] = useState(false);
  const [counting, setCounting] = useState(false);
  const [view, setView] = useState<"grid" | "form" | "json">("grid");
  const [formIndex, setFormIndex] = useState(0);
  const [formCol, setFormCol] = useState<number>();
  const [longCell, setLongCell] = useState(false);
  const [longHintClosed, setLongHintClosed] = useState(false);
  const [detail, setDetail] = useState<SearchHit | null>(null);
  const [task, setTask] = useState<SearchTask | null>(null);
  /** 暂存的修改：行号 → 字段名 → 新值，提交时每篇文档发一个 _update。 */
  const [edits, setEdits] = useState<Map<number, Map<string, EditValue>>>(new Map());
  const [saving, setSaving] = useState(false);
  const [pending, setPending] = useState<(() => void) | null>(null);
  const [confirmCommit, setConfirmCommit] = useState(false);
  const seq = useRef(0);
  const ro = !!conn.readOnly;
  const editable = !ro && !mapping?.sourceDisabled;
  const dirtyCount = edits.size;
  const dirty = dirtyCount > 0;
  useEffect(() => onDirty(dirty), [dirty]);
  /** 有未提交的修改时先确认放弃。 */
  const guard = (fn: () => void) => {
    if (dirty) setPending(() => fn);
    else fn();
  };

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
      setEdits(new Map());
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

  // 设置里的每页行数改了以后从第一页重新读取。
  const loadedSize = useRef(size);
  useEffect(() => {
    if (loadedSize.current === size) return;
    loadedSize.current = size;
    guard(() => void first({ size }));
  }, [size]);

  // 映射或索引被修改后重新读取映射。
  useEffect(
    () =>
      onSearchChanged((id) => {
        if (id === conn.id) searchStore.loadMapping(conn.id, index, true).catch(() => {});
      }),
    [],
  );

  const columns = useMemo<Column[]>(
    () => [{ name: ALL_FIELDS, typeName: "", numeric: false }, ...fields.map((f) => ({ name: f.path, typeName: f.type, numeric: isNumericType(f.type) }))],
    [fields],
  );
  const sortColumns = useMemo<Column[]>(
    () => [
      ...fields.filter((f) => f.sortField && !f.multi).map((f) => ({ name: f.path, typeName: f.type, numeric: isNumericType(f.type) })),
      { name: "_score", typeName: "float", numeric: true },
    ],
    [fields],
  );
  const typeOf = (path: string) => fields.find((f) => f.path === path)?.type ?? "";
  const sortFieldOf = (column: string) => (column === "_score" ? column : findField(mapping?.fields ?? [], column)?.sortField);

  const draftFilter = useMemo(() => docFilter(nodes, fields), [nodes, fields]);
  const draftSort = useMemo(
    () =>
      activeSorts(sorts).flatMap((s): SortKey[] => {
        const field = sortFieldOf(s.column);
        return field ? [{ field, desc: s.desc, column: s.column }] : [];
      }),
    [sorts, mapping],
  );
  const useDsl = dslMode && dslDirty;
  const draftKey = useDsl ? JSON.stringify({ dsl: dsl.trim() }) : JSON.stringify(draftFilter);
  const unapplied = draftKey !== appliedKey || sortKeyText(draftSort) !== sortKeyText(sort);
  const appliedRules = applied.query !== undefined ? 1 : applied.filter ? countRules(applied.filter.nodes) + (applied.filter.text ? 1 : 0) : 0;
  const hasApplied = appliedRules > 0 || sort.length > 0;
  const activeCount = appliedRules + sort.length;
  const canClear = hasApplied || nodes.length > 0 || sorts.length > 0 || !!dsl.trim();

  const togglePanel = () =>
    setPanelOpen((v) => {
      localStorage.setItem(FILTER_OPEN_KEY, v ? "0" : "1");
      return !v;
    });

  const applyAll = () => guard(applyNow);
  const applyNow = () => {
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
      next = query === undefined ? {} : { query };
    } else next = isEmptyFilter(draftFilter) ? {} : { filter: draftFilter };
    setDslError("");
    setApplied(next);
    setAppliedKey(draftKey);
    setSort(draftSort);
    first({ applied: next, sort: draftSort });
  };

  const clearAll = () => guard(clearNow);
  const clearNow = () => {
    setNodes([]);
    setSorts([]);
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
  const hits = useMemo(() => page?.hits ?? [], [page]);
  const base = useMemo(() => docGrid(hits, docColumns(hits, mapping), mapping), [hits, mapping]);
  const gridColumns = base.columns;
  const gridRows = useMemo(
    () =>
      base.rows.map((row, r) => {
        const e = edits.get(r);
        return e ? row.map((v, c) => (e.has(gridColumns[c].name) ? cellOfEdit(e.get(gridColumns[c].name)!) : v)) : row;
      }),
    [base, edits],
  );
  const formAt = Math.min(formIndex, Math.max(0, hits.length - 1));

  const metaColumn = (c: number) => (META_COLUMNS as readonly string[]).includes(gridColumns[c]?.name ?? "");
  const cellMark = (r: number, c: number): CellMark => (edits.get(r)?.has(gridColumns[c]?.name ?? "") ? "edited" : undefined);
  const onEdit = (r: number, c: number, v: EditValue) => {
    const name = gridColumns[c]?.name;
    if (!name || metaColumn(c) || !hits[r]) return;
    const orig = base.rows[r][c];
    const same = (v.t === "null" && orig === null) || (v.t === "text" && orig === v.v);
    setEdits((m) => {
      const next = new Map(m);
      const row = new Map(next.get(r));
      if (same) row.delete(name);
      else row.set(name, v);
      if (row.size) next.set(r, row);
      else next.delete(r);
      return next;
    });
  };
  const revertCell = (r: number, c: number) => onEdit(r, c, base.rows[r][c] === null ? { t: "null" } : { t: "text", v: base.rows[r][c] as string });

  const requestCommit = () => {
    if (!dirty || saving) return;
    if (conn.production) setConfirmCommit(true);
    else void commit();
  };
  /** 每篇改过的文档发一个 _update，只带改过的字段；带上读取时的 seq_no，期间被别人改过时失败。 */
  const commit = async () => {
    const typeOfField = (name: string) => mapping?.fields.find((f) => f.name === name && !f.multi)?.type ?? "";
    const docs: { r: number; hit: SearchHit; doc: Record<string, unknown> }[] = [];
    for (const [r, row] of [...edits].sort((a, b) => a[0] - b[0])) {
      const hit = hits[r];
      if (!hit) continue;
      const doc: Record<string, unknown> = {};
      for (const [name, v] of row) {
        const x = fieldValue(v, typeOfField(name), hit._source?.[name]);
        if (!x) {
          toast.error(t("search.doc.fieldInvalid", { id: hit._id, field: name }));
          return;
        }
        doc[name] = x.value;
      }
      docs.push({ r, hit, doc });
    }
    setSaving(true);
    onBusy(true);
    let done = 0;
    try {
      for (const { r, hit, doc } of docs) {
        const q = Object.entries({ routing: hit._routing, if_seq_no: hit._seq_no, if_primary_term: hit._primary_term, refresh: "wait_for" })
          .filter(([, v]) => v !== undefined && v !== null && v !== "")
          .map(([k, v]) => `${k}=${encodeURIComponent(String(v))}`)
          .join("&");
        const res = await searchApi.exec<{ _seq_no?: number; _primary_term?: number; _version?: number }>(
          conn.id,
          "POST",
          `/${enc(hit._index)}/_update/${encodeURIComponent(hit._id)}?${q}`,
          { doc },
        );
        const patched: SearchHit = {
          ...hit,
          _source: { ...(hit._source ?? {}), ...doc },
          _seq_no: res?._seq_no ?? hit._seq_no,
          _primary_term: res?._primary_term ?? hit._primary_term,
          _version: res?._version ?? hit._version,
        };
        setPage((p) => (p ? { ...p, hits: p.hits.map((h, i) => (i === r ? patched : h)) } : p));
        setDetail((d) => (d && d._id === hit._id && d._index === hit._index ? patched : d));
        setEdits((m) => {
          const next = new Map(m);
          next.delete(r);
          return next;
        });
        done++;
      }
      toast.success(t("search.doc.updated", { n: done }));
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
      onBusy(false);
    }
  };

  const gridEdit: GridEdit | undefined = editable
    ? {
        rowMark: () => undefined,
        cellMark,
        onEdit,
        onDeleteRows: (rs) => remove(rs.map((r) => hits[r]).filter(Boolean)),
        readOnly: metaColumn,
        menu: (r, c) => (cellMark(r, c) ? [{ label: t("table.revertCell"), icon: <Undo2 size={14} />, divider: true, onClick: () => revertCell(r, c) }] : []),
      }
    : undefined;
  const nextCursor: Cursor | null = !page || hits.length < size ? null : page.pit ? (page.next ? { after: page.next } : null) : { from: from + size };
  const blocked = !!nextCursor && !page?.pit && page?.window !== undefined && from + size >= page.window;

  const next = () =>
    guard(async () => {
      if (!nextCursor || blocked) return;
      if (await load(nextCursor, false)) setCursors((c) => [...c, nextCursor]);
    });
  const prev = () =>
    guard(async () => {
      if (cursors.length < 2) return;
      const list = cursors.slice(0, -1);
      if (await load(list[list.length - 1], false)) setCursors(list);
    });

  const onSort = (column: string, desc: boolean | null) => {
    let next: SortKey[] = [];
    if (desc !== null) {
      const field = sortFieldOf(column);
      if (!field) return toast.info(t("search.docs.cannotSort", { name: column }));
      next = [{ field, desc, column }];
    }
    guard(() => {
      setSorts(desc === null ? [] : [newSort(column, desc)]);
      setSort(next);
      first({ sort: next });
    });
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

  const exportButton = (
    <Button
      size="sm"
      variant="ghost"
      className="shrink-0"
      icon={<Download size={13} />}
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
      {t("export.title")}
    </Button>
  );

  const reload = () => guard(() => void load(cur, false));
  const selectedHits = () => {
    if (view === "form") return hits[formAt] ? [hits[formAt]] : [];
    const rows = grid.current?.rangeRows() ?? [];
    return rows.map((r) => hits[r]).filter(Boolean);
  };
  /** 打开表单视图，定位到表格里选中的单元格。 */
  const openForm = () => {
    if (view === "grid") {
      const cell = grid.current?.selected();
      setFormCol(cell?.c);
      if (cell) setFormIndex(cell.r);
    }
    setView("form");
  };
  const longHint = longCell && view === "grid" && hits.length > 0 && !longHintClosed;
  const edit = (hit?: SearchHit) => guard(() => void openEdit(hit));
  const openEdit = async (hit?: SearchHit) => {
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
    setTask({ type: "editDoc", conn, index, hit, onSaved: () => void load(cur, false) });
  };
  const remove = (list: SearchHit[]) => list.length && guard(() => setTask({ type: "deleteDocs", conn, hits: list, onDone: () => void load(cur, false) }));

  const cellMenu = (r: number): MenuItem[] => {
    const hit = hits[r];
    if (!hit) return [];
    return [
      { label: t("search.doc.view"), icon: <PanelRight size={14} />, divider: true, onClick: () => setDetail(hit) },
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
        {editable && (
          <>
            <Button size="sm" variant="ghost" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || saving} onClick={requestCommit}>
              {t("table.commit")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Undo2 size={14} />} disabled={!dirty || saving} onClick={() => setEdits(new Map())}>
              {t("table.revert")}
            </Button>
            {dirty && <span className="text-xs text-amber-600 dark:text-amber-400">{t("table.pending", { n: dirtyCount })}</span>}
            <span className="mx-0.5 h-3.5 w-px bg-line" />
          </>
        )}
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
        <Menu
          panelClassName="w-64"
          trigger={(open) => (
            <Button
              size="sm"
              variant="ghost"
              icon={<ListChecks size={14} />}
              className={cx(source.length > 0 && "bg-accent/10 text-accent hover:bg-accent/16")}
              disabled={!mapping?.fields.length}
              onClick={open}
            >
              {t("search.docs.columns")}
              {source.length > 0 && (
                <span className="ml-0.5 inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 text-[10px] font-semibold text-white tabular-nums">
                  {source.length}
                </span>
              )}
            </Button>
          )}
          footer={
            <SourcePicker
              fields={(mapping?.fields ?? []).filter((f) => !f.multi).map((f) => f.path)}
              value={source}
              onApply={(v) =>
                guard(() => {
                  setSource(v);
                  first({ source: v });
                })
              }
            />
          }
        />
        <span className="flex-1" />
        {!panelOpen && exportButton}
        <span className="mx-0.5 h-3.5 w-px bg-line" />
        {(
          [
            ["grid", <Rows3 size={14} />, t("table.gridView")],
            ["form", <SquareStack size={14} />, t("table.formView")],
            ["json", <Braces size={14} />, t("search.docs.jsonView")],
          ] as const
        ).map(([v, icon, label]) => (
          <span key={v} className="relative">
            <Button
              size="sm"
              variant="ghost"
              className={cx("shrink-0", view === v && "bg-accent/10 text-accent hover:bg-accent/16")}
              icon={icon}
              disabled={v === "form" && !hits.length}
              onClick={() => view !== v && (v === "form" ? openForm() : setView(v))}
            >
              {label}
            </Button>
            {v === "form" && longHint && (
              <div className="absolute top-full right-0 z-30 mt-1.5 flex items-center gap-2 rounded-lg border border-line bg-surface py-1.5 pr-1.5 pl-3 text-xs whitespace-nowrap shadow-lg">
                <span className="absolute -top-1 right-2.5 size-2 rotate-45 border-t border-l border-line bg-surface" />
                <span className="text-ink">{t("table.longCellHint")}</span>
                <Button size="sm" variant="primary" onClick={openForm}>
                  {t("table.longCellOpen")}
                </Button>
                <IconButton label={t("common.close")} size="sm" className="size-5" onClick={() => setLongHintClosed(true)}>
                  <X size={12} />
                </IconButton>
              </div>
            )}
          </span>
        ))}
      </div>
      {panelOpen && (
        <FilterBuilder
          columns={columns}
          opsOf={(c) => (c === ALL_FIELDS ? ["queryString"] : searchOpsFor(typeOf(c)))}
          opLabel={(op) => (OP_LABEL[op] ? t(OP_LABEL[op]) : undefined)}
          columnLabel={(c) => (c === ALL_FIELDS ? t("search.filter.quick") : undefined)}
          valuePlaceholder={(c) => (c === ALL_FIELDS ? t("search.filter.quickPlaceholder") : undefined)}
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
          actions={exportButton}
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
          {view === "form" && hits.length > 0 ? (
            <RecordForm
              columns={gridColumns}
              info={[]}
              rows={gridRows}
              index={formAt}
              keyCols={[0]}
              rowMark={() => undefined}
              edited={(r) => edits.has(r)}
              cellMark={(c) => cellMark(formAt, c)}
              onEdit={editable ? (c, v) => onEdit(formAt, c, v) : undefined}
              readOnly={metaColumn}
              onMove={setFormIndex}
              focusCol={formCol}
            />
          ) : view !== "json" ? (
            <DocGrid
              ref={grid}
              connId={conn.id}
              index={index}
              columns={gridColumns}
              rows={gridRows}
              rowOffset={page?.pit ? (pageNo - 1) * size : from}
              sort={sort}
              onSort={onSort}
              onActivate={(r) => setDetail(hits[r] ?? null)}
              cellMenu={cellMenu}
              edit={gridEdit}
              onRefresh={reload}
              refreshing={loading || saving}
              idWarning={page?.idSort ? t("search.warn.idSort") : undefined}
              onLongCell={setLongCell}
            />
          ) : (
            <SqlViewer kind={conn.kind} language="json" value={JSON.stringify(hits, null, 2)} className="flex-1" />
          )}
        </div>
        {view === "grid" && detail && (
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
      <div className="flex h-9 shrink-0 items-center gap-1 border-t border-line pr-3 pl-1.5 text-xs text-muted">
        {!ro && (
          <>
            <Button size="sm" variant="ghost" icon={<Plus size={14} />} onClick={() => edit()}>
              {t("table.addRow")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Minus size={14} />} disabled={!hits.length} onClick={() => remove(selectedHits())}>
              {t("table.deleteRow")}
            </Button>
          </>
        )}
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
      <Confirm
        open={!!pending}
        title={t("table.discardTitle")}
        message={t("table.discardMessage", { n: dirtyCount })}
        confirmText={t("table.discard")}
        danger
        onConfirm={() => {
          setEdits(new Map());
          pending?.();
        }}
        onClose={() => setPending(null)}
      />
      <Confirm
        open={confirmCommit}
        title={t("conn.productionConfirmTitle")}
        message={t("conn.productionConfirmCommit", { name: conn.name, n: dirtyCount })}
        confirmText={t("table.commit")}
        danger
        onConfirm={() => void commit()}
        onClose={() => setConfirmCommit(false)}
      />
    </div>
  );
}
