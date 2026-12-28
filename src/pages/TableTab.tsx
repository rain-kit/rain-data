import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronsLeft,
  Copy,
  Download,
  ExternalLink,
  FileCode2,
  Filter,
  Hash,
  Link2,
  ListChecks,
  Loader2,
  Lock,
  Minus,
  Plus,
  RefreshCw,
  Rows3,
  SquareStack,
  Undo2,
  X,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import ColumnPicker from "../components/ColumnPicker";
import ConnFlags from "../components/ConnFlags";
import ExportDialog from "../components/ExportDialog";
import FilterBuilder from "../components/FilterBuilder";
import { useGridFind } from "../components/FindBar";
import FkPicker, { type FkTarget } from "../components/FkPicker";
import MutationBar from "../components/MutationBar";
import RecordForm from "../components/RecordForm";
import { SqlText } from "../components/SqlEditor";
import ResultGrid, { type CellMark, type GridEdit, type GridHandle, type GridLayout, type RowMark } from "../components/ResultGrid";
import { Button, Confirm, ContextMenu, cx, Dialog, IconButton, Menu, Switch, type MenuItem } from "../components/ui";
import { dbApi, ErrorCode, errorCode, errorMessage, fileApi, tabApi } from "../lib/api";
import { useDb } from "../lib/db";
import {
  activeSorts,
  columnChoices,
  conditionSql,
  countActiveConds,
  dateKind,
  editChoice,
  filterSql,
  isNumericType,
  needsCast,
  newCond,
  newGroup,
  newSort,
  orderSql,
  sameSorts,
  type Condition,
  type FilterColumn,
  type FilterNode,
  type FilterOp,
  type SortRule,
} from "../lib/filter";
import { fileName, formatDuration, formatNumber, qualified } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import type { RunStatus } from "../lib/runStatus";
import { isCancelled, useTabSession } from "../lib/session";
import { useSettings, useToast } from "../lib/store";
import type { ApiErrorBody, Cell, CellReq, Change, Column, ConnView, EditImpact, EditReq, EditValue, ForeignKeyDef, PageReq, PageResult, Sort, TableMeta } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  table: string;
  /** 这个标签正在显示。 */
  active: boolean;
  /** 从外部设置并应用过滤条件（例如从外键跳转过来），n 变化时应用一次。 */
  filterRequest?: { text: string; n: number };
  onBusy: (busy: boolean) => void;
  onDirty: (dirty: boolean) => void;
  /** 打开另一张表并按 filter 过滤。 */
  onOpenTable?: (database: string, schema: string, table: string, filter: string) => void;
  /** 读取当前页的语句、行数和用时，显示在底部栏。 */
  onStatus?: (status: RunStatus | null) => void;
  /** 数据库已经不存在时关掉这个标签。 */
  onClose?: () => void;
}

/** 连接或切到这个库失败，是因为库已经被删掉。MySQL 1049，PostgreSQL 则是 database does not exist。 */
function missingDatabase(e: unknown): boolean {
  const text = errorMessage(e);
  return /\bERROR 1049\b/i.test(text) || /unknown database/i.test(text) || /database .+ does not exist/i.test(text) || /数据库.+不存在/.test(text);
}

/** 一处修改和它所在的行，顺序和 EditReq.changes 一致。 */
interface ChangeRef {
  op: Change["op"];
  r: number;
}

const toCell = (v: EditValue): Cell => (v.t === "text" ? v.v : v.t === "file" ? { hex: v.v.hex, len: v.v.len } : null);

/** 十六进制查看时最多读取的字节数。 */
const HEX_VIEW_BYTES = 64 * 1024;
const FILTER_OPEN_KEY = "table.filterOpen";

/** 表数据标签：分页浏览、排序、过滤，有主键或唯一键时可以编辑，修改先暂存，提交时在一个事务里执行。 */
export default function TableTab({ conn, database, schema, table, active, filterRequest, onBusy, onDirty, onOpenTable, onStatus, onClose }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const km = useKeymap();
  const { settings } = useSettings();
  const session = useTabSession(conn.id, database);
  const wantedSize = settings?.data.pageSize ?? 500;
  const [pageSize, setPageSize] = useState(wantedSize);
  const [page, setPage] = useState(0);
  const [panelOpen, setPanelOpen] = useState(() => !!filterRequest?.text.trim() || localStorage.getItem(FILTER_OPEN_KEY) !== "0");
  /** 直接编写 WHERE；默认用可视化按列筛选，从外键跳转打开时带了过滤条件就显示 SQL 模式。 */
  const [sqlMode, setSqlMode] = useState(!!filterRequest?.text.trim());
  const [nodes, setNodes] = useState<FilterNode[]>([]);
  const [rawFilter, setRawFilter] = useState(filterRequest?.text ?? "");
  const [rawDirty, setRawDirty] = useState(!!filterRequest?.text.trim());
  const [sorts, setSorts] = useState<SortRule[]>([]);
  const [appliedFilter, setAppliedFilter] = useState(filterRequest?.text.trim() ?? "");
  const [appliedSort, setAppliedSort] = useState<Sort[]>([]);
  const [exporting, setExporting] = useState(false);
  const [countOpen, setCountOpen] = useState(false);
  const [counting, setCounting] = useState(false);
  const [countResult, setCountResult] = useState<{ n: number; ms: number; sql: string; unapplied: boolean } | null>(null);
  const [countError, setCountError] = useState<string | null>(null);
  const [data, setData] = useState<PageResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [meta, setMeta] = useState<TableMeta | null>(null);
  const [metaError, setMetaError] = useState<string | null>(null);
  const [edits, setEdits] = useState<Map<number, Map<number, EditValue>>>(new Map());
  const [deleted, setDeleted] = useState<Set<number>>(new Set());
  const [added, setAdded] = useState<EditValue[][]>([]);
  const [saving, setSaving] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [pending, setPending] = useState<(() => void) | null>(null);
  const [confirmCommit, setConfirmCommit] = useState(false);
  /** 修改由服务器在后台进行的表（caps.mutations）默认只读，要先打开编辑。 */
  const [editOn, setEditOn] = useState(false);
  /** 这类表提交前的确认：影响的不是正好一行的修改，rows 是各处修改所在的行。 */
  const [impact, setImpact] = useState<{ hits: EditImpact[]; refs: ChangeRef[] } | null>(null);
  /** 每次提交了后台进行的修改加一，MutationBar 开始查看进度。 */
  const [mutationTick, setMutationTick] = useState(0);
  const [form, setForm] = useState<number | null>(null);
  /** 切换到记录表单时表格里选中的列，表单打开后定位到这一列。 */
  const [formCol, setFormCol] = useState<number | undefined>();
  /** 选中的单元格内容在表格里显示不全，提示切换到记录表单；关掉后这个标签里不再提示。 */
  const [longCell, setLongCell] = useState(false);
  const [longHintClosed, setLongHintClosed] = useState(false);
  /** 右键表格空白处时的菜单位置。 */
  const [refreshAt, setRefreshAt] = useState<{ x: number; y: number } | null>(null);
  /** 正在为第 r 行选择外键 fk 的参考值。 */
  const [picking, setPicking] = useState<{ r: number; c: number; fk: ForeignKeyDef } | null>(null);
  const grid = useRef<GridHandle>(null);
  const countSeq = useRef(0);
  /** 表结构读失败是因为连接会话已经没了；下次读取数据前先重新连接。 */
  const metaGone = useRef(false);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  /** 隐藏和冻结的列；切换到记录表单时表格会卸载，放在这里保留。 */
  const [gridLayout, setGridLayout] = useState<GridLayout | null>(null);
  const seq = useRef(0);

  const req = (p = page, filter = appliedFilter, sort = appliedSort): PageReq => ({
    database,
    schema,
    table,
    page: p,
    pageSize,
    sort,
    filter,
  });

  const clearChanges = () => {
    setEdits(new Map());
    setDeleted(new Set());
    setAdded([]);
  };

  /** 数据库已经不在了就关掉标签。重复进入时不再提示；打开连接失败时提示已经弹出过。 */
  const closedForMissing = useRef(false);
  const closeIfMissing = (e: unknown, toasted = false) => {
    if (!missingDatabase(e)) return false;
    if (closedForMissing.current) return true;
    closedForMissing.current = true;
    if (!toasted) toast.error(e);
    onCloseRef.current?.();
    return true;
  };

  const load = async (p = page, filter = appliedFilter, sort = appliedSort) => {
    // 会话已经没了：先丢掉界面上的打开状态，再按当前库重新连上。
    if (metaGone.current) {
      db.forget(conn.id);
      session.reset();
    }
    const n = ++seq.current;
    setLoading(true);
    try {
      const r = await session.call((id) => tabApi.page(id, req(p, filter, sort)));
      if (n !== seq.current) return;
      setData(r);
      setError(null);
      clearChanges();
      setForm((f) => (f === null ? null : Math.min(f, Math.max(0, r.rows.length - 1))));
      if (metaGone.current) void loadMeta();
    } catch (e) {
      if (n !== seq.current) return;
      if (isCancelled(e)) {
        closeIfMissing(db.openError(conn.id), true);
        return;
      }
      if (closeIfMissing(e)) return;
      setError(errorMessage(e));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, [page, appliedSort, appliedFilter, pageSize]);

  useEffect(() => {
    if (!onStatus) return;
    if (!data && !loading && !error) return onStatus(null);
    onStatus({
      sql: data?.sql ?? "",
      state: loading ? "running" : error ? "error" : "done",
      error: error ?? undefined,
    });
  }, [data, loading, error]);

  const loadMeta = async () => {
    // 连接还没打开时直接读表结构会报“会话不存在”，先打开再读。
    let info = await db.open(conn.id);
    if (!info) {
      closeIfMissing(db.openError(conn.id), true);
      return;
    }
    for (let retried = false; ; retried = true) {
      try {
        const m = await dbApi.tableMeta(conn.id, database, schema, table);
        setMeta(m);
        setMetaError(null);
        metaGone.current = false;
        return;
      } catch (e) {
        if (!retried && errorCode(e) === ErrorCode.sessionNotFound) {
          db.forget(conn.id);
          info = await db.open(conn.id);
          if (!info) {
            closeIfMissing(db.openError(conn.id), true);
            return;
          }
          continue;
        }
        if (closeIfMissing(e)) return;
        metaGone.current = errorCode(e) === ErrorCode.sessionNotFound;
        setMetaError(errorMessage(e));
        return;
      }
    }
  };
  useEffect(() => {
    void loadMeta();
  }, []);

  const base = data?.rows ?? [];
  const n = base.length;
  const dirtyCount = deleted.size + [...edits.keys()].filter((r) => !deleted.has(r)).length + added.length;
  const dirty = dirtyCount > 0;

  useEffect(() => {
    onBusy(loading || saving);
  }, [loading, saving]);
  useEffect(() => {
    onDirty(dirty);
  }, [dirty]);

  // 设置里改了每页行数：有未提交的修改时等提交或撤销后再用新的，不然重新读取会丢掉修改。
  useEffect(() => {
    if (!dirty) setPageSize(wantedSize);
  }, [wantedSize, dirty]);

  /** 有未提交的修改时，先确认放弃再执行 fn。 */
  const guard = (fn: () => void) => {
    if (dirty) setPending(() => fn);
    else fn();
  };
  const refreshing = loading || saving;
  /** 重新读取当前页。有未提交的修改时先确认放弃。 */
  const refresh = () => guard(() => void load());
  const onBlankMenu = (e: React.MouseEvent) => {
    if (e.defaultPrevented) return;
    const el = e.target as HTMLElement;
    // 输入框保留系统菜单，方便复制和粘贴。
    if (el.closest("input, textarea, select")) return;
    e.preventDefault();
    setRefreshAt({ x: e.clientX, y: e.clientY });
  };

  // 结果里找不到定位行的列（例如列名大小写不同）时也不能编辑；首次加载完成前先退回 meta 的列信息供筛选器选择。
  const columns: Column[] = useMemo(
    () =>
      data?.columns ??
      meta?.columns.map((c) => ({
        name: c.name,
        typeName: c.typeName,
        numeric: isNumericType(c.typeName, conn.kind),
      })) ??
      [],
    [data, meta],
  );
  /** 枚举、SET、布尔列的固定选项，按列名查找。 */
  const choices = useMemo(() => columnChoices(meta), [meta]);
  const filterInfo = useMemo(() => {
    const byName = new Map(columns.map((c) => [c.name, c]));
    return (name: string): FilterColumn => {
      const col = byName.get(name);
      return { numeric: !!col?.numeric, date: col ? dateKind(col.typeName, conn.kind) : null, set: choices.get(name)?.kind === "set", cast: !!col && needsCast(col.typeName, conn.kind) };
    };
  }, [columns, choices]);
  const builderWhere = useMemo(() => filterSql(conn.kind, nodes, filterInfo), [conn.kind, nodes, filterInfo]);
  const shownRaw = rawDirty ? rawFilter : builderWhere;
  const draftFilter = (sqlMode ? shownRaw : builderWhere).trim();
  const draftSort = useMemo(() => activeSorts(sorts), [sorts]);
  const previewOrder = useMemo(() => orderSql(conn.kind, draftSort), [conn.kind, draftSort]);
  const unapplied = draftFilter !== appliedFilter || !sameSorts(draftSort, appliedSort);
  const hasApplied = !!appliedFilter || appliedSort.length > 0;
  const canClear = hasApplied || nodes.length > 0 || !!shownRaw.trim() || sorts.length > 0;
  const activeCount =
    (appliedFilter ? (!sqlMode && appliedFilter === builderWhere ? Math.max(1, countActiveConds(nodes)) : 1) : 0) + appliedSort.length;

  const togglePanel = () =>
    setPanelOpen((v) => {
      const next = !v;
      localStorage.setItem(FILTER_OPEN_KEY, next ? "1" : "0");
      return next;
    });

  const onNodesChange = (next: FilterNode[]) => {
    setNodes(next);
    setRawDirty(false);
  };

  const onRawChange = (v: string) => {
    setRawFilter(v);
    setRawDirty(true);
  };

  const onSqlModeChange = (nextSql: boolean) => {
    if (nextSql && !rawDirty) setRawFilter(builderWhere);
    setSqlMode(nextSql);
  };

  const applyAll = () =>
    guard(() => {
      const nextFilter = draftFilter;
      const nextSort = draftSort;
      if (!sqlMode) {
        setRawFilter(nextFilter);
        setRawDirty(false);
      }
      const same = page === 0 && nextFilter === appliedFilter && sameSorts(nextSort, appliedSort);
      setPage(0);
      setAppliedFilter(nextFilter);
      setAppliedSort(nextSort);
      if (same) load(0, nextFilter, nextSort);
    });

  const clearAll = () =>
    guard(() => {
      setNodes([]);
      setRawFilter("");
      setRawDirty(false);
      setSorts([]);
      const same = page === 0 && !appliedFilter && !appliedSort.length;
      setPage(0);
      setAppliedFilter("");
      setAppliedSort([]);
      if (same) load(0, "", []);
    });

  const handledFilter = useRef(filterRequest?.n);
  useEffect(() => {
    if (!filterRequest || filterRequest.n === handledFilter.current) return;
    handledFilter.current = filterRequest.n;
    setPanelOpen(true);
    setSqlMode(true);
    setRawFilter(filterRequest.text);
    setRawDirty(true);
    guard(() => {
      const f = filterRequest.text.trim();
      const same = page === 0 && f === appliedFilter;
      setPage(0);
      setAppliedFilter(f);
      if (same) load(0, f, appliedSort);
    });
  }, [filterRequest?.n]);

  /** 列头右键菜单：按这一列排序（替换现有排序）或取消排序，同时同步到排序方式面板。 */
  const applyColumnSort = (column: string, desc: boolean | null) => {
    const next: Sort[] = desc === null ? [] : [{ column, desc }];
    if (next.length === appliedSort.length && next.every((s, i) => s.column === appliedSort[i].column && s.desc === appliedSort[i].desc)) return;
    guard(() => {
      setSorts(next.map((s) => newSort(s.column, s.desc)));
      setPage(0);
      setAppliedSort(next);
    });
  };
  const keyIdx = useMemo(() => (meta ? meta.key.map((k) => columns.findIndex((c) => c.name === k)) : []), [meta, columns]);
  const keyCols = useMemo(() => (keyIdx.every((i) => i >= 0) ? keyIdx : []), [keyIdx]);
  const mutations = conn.caps.mutations;
  const canEdit = !conn.readOnly && !!meta && meta.key.length > 0 && keyIdx.every((i) => i >= 0);
  const editable = canEdit && (!mutations || editOn);
  const readOnlyReason = conn.readOnly ? t("table.readOnlyConn") : (metaError ?? (meta && !canEdit ? t(mutations ? "table.noMutation" : "table.noKey") : null));
  const lockedCols = useMemo(() => {
    const locked = new Set(meta?.locked);
    return columns.map((c) => locked.has(c.name));
  }, [meta, columns]);
  /** 已有的行里不能改的列（排序键、分区键），新增的行可以填。 */
  const isLocked = (r: number, c: number) => r < n && !!lockedCols[c];
  const sqlTable = useMemo(
    () => ({ kind: conn.kind, name: qualified(conn.kind, database, schema, table), key: meta?.key ?? [] }),
    [conn.kind, database, schema, table, meta],
  );

  const rows = useMemo(
    () => [
      ...base.map((row, r) => {
        const e = edits.get(r);
        return e ? row.map((v, c) => (e.has(c) ? toCell(e.get(c)!) : v)) : row;
      }),
      ...added.map((vals) => vals.map(toCell)),
    ],
    [base, edits, added],
  );
  const inForm = form !== null;
  const colSig = useMemo(() => columns.map((c) => c.name).join("\u0001"), [columns]);
  const hiddenCols = useMemo(() => new Set(gridLayout?.sig === colSig ? gridLayout.hidden : []), [gridLayout, colSig]);
  /** 表格里只查正在显示的列；记录表单会列出全部列。 */
  const searchCols = useMemo(
    () => columns.map((_, i) => i).filter((i) => inForm || !hiddenCols.has(i)),
    [inForm, columns, hiddenCols],
  );
  const pickColumns = (names: string[]) => {
    const keep = new Set(names);
    const hidden = keep.size ? columns.flatMap((c, i) => (keep.has(c.name) ? [] : [i])) : [];
    setGridLayout({ sig: colSig, hidden, frozenTo: gridLayout?.sig === colSig ? gridLayout.frozenTo : null });
  };
  const rowMark = (r: number): RowMark => (r >= n ? "new" : deleted.has(r) ? "deleted" : undefined);
  const cellMark = (r: number, c: number): CellMark => {
    const v = r >= n ? added[r - n]?.[c] : edits.get(r)?.get(c);
    if (!v) return undefined;
    return v.t === "default" ? "default" : r >= n ? undefined : "edited";
  };

  // 提交和重新读取期间不能改：读完后按新数据显示，这时的修改留不住。
  const onEdit = (r: number, c: number, v: EditValue) => {
    if (refreshing) return;
    if (r >= n) {
      setAdded((a) => a.map((row, i) => (i === r - n ? row.map((x, j) => (j === c ? v : x)) : row)));
      return;
    }
    if (deleted.has(r) || isLocked(r, c)) return;
    const orig = base[r][c];
    const same = (v.t === "null" && orig === null) || (v.t === "text" && orig === v.v);
    setEdits((m) => {
      const next = new Map(m);
      const row = new Map(next.get(r));
      if (same) row.delete(c);
      else row.set(c, v);
      if (row.size) next.set(r, row);
      else next.delete(r);
      return next;
    });
  };

  const revertCell = (r: number, c: number) => {
    if (refreshing) return;
    setEdits((m) => {
      const next = new Map(m);
      const row = new Map(next.get(r));
      row.delete(c);
      if (row.size) next.set(r, row);
      else next.delete(r);
      return next;
    });
  };

  /** 每列所在的外键。 */
  const colFks = useMemo(() => columns.map((col) => (meta?.foreignKeys ?? []).filter((fk) => fk.columns.includes(col.name))), [meta, columns]);
  const colIndex = (name: string) => columns.findIndex((col) => col.name === name);
  const fkTarget = (fk: ForeignKeyDef): FkTarget => ({
    ...(conn.caps.schemas ? { database, schema: fk.refSchema || schema } : { database: fk.refSchema || database, schema }),
    table: fk.refTable,
    columns: fk.refColumns,
  });
  /** 参考表里第 r 行引用的记录的过滤条件；外键的值有 NULL、二进制值或默认值时为 null。 */
  const fkWhere = (r: number, fk: ForeignKeyDef): string | null => {
    const conds: string[] = [];
    for (const [i, name] of fk.columns.entries()) {
      const c = colIndex(name);
      const v = rows[r]?.[c];
      if (c < 0 || typeof v !== "string") return null;
      conds.push(conditionSql(conn.kind, { column: fk.refColumns[i], op: "eq", value: v, value2: "" }, { numeric: columns[c].numeric }));
    }
    return conds.join(" AND ");
  };
  const openRef = (r: number, fk: ForeignKeyDef) => {
    const where = fkWhere(r, fk);
    if (where === null || !onOpenTable) return;
    const to = fkTarget(fk);
    onOpenTable(to.database, to.schema, to.table, where);
  };
  const fkMenu = (r: number, c: number): MenuItem[] =>
    onOpenTable
      ? (colFks[c] ?? []).map((fk, i) => ({
          label: t("fk.open", { table: fk.refTable }),
          icon: <ExternalLink size={14} />,
          divider: i === 0,
          disabled: fkWhere(r, fk) === null,
          onClick: () => openRef(r, fk),
        }))
      : [];
  /** 按单元格的值添加筛选条件并立即应用；SQL 模式下接在原来的条件后面。 */
  const addCellFilter = (conds: Condition[]) =>
    guard(() => {
      if (!panelOpen) togglePanel();
      let nextFilter: string;
      if (sqlMode) {
        const extra = conds.map((c) => conditionSql(conn.kind, c, filterInfo(c.column))).join(" AND ");
        const cur = shownRaw.trim();
        nextFilter = cur ? `(${cur}) AND ${extra}` : extra;
        setRawFilter(nextFilter);
        setRawDirty(true);
      } else {
        // 原来的条件里有 OR 时先加括号，新条件才会作用于全部结果。
        const cur = nodes.some((x, i) => i > 0 && x.enabled && x.join === "or") ? [{ ...newGroup(), children: nodes } as FilterNode] : nodes;
        const nextNodes = [...cur, ...conds.map((c) => ({ ...newCond(c.column), ...c }) as FilterNode)];
        nextFilter = filterSql(conn.kind, nextNodes, filterInfo).trim();
        setNodes(nextNodes);
        setRawFilter(nextFilter);
        setRawDirty(false);
      }
      const same = page === 0 && nextFilter === appliedFilter;
      setPage(0);
      setAppliedFilter(nextFilter);
      if (same) load(0, nextFilter, appliedSort);
    });
  /** 单元格右键的「筛选」子菜单：按数据库里的值（不是暂存的修改）筛选，新增的行和二进制值没有。 */
  const filterMenu = (r: number, c: number): MenuItem[] => {
    const col = columns[c];
    const v = base[r]?.[c];
    if (!col || r >= n || (v !== null && typeof v === "object")) return [];
    const column = col.name;
    const cond = (op: FilterOp, value = ""): Condition => ({ column, op, value, value2: "" });
    const add = (label: string, op: FilterOp, value?: string, divider?: boolean): MenuItem => ({ label, divider, onClick: () => addCellFilter([cond(op, value)]) });
    const ordered = col.numeric || !!filterInfo(column).date;
    const items: MenuItem[] =
      v === null
        ? []
        : v === ""
          ? // 值为空字符串的条件算没填完，用“为空”代替。
            [add(t("grid.filterEq"), "isEmpty"), add(t("grid.filterNe"), "notEmpty")]
          : [
              add(t("grid.filterEq"), "eq", v),
              add(t("grid.filterNe"), "ne", v),
              ...(!ordered && !choices.has(column) ? [add(t("grid.filterContains"), "contains", v)] : []),
              ...(ordered ? [add(t("grid.filterGt"), "gt", v), add(t("grid.filterLt"), "lt", v)] : []),
            ];
    items.push(add(t("grid.filterNull"), "isNull", undefined, items.length > 0), add(t("grid.filterNotNull"), "notNull"));
    // 选中同一列的多行时可以按这些值筛选；值为空、首尾有空格或里面有逗号时没法放进列表，不提供。
    const values = [
      ...new Set(
        (grid.current?.selectedRows(c) ?? [])
          .filter((i) => i < n)
          .map((i) => base[i][c])
          .filter((x): x is string => typeof x === "string"),
      ),
    ];
    if (values.length > 1 && values.every((x) => x && x === x.trim() && !x.includes(",")) && choices.get(column)?.kind !== "set")
      items.push(add(t("grid.filterIn"), "in", values.join(", "), true));
    return [{ label: t("grid.filterBy"), icon: <Filter size={14} />, divider: true, items }];
  };
  const fkIcon = (c: number) =>
    colFks[c]?.length ? (
      <span className="flex shrink-0" title={colFks[c].map((fk) => t("fk.column", { table: fk.refTable })).join("\n")}>
        <Link2 size={12} className="text-muted" />
      </span>
    ) : null;
  const startPick = (r: number, c: number) => colFks[c]?.length && setPicking({ r, c, fk: colFks[c][0] });
  /** 把参考表选中行的值填入外键的各列。 */
  const pickValues = (values: Cell[]) => {
    if (!picking) return;
    if (values.some((v) => v !== null && typeof v === "object")) return toast.error(t("fk.binary"));
    const { r, c, fk } = picking;
    fk.columns.forEach((name, i) => {
      const ci = colIndex(name);
      const v = values[i];
      if (ci >= 0) onEdit(r, ci, typeof v === "string" ? { t: "text", v } : { t: "null" });
    });
    setPicking(null);
    if (form === null) grid.current?.select(r, c);
  };

  /** 已有的行标记删除，新增的行直接去掉。 */
  const deleteRows = (rs: number[]) => {
    if (refreshing) return;
    const drop = new Set(rs.filter((r) => r >= n).map((r) => r - n));
    if (drop.size) setAdded((a) => a.filter((_, i) => !drop.has(i)));
    const mark = rs.filter((r) => r < n);
    if (mark.length)
      setDeleted((s) => {
        const next = new Set(s);
        for (const r of mark) next.add(r);
        return next;
      });
  };

  const restoreRows = (rs: number[]) =>
    !refreshing &&
    setDeleted((s) => {
      const next = new Set(s);
      for (const r of rs) next.delete(r);
      return next;
    });

  /** 右键的行在选区里时针对选区里的所有行，否则只针对这一行。 */
  const menuRows = (r: number) => {
    const rs = grid.current?.rangeRows() ?? [];
    return rs.includes(r) ? rs : [r];
  };

  const addRow = () => {
    if (!meta || refreshing) return;
    setAdded((a) => [...a, columns.map((): EditValue => ({ t: "default" }))]);
    const r = rows.length;
    // 自增列和生成列一般不用填，从第一个其他列开始编辑。
    const auto = new Set(meta.columns.filter((c) => c.autoIncrement || c.generated).map((c) => c.name));
    const c = Math.max(0, columns.findIndex((col) => !auto.has(col.name)));
    if (form !== null) setForm(r);
    else grid.current?.select(r, c, true);
  };

  /** 自增列和生成列：自增列粘贴空值或 NULL 时不写入，留给数据库生成；生成列任何时候都不写入。 */
  const autoCols = useMemo(() => {
    const auto = new Set(meta?.columns.filter((c) => c.autoIncrement).map((c) => c.name));
    const gen = new Set(meta?.columns.filter((c) => c.generated).map((c) => c.name));
    return { auto: columns.map((c) => auto.has(c.name)), gen: columns.map((c) => gen.has(c.name)) };
  }, [meta, columns]);
  const addRows = (k: number) => {
    if (!meta || refreshing || k <= 0) return;
    setAdded((a) => [...a, ...Array.from({ length: k }, () => columns.map((): EditValue => ({ t: "default" })))]);
  };

  const deleteSelected = () => {
    const rs = form !== null ? [form] : (grid.current?.rangeRows() ?? []);
    deleteRows(rs.filter((r) => r < rows.length));
  };

  const keyOf = (r: number) => meta!.key.map((column, i) => ({ column, value: base[r][keyIdx[i]] }));
  const cellReq = (r: number, c: number): CellReq => ({ database, schema, table, key: keyOf(r), column: columns[c].name });
  /** 数据库里的值和表格里一致（不是新增的行，也没有改过）时才能从数据库读取。 */
  const unchanged = (r: number, c: number) => r < n && !edits.get(r)?.has(c);

  const gridEdit: GridEdit | undefined = editable
    ? {
        rowMark,
        cellMark,
        readOnly: (c, r) => refreshing || isLocked(r, c),
        onEdit,
        onDeleteRows: deleteRows,
        loadCell: (r, c) => (unchanged(r, c) ? session.call((id) => tabApi.cell(id, cellReq(r, c), HEX_VIEW_BYTES)) : Promise.resolve(null)),
        canSaveCell: unchanged,
        saveCell: async (r, c) => {
          try {
            const path = await session.call((id) => tabApi.saveCell(id, cellReq(r, c), `${table}_${columns[c].name}.bin`));
            if (path) toast.success(t("grid.savedFile", { file: fileName(path) }));
          } catch (e) {
            if (!isCancelled(e)) toast.error(e);
          }
        },
        loadFile: async (r, c) => {
          try {
            const f = await fileApi.pickBinary();
            if (f) onEdit(r, c, { t: "file", v: f });
          } catch (e) {
            toast.error(e);
          }
        },
        canPick: (c) => !!colFks[c]?.length,
        onPick: startPick,
        choice: (c) => editChoice(choices.get(columns[c]?.name)),
        onAddRows: addRows,
        pasteSkip: (c, v) => !!autoCols.gen[c] || (!!autoCols.auto[c] && (v.t === "null" || (v.t === "text" && v.v === ""))),
        menu: (r, c): MenuItem[] => {
          const rs = menuRows(r);
          const hint = rs.length > 1 ? t("table.rowCount", { n: rs.length }) : undefined;
          return [
            ...(cellMark(r, c) && r < n ? [{ label: t("table.revertCell"), icon: <Undo2 size={14} />, divider: true, onClick: () => revertCell(r, c) }] : []),
            rs.every((x) => x < n && deleted.has(x))
              ? { label: t("table.restoreRow"), icon: <Undo2 size={14} />, hint, divider: !cellMark(r, c), onClick: () => restoreRows(rs) }
              : { label: t("table.deleteRow"), icon: <Minus size={14} />, hint, danger: true, divider: !cellMark(r, c) || r >= n, onClick: () => deleteRows(rs) },
          ];
        },
      }
    : undefined;

  /** 先删除、再修改、最后新增，和后端执行的顺序一致。 */
  const changeRefs = (): ChangeRef[] => [
    ...[...deleted].sort((a, b) => a - b).map((r): ChangeRef => ({ op: "delete", r })),
    ...[...edits.keys()].filter((r) => !deleted.has(r)).sort((a, b) => a - b).map((r): ChangeRef => ({ op: "update", r })),
    ...added.map((_, i): ChangeRef => ({ op: "insert", r: n + i })),
  ];
  const editReq = (): EditReq => {
    const changes = changeRefs().map(({ op, r }): Change => {
      if (op === "delete") return { op, key: keyOf(r) };
      if (op === "update") return { op, key: keyOf(r), set: [...edits.get(r)!].map(([c, value]) => ({ column: columns[c].name, value })) };
      return { op, values: added[r - n].map((value, c) => ({ column: columns[c].name, value })) };
    });
    return { database, schema, table, changes };
  };

  /** 生产连接上先确认；修改在后台进行的表先数出每处影响几行，主键不保证唯一。 */
  const requestCommit = async () => {
    if (!dirty || saving) return;
    const refs = changeRefs();
    if (!mutations || refs.every((x) => x.op === "insert")) {
      if (conn.production) setConfirmCommit(true);
      else commit();
      return;
    }
    setSaving(true);
    try {
      const hits = await session.call((id) => tabApi.impact(id, editReq()));
      setImpact({ hits, refs });
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  /** 提交到一半出错，前 done 处已经生效：去掉它们，留下其余的。 */
  const dropApplied = (done: number) => {
    const applied = changeRefs().slice(0, done);
    const rowsOf = (op: Change["op"]) => new Set(applied.filter((x) => x.op === op).map((x) => x.r));
    const [gone, updated, inserted] = [rowsOf("delete"), rowsOf("update"), rowsOf("insert")];
    setDeleted((s) => new Set([...s].filter((r) => !gone.has(r))));
    setEdits((m) => new Map([...m].filter(([r]) => !updated.has(r) && !gone.has(r))));
    setAdded((a) => a.filter((_, i) => !inserted.has(n + i)));
  };

  const commit = async () => {
    setSaving(true);
    try {
      const r = await session.call((id) => tabApi.apply(id, editReq()));
      if (r.mutation) {
        toast.info(t("table.mutationStarted", { n: r.statements }));
        setMutationTick((x) => x + 1);
      } else toast.success(t("table.committed", { n: r.statements }));
      clearChanges();
      await load();
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
      const done = (e as ApiErrorBody)?.params?.done;
      if (errorCode(e) === ErrorCode.editPartial && typeof done === "string") {
        dropApplied(Number(done));
        setMutationTick((x) => x + 1);
      }
    } finally {
      setSaving(false);
    }
  };

  const showPreview = async () => {
    try {
      const sql = await session.call((id) => tabApi.editSql(id, editReq()));
      setPreview(sql.map((s) => `${s};`).join("\n"));
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    }
  };

  const copy = (text: string) =>
    writeText(text)
      .then(() => toast.success(t("common.copied")))
      .catch(toast.error);

  /** 当前页里查找，可以编辑时还能替换：没有删除的行里的文本值，生成列不写入。 */
  const find = useGridFind({
    active,
    rows,
    cols: searchCols,
    grid,
    form,
    setForm,
    reload: data,
    replace: editable ? { replaceable: (h) => !refreshing && rowMark(h.r) !== "deleted" && !autoCols.gen[h.c] && !isLocked(h.r, h.c), onEdit } : undefined,
  });

  // Ctrl+S 提交。
  const box = useRef<HTMLDivElement>(null);
  const onKey = (e: React.KeyboardEvent) => {
    if (e.defaultPrevented) return;
    if (isHotkey(e, km, "save")) {
      e.preventDefault();
      requestCommit();
    }
  };

  const from = page * pageSize;
  const [pageInput, setPageInput] = useState("1");
  useEffect(() => setPageInput(String(page + 1)), [page]);
  const goto = (p: number) => guard(() => setPage(p));
  const jump = () => {
    const p = Number.parseInt(pageInput, 10) - 1;
    if (p >= 0 && p !== page) goto(p);
    else setPageInput(String(page + 1));
  };

  const closeCount = () => {
    countSeq.current += 1;
    setCountOpen(false);
    setCounting(false);
  };

  /** 按筛选面板里当前的条件统计，不要求先点应用。排序不影响行数。 */
  const countRows = async () => {
    const filter = draftFilter;
    const pending = filter !== appliedFilter;
    const n = ++countSeq.current;
    setCountOpen(true);
    setCounting(true);
    setCountResult(null);
    setCountError(null);
    const started = performance.now();
    try {
      const r = await session.call((id) => tabApi.count(id, req(0, filter)));
      if (n !== countSeq.current) return;
      setCountResult({ n: r.count, ms: Math.round(performance.now() - started), sql: r.sql, unapplied: pending });
    } catch (e) {
      if (n !== countSeq.current || isCancelled(e)) return;
      setCountError(errorMessage(e));
    } finally {
      if (n === countSeq.current) setCounting(false);
    }
  };

  const openForm = () => {
    const cell = grid.current?.selected();
    setFormCol(cell?.c);
    setForm(Math.min(cell?.r ?? 0, rows.length - 1));
  };
  const longHint = longCell && form === null && !!data && !longHintClosed;

  const exportButton = (
    <Button size="sm" variant="ghost" className="shrink-0" icon={<Download size={13} />} title={t("export.tableHint")} onClick={() => setExporting(true)}>
      {t("export.title")}
    </Button>
  );

  const tableActions = (
    <span className="inline-flex shrink-0 items-center gap-0.5">
      {exportButton}
      <Menu
        align="end"
        items={[
          {
            label: t("table.count"),
            icon: counting ? <Loader2 size={14} className="animate-spin" /> : <Hash size={14} />,
            disabled: counting,
            onClick: () => void countRows(),
          },
        ]}
        trigger={(open, isOpen) => (
          <Button size="sm" variant="ghost" className={cx("shrink-0", isOpen && "bg-subtle")} onClick={open}>
            {t("table.more")}
            <ChevronDown size={13} className={cx("text-muted transition-transform", isOpen && "rotate-180")} />
          </Button>
        )}
      />
    </span>
  );

  return (
    <div ref={box} className="flex h-full min-h-0 flex-col" onKeyDown={onKey}>
      {editable && (
        <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b border-line px-2 py-1 text-xs">
          <Button size="sm" variant="ghost" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || saving} onClick={requestCommit}>
            {t("table.commit")}
          </Button>
          <Button size="sm" variant="ghost" icon={<Undo2 size={14} />} disabled={!dirty || saving} onClick={clearChanges}>
            {t("table.revert")}
          </Button>
          <Button size="sm" variant="ghost" icon={<FileCode2 size={14} />} disabled={!dirty} onClick={showPreview}>
            {t("table.previewSql")}
          </Button>
          {dirty && <span className="ml-1 min-w-0 truncate text-amber-600 dark:text-amber-400">{t("table.pending", { n: dirtyCount })}</span>}
        </div>
      )}
      <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b border-line px-2 py-1 text-xs">
        {mutations && canEdit && (
          <>
            <label className="flex shrink-0 items-center gap-1.5 px-1 text-muted select-none" title={t("table.editModeHint")}>
              <Switch
                checked={editOn}
                disabled={refreshing}
                onChange={(on) =>
                  on
                    ? setEditOn(true)
                    : guard(() => {
                        clearChanges();
                        setEditOn(false);
                      })
                }
                label={t("table.editMode")}
              />
              {t("table.editMode")}
            </label>
            <span className="mx-1 h-3.5 w-px bg-line" />
          </>
        )}
        {!canEdit && readOnlyReason && (
          <>
            <span className="flex min-w-0 items-center gap-1.5 px-1 text-muted" title={readOnlyReason}>
              <Lock size={13} className="shrink-0" />
              <span className="truncate">{t("table.readOnly", { reason: readOnlyReason })}</span>
            </span>
            <span className="mx-1 h-3.5 w-px bg-line" />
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
        <ColumnPicker
          columns={columns.map((c) => c.name)}
          value={hiddenCols.size ? columns.filter((_, i) => !hiddenCols.has(i)).map((c) => c.name) : []}
          onApply={pickColumns}
        />
        <span className="flex-1" />
        <ConnFlags conn={conn} />
        {!panelOpen && tableActions}
        <span className="mx-0.5 h-3.5 w-px bg-line" />
        <Button
          size="sm"
          variant="ghost"
          className={cx("shrink-0", form === null && "bg-accent/10 text-accent hover:bg-accent/16")}
          icon={<Rows3 size={14} />}
          onClick={() => setForm(null)}
        >
          {t("table.gridView")}
        </Button>
        <span className="relative">
          <Button
            size="sm"
            variant="ghost"
            className={cx("shrink-0", form !== null && "bg-accent/10 text-accent hover:bg-accent/16")}
            icon={<SquareStack size={14} />}
            disabled={!rows.length}
            onClick={() => form === null && openForm()}
          >
            {t("table.formView")}
          </Button>
          {longHint && (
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
      </div>

      {mutations && meta && (
        <MutationBar conn={conn} database={database} table={table} tick={mutationTick} dirty={dirty} refreshing={refreshing} onReload={refresh} />
      )}

      {panelOpen && (
        <FilterBuilder
          dbKind={conn.kind}
          columns={columns}
          choices={choices}
          sqlMode={sqlMode}
          onSqlModeChange={onSqlModeChange}
          nodes={nodes}
          onNodesChange={onNodesChange}
          rawFilter={shownRaw}
          onRawFilterChange={onRawChange}
          sorts={sorts}
          onSortsChange={setSorts}
          previewOrder={previewOrder}
          unapplied={unapplied}
          canClear={canClear}
          onApply={applyAll}
          onClear={clearAll}
          onRefresh={refresh}
          refreshing={refreshing}
          actions={tableActions}
        />
      )}

      <div className="flex min-h-0 flex-1 flex-col" onContextMenu={onBlankMenu}>
        {error ? (
          <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">
            {error}
          </div>
        ) : data && form !== null && rows[form] ? (
          <RecordForm
            columns={columns}
            info={meta?.columns ?? []}
            rows={rows}
            index={form}
            keyCols={keyCols}
            rowMark={rowMark}
            edited={(r) => edits.has(r)}
            cellMark={(c) => cellMark(form, c)}
            onEdit={editable ? (c, v) => onEdit(form, c, v) : undefined}
            readOnly={(c) => refreshing || isLocked(form, c)}
            onMove={setForm}
            highlight={find.formHighlight}
            focusCol={formCol}
            actions={(c) =>
              colFks[c]?.length ? (
                <>
                  {editable && rowMark(form) !== "deleted" && (
                    <IconButton label={t("fk.pick")} size="sm" onClick={() => startPick(form, c)}>
                      <ListChecks size={13} />
                    </IconButton>
                  )}
                  {onOpenTable &&
                    colFks[c].map((fk, i) => (
                      <IconButton key={i} label={t("fk.open", { table: fk.refTable })} size="sm" disabled={fkWhere(form, fk) === null} onClick={() => openRef(form, fk)}>
                        <ExternalLink size={13} />
                      </IconButton>
                    ))}
                </>
              ) : null
            }
          />
        ) : data ? (
          <ResultGrid
            ref={grid}
            selectionStats
            columns={columns}
            rows={rows}
            rowOffset={from}
            sort={appliedSort}
            onSort={applyColumnSort}
            edit={gridEdit}
            sqlTable={sqlTable}
            columnIcon={fkIcon}
            cellMenu={(r, c) => [...filterMenu(r, c), ...fkMenu(r, c)]}
            layout={gridLayout}
            onLayoutChange={setGridLayout}
          onRefresh={refresh}
          refreshing={refreshing}
          {...find.grid}
          onLongCell={setLongCell}
        />
        ) : (
          <div className="flex flex-1 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        )}
      </div>

      {find.bar}

      <div className="flex h-9 shrink-0 items-center gap-1 border-t border-line pr-3 pl-1.5 text-xs text-muted">
        {editable && (
          <>
            <Button size="sm" variant="ghost" icon={<Plus size={14} />} disabled={!data} onClick={addRow}>
              {t("table.addRow")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Minus size={14} />} disabled={!rows.length} onClick={deleteSelected}>
              {t("table.deleteRow")}
            </Button>
          </>
        )}
        <span className="flex-1" />
        {find.button}
        {data && <span className="ml-3 shrink-0 tabular-nums">{t("table.pageInfo", { n, page: page + 1 })}</span>}
        {data && <span className="mr-2 ml-3 shrink-0 tabular-nums">{formatDuration(data.elapsedMs)}</span>}
        <IconButton label={t("table.firstPage")} size="sm" disabled={page === 0 || loading} onClick={() => goto(0)}>
          <ChevronsLeft size={15} />
        </IconButton>
        <IconButton label={t("table.prevPage")} size="sm" disabled={page === 0 || loading} onClick={() => goto(page - 1)}>
          <ChevronLeft size={15} />
        </IconButton>
        <input
          aria-label={t("table.pageNumber")}
          title={t("table.pageNumber")}
          inputMode="numeric"
          className="h-6 w-12 rounded-md border border-line bg-surface text-center text-ink tabular-nums outline-none focus:border-accent"
          value={pageInput}
          onChange={(e) => setPageInput(e.target.value.replace(/\D/g, ""))}
          onKeyDown={(e) => e.key === "Enter" && jump()}
          onBlur={() => setPageInput(String(page + 1))}
        />
        <IconButton label={t("table.nextPage")} size="sm" disabled={!data?.hasMore || loading} onClick={() => goto(page + 1)}>
          <ChevronRight size={15} />
        </IconButton>
      </div>

      <Dialog
        open={preview !== null}
        onClose={() => setPreview(null)}
        title={t("table.previewSql")}
        width="max-w-3xl"
        footer={
          <>
            <Button icon={<Copy size={14} />} onClick={() => preview && copy(preview)}>
              {t("common.copy")}
            </Button>
            <Button variant="primary" onClick={() => setPreview(null)}>
              {t("common.close")}
            </Button>
          </>
        }
      >
        <pre className="selectable mb-2 max-h-[60vh] overflow-auto rounded-lg border border-line bg-subtle/40 p-3 font-mono text-[13px] whitespace-pre-wrap">{preview}</pre>
        <div className="mb-1 text-xs text-muted">{t("table.previewHint")}</div>
      </Dialog>
      {picking && (
        <FkPicker
          kind={conn.kind}
          session={session}
          target={fkTarget(picking.fk)}
          current={picking.fk.columns.map((name) => rows[picking.r]?.[colIndex(name)] ?? null)}
          onPick={pickValues}
          onClose={() => setPicking(null)}
        />
      )}
      <Dialog
        open={countOpen}
        onClose={closeCount}
        title={t("table.count")}
        width="max-w-sm"
        footer={
          <Button variant="primary" onClick={closeCount}>
            {t("common.close")}
          </Button>
        }
      >
        {counting ? (
          <div className="flex items-center gap-2 py-3 text-sm text-muted">
            <Loader2 size={16} className="animate-spin" />
            {t("table.counting")}
          </div>
        ) : countError ? (
          <div className="py-1 text-sm whitespace-pre-wrap text-red-600 dark:text-red-400">{countError}</div>
        ) : (
          countResult && (
            <div className="py-1">
              <div className="flex items-center gap-1.5">
                <span className="selectable text-2xl font-semibold tabular-nums">{formatNumber(countResult.n)}</span>
                <span className="text-sm text-muted">{t("table.countRows", { n: countResult.n })}</span>
                <IconButton label={t("common.copy")} size="sm" onClick={() => copy(String(countResult.n))}>
                  <Copy size={14} />
                </IconButton>
              </div>
              <div className="mt-1 text-xs text-muted">{t("table.countTime", { time: formatDuration(countResult.ms) })}</div>
              <div className="mt-3 flex items-start gap-1">
                <code className="block max-h-32 min-w-0 flex-1 overflow-auto rounded-md border border-line/70 bg-subtle/50 px-2 py-1 font-mono text-[11px] break-all whitespace-pre-wrap selectable">
                  <SqlText kind={conn.kind} sql={countResult.sql} />
                </code>
                <IconButton label={t("table.copyCountSql")} size="sm" className="shrink-0" onClick={() => copy(countResult.sql)}>
                  <Copy size={14} />
                </IconButton>
              </div>
              {countResult.unapplied && <div className="mt-2 text-xs text-amber-600 dark:text-amber-400">{t("table.countUnapplied")}</div>}
            </div>
          )
        )}
      </Dialog>
      <ExportDialog
        open={exporting}
        onClose={() => setExporting(false)}
        session={session}
        name={table}
        source={{ table: { database, schema, table, sort: appliedSort, filter: appliedFilter } }}
        serverFormats={conn.caps.serverFormats}
      />
      <Confirm
        open={!!pending}
        title={t("table.discardTitle")}
        message={t("table.discardMessage", { n: dirtyCount })}
        confirmText={t("table.discard")}
        danger
        onConfirm={() => {
          clearChanges();
          pending?.();
        }}
        onClose={() => setPending(null)}
      />
      <Confirm
        open={!!impact}
        title={t(conn.production ? "conn.productionConfirmTitle" : "table.mutationTitle")}
        message={
          <div className="flex flex-col gap-2">
            {conn.production && <span>{t("conn.productionConfirmCommit", { name: conn.name, n: dirtyCount })}</span>}
            <span>{t("table.mutationMessage")}</span>
            {!!impact?.hits.length && (
              <>
                <span className="text-amber-600 dark:text-amber-400">{t("table.impactMessage")}</span>
                <ul className="max-h-48 list-disc overflow-auto pl-5 text-ink">
                  {impact.hits.map((h) => {
                    const ref = impact.refs[h.index];
                    const params = { row: from + (ref?.r ?? 0) + 1, n: h.rows };
                    return <li key={h.index}>{t(h.rows === 0 ? "table.impactNone" : ref?.op === "delete" ? "table.impactDelete" : "table.impactUpdate", params)}</li>;
                  })}
                </ul>
              </>
            )}
          </div>
        }
        confirmText={t("table.commit")}
        danger={conn.production || !!impact?.hits.length}
        onConfirm={commit}
        onClose={() => setImpact(null)}
      />
      <Confirm
        open={confirmCommit}
        title={t("conn.productionConfirmTitle")}
        message={t("conn.productionConfirmCommit", { name: conn.name, n: dirtyCount })}
        confirmText={t("table.commit")}
        danger
        onConfirm={commit}
        onClose={() => setConfirmCommit(false)}
      />
      <ContextMenu
        at={refreshAt}
        items={[{ label: t("common.refresh"), icon: <RefreshCw size={14} />, disabled: refreshing, onClick: refresh }]}
        onClose={() => setRefreshAt(null)}
      />
    </div>
  );
}
