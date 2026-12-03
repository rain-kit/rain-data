import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  Check,
  ChevronLeft,
  ChevronRight,
  Code2,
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
import ConnFlags from "../components/ConnFlags";
import ExportDialog from "../components/ExportDialog";
import FilterBuilder, { newCondition } from "../components/FilterBuilder";
import FkPicker, { type FkTarget } from "../components/FkPicker";
import RecordForm from "../components/RecordForm";
import ResultGrid, { type CellMark, type GridEdit, type GridHandle, type GridLayout, type RowMark } from "../components/ResultGrid";
import { Button, Confirm, Dialog, IconButton, Input, type MenuItem } from "../components/ui";
import { dbApi, errorMessage, fileApi, tabApi } from "../lib/api";
import { buildWhere, conditionSql, isComplete, type Condition } from "../lib/filter";
import { fileName, formatDuration, qualified } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { isCancelled, useTabSession } from "../lib/session";
import { useSettings, useToast } from "../lib/store";
import type { Cell, CellReq, Change, ConnView, EditReq, EditValue, ForeignKeyDef, PageReq, PageResult, Sort, TableMeta } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  table: string;
  /** 从外部设置并应用过滤条件（例如从外键跳转过来），n 变化时应用一次。 */
  filterRequest?: { text: string; n: number };
  onBusy: (busy: boolean) => void;
  onDirty: (dirty: boolean) => void;
  /** 打开另一张表并按 filter 过滤。 */
  onOpenTable?: (database: string, schema: string, table: string, filter: string) => void;
}

const toCell = (v: EditValue): Cell => (v.t === "text" ? v.v : v.t === "file" ? { hex: v.v.hex, len: v.v.len } : null);

/** 十六进制查看时最多读取的字节数。 */
const HEX_VIEW_BYTES = 64 * 1024;

/** 表数据标签：分页浏览、排序、过滤，有主键或唯一键时可以编辑，修改先暂存，提交时在一个事务里执行。 */
export default function TableTab({ conn, database, schema, table, filterRequest, onBusy, onDirty, onOpenTable }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const { settings } = useSettings();
  const session = useTabSession(conn.id, database);
  const pageSize = settings?.data.pageSize ?? 1000;
  const [page, setPage] = useState(0);
  const [sort, setSort] = useState<Sort | null>(null);
  const [filter, setFilter] = useState(filterRequest?.text ?? "");
  const [applied, setApplied] = useState(filterRequest?.text.trim() ?? "");
  const [exporting, setExporting] = useState(false);
  const [data, setData] = useState<PageResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [total, setTotal] = useState<number | null>(null);
  const [counting, setCounting] = useState(false);
  const [showSql, setShowSql] = useState(false);
  const [meta, setMeta] = useState<TableMeta | null>(null);
  const [metaError, setMetaError] = useState<string | null>(null);
  const [edits, setEdits] = useState<Map<number, Map<number, EditValue>>>(new Map());
  const [deleted, setDeleted] = useState<Set<number>>(new Set());
  const [added, setAdded] = useState<EditValue[][]>([]);
  const [saving, setSaving] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [pending, setPending] = useState<(() => void) | null>(null);
  const [confirmCommit, setConfirmCommit] = useState(false);
  const [form, setForm] = useState<number | null>(null);
  /** 直接编写 WHERE；默认按列筛选，打开时带了过滤条件就用 WHERE。 */
  const [sqlMode, setSqlMode] = useState(!!filterRequest?.text.trim());
  /** conds 为 null 时还没动过，显示一行空条件。 */
  const [builder, setBuilder] = useState<{ conds: Condition[] | null; any: boolean }>({ conds: null, any: false });
  /** 正在为第 r 行选择外键 fk 的参考值。 */
  const [picking, setPicking] = useState<{ r: number; c: number; fk: ForeignKeyDef } | null>(null);
  const grid = useRef<GridHandle>(null);
  /** 隐藏和冻结的列；切换到记录表单时表格会卸载，放在这里保留。 */
  const [gridLayout, setGridLayout] = useState<GridLayout | null>(null);
  const seq = useRef(0);

  const req = (p = page): PageReq => ({ database, schema, table, page: p, pageSize, sort: sort ? [sort] : [], filter: applied });

  const clearChanges = () => {
    setEdits(new Map());
    setDeleted(new Set());
    setAdded([]);
  };

  const load = async (p = page) => {
    const n = ++seq.current;
    setLoading(true);
    try {
      const r = await session.call((id) => tabApi.page(id, req(p)));
      if (n !== seq.current) return;
      setData(r);
      setError(null);
      clearChanges();
      setForm((f) => (f === null ? null : Math.min(f, Math.max(0, r.rows.length - 1))));
    } catch (e) {
      if (n !== seq.current || isCancelled(e)) return;
      setError(errorMessage(e));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, [page, sort, applied, pageSize]);

  const loadMeta = () =>
    dbApi
      .tableMeta(conn.id, database, schema, table)
      .then((m) => {
        setMeta(m);
        setMetaError(null);
      })
      .catch((e) => setMetaError(errorMessage(e)));
  useEffect(() => {
    loadMeta();
  }, []);

  const base = data?.rows ?? [];
  const n = base.length;
  const dirtyCount = deleted.size + [...edits.keys()].filter((r) => !deleted.has(r)).length + added.length;
  const dirty = dirtyCount > 0;

  useEffect(() => {
    onBusy(loading || counting || saving);
  }, [loading, counting, saving]);
  useEffect(() => {
    onDirty(dirty);
  }, [dirty]);

  /** 有未提交的修改时，先确认放弃再执行 fn。 */
  const guard = (fn: () => void) => {
    if (dirty) setPending(() => fn);
    else fn();
  };

  const count = async () => {
    setCounting(true);
    try {
      setTotal(await session.call((id) => tabApi.count(id, req())));
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    } finally {
      setCounting(false);
    }
  };

  const apply = (text = filter) =>
    guard(() => {
      const f = text.trim();
      setTotal(null);
      setPage(0);
      if (f === applied) load(0);
      else setApplied(f);
    });

  const handledFilter = useRef(filterRequest?.n);
  useEffect(() => {
    if (!filterRequest || filterRequest.n === handledFilter.current) return;
    handledFilter.current = filterRequest.n;
    setSqlMode(true);
    setFilter(filterRequest.text);
    apply(filterRequest.text);
  }, [filterRequest?.n]);

  /** 点击列头：升序 → 降序 → 不排序。 */
  const toggleSort = (column: string) =>
    guard(() => {
      setPage(0);
      setSort((s) => (s?.column !== column ? { column, desc: false } : !s.desc ? { column, desc: true } : null));
    });

  // 结果里找不到定位行的列（例如列名大小写不同）时也不能编辑。
  const columns = data?.columns ?? [];
  const keyIdx = useMemo(() => (meta ? meta.key.map((k) => columns.findIndex((c) => c.name === k)) : []), [meta, columns]);
  const editable = !conn.readOnly && !!meta && meta.key.length > 0 && keyIdx.every((i) => i >= 0);
  const readOnlyReason = conn.readOnly ? t("table.readOnlyConn") : (metaError ?? (meta && !editable ? t("table.noKey") : null));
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

  const rowMark = (r: number): RowMark => (r >= n ? "new" : deleted.has(r) ? "deleted" : undefined);
  const cellMark = (r: number, c: number): CellMark => {
    const v = r >= n ? added[r - n]?.[c] : edits.get(r)?.get(c);
    if (!v) return undefined;
    return v.t === "default" ? "default" : r >= n ? undefined : "edited";
  };

  const onEdit = (r: number, c: number, v: EditValue) => {
    if (r >= n) {
      setAdded((a) => a.map((row, i) => (i === r - n ? row.map((x, j) => (j === c ? v : x)) : row)));
      return;
    }
    if (deleted.has(r)) return;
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
      conds.push(conditionSql(conn.kind, { column: fk.refColumns[i], op: "eq", value: v, value2: "" }, columns[c].numeric));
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

  const deleteRow = (r: number) => {
    if (r >= n) setAdded((a) => a.filter((_, i) => i !== r - n));
    else setDeleted((s) => new Set(s).add(r));
  };

  const restoreRow = (r: number) =>
    setDeleted((s) => {
      const next = new Set(s);
      next.delete(r);
      return next;
    });

  const addRow = () => {
    if (!meta) return;
    setAdded((a) => [...a, columns.map((): EditValue => ({ t: "default" }))]);
    const r = rows.length;
    // 自增列和生成列一般不用填，从第一个其他列开始编辑。
    const auto = new Set(meta.columns.filter((c) => c.autoIncrement || c.generated).map((c) => c.name));
    const c = Math.max(0, columns.findIndex((col) => !auto.has(col.name)));
    if (form !== null) setForm(r);
    else grid.current?.select(r, c, true);
  };

  const deleteSelected = () => {
    const r = form ?? grid.current?.selected()?.r;
    if (r !== undefined && r < rows.length) deleteRow(r);
  };

  const keyOf = (r: number) => meta!.key.map((column, i) => ({ column, value: base[r][keyIdx[i]] }));
  const cellReq = (r: number, c: number): CellReq => ({ database, schema, table, key: keyOf(r), column: columns[c].name });
  /** 数据库里的值和表格里一致（不是新增的行，也没有改过）时才能从数据库读取。 */
  const unchanged = (r: number, c: number) => r < n && !edits.get(r)?.has(c);

  const gridEdit: GridEdit | undefined = editable
    ? {
        rowMark,
        cellMark,
        onEdit,
        onDeleteRow: deleteRow,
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
        menu: (r, c): MenuItem[] => [
          ...(cellMark(r, c) && r < n ? [{ label: t("table.revertCell"), icon: <Undo2 size={14} />, divider: true, onClick: () => revertCell(r, c) }] : []),
          r < n && deleted.has(r)
            ? { label: t("table.restoreRow"), icon: <Undo2 size={14} />, divider: !cellMark(r, c), onClick: () => restoreRow(r) }
            : { label: t("table.deleteRow"), icon: <Minus size={14} />, danger: true, divider: !cellMark(r, c) || r >= n, onClick: () => deleteRow(r) },
        ],
      }
    : undefined;

  const editReq = (): EditReq => {
    const key = keyOf;
    const changes: Change[] = [];
    for (const r of [...deleted].sort((a, b) => a - b)) changes.push({ op: "delete", key: key(r) });
    for (const [r, set] of [...edits].sort(([a], [b]) => a - b)) {
      if (deleted.has(r)) continue;
      changes.push({ op: "update", key: key(r), set: [...set].map(([c, value]) => ({ column: columns[c].name, value })) });
    }
    for (const vals of added) changes.push({ op: "insert", values: vals.map((value, c) => ({ column: columns[c].name, value })) });
    return { database, schema, table, changes };
  };

  /** 生产连接上先确认。 */
  const requestCommit = () => {
    if (!dirty || saving) return;
    if (conn.production) setConfirmCommit(true);
    else commit();
  };

  const commit = async () => {
    setSaving(true);
    try {
      const r = await session.call((id) => tabApi.apply(id, editReq()));
      toast.success(t("table.committed", { n: r.statements }));
      clearChanges();
      await load();
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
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

  // Ctrl+S 提交。
  const box = useRef<HTMLDivElement>(null);
  const onKey = (e: React.KeyboardEvent) => {
    if (!e.defaultPrevented && isHotkey(e, km, "save")) {
      e.preventDefault();
      requestCommit();
    }
  };

  const from = page * pageSize;

  const conds = builder.conds ?? (columns.length ? [newCondition(columns[0].name)] : []);
  const applyBuilder = () => {
    const numeric = new Set(columns.filter((c) => c.numeric).map((c) => c.name));
    const where = buildWhere(conn.kind, conds.filter(isComplete), builder.any, (c) => numeric.has(c));
    setFilter(where);
    apply(where);
  };
  const clearFilter = () =>
    guard(() => {
      setFilter("");
      setBuilder({ conds: null, any: false });
      setTotal(null);
      setPage(0);
      setApplied("");
    });

  return (
    <div ref={box} className="flex h-full min-h-0 flex-col" onKeyDown={onKey}>
      <div className="flex shrink-0 items-start gap-2 border-b border-line px-3 py-1.25">
        <div className="flex h-8.5 shrink-0 items-center">
          <Filter size={14} className="text-muted" />
        </div>
        <div className="min-w-0 flex-1">
          {sqlMode ? (
            <div className="flex h-8.5 items-center gap-2">
              <span className="shrink-0 font-mono text-xs text-muted">WHERE</span>
              <div className="min-w-0 flex-1">
                <Input
                  mono
                  className="h-7.5"
                  value={filter}
                  placeholder={t("table.filterPlaceholder")}
                  onChange={(e) => setFilter(e.target.value)}
                  onKeyDown={(e) => e.key === "Enter" && apply()}
                />
              </div>
            </div>
          ) : (
            <FilterBuilder
              columns={columns}
              conds={conds}
              any={builder.any}
              onChange={(conds, any) => setBuilder({ conds, any })}
              onApply={applyBuilder}
            />
          )}
        </div>
        <div className="flex h-8.5 shrink-0 items-center gap-2">
          <Button size="sm" onClick={() => (sqlMode ? apply() : applyBuilder())}>
            {t("table.applyFilter")}
          </Button>
          {(applied || (sqlMode && filter)) && (
            <IconButton label={t("table.clearFilter")} size="sm" onClick={clearFilter}>
              <X size={14} />
            </IconButton>
          )}
          <Button
            size="sm"
            variant="ghost"
            title={t("filter.sql")}
            aria-pressed={sqlMode}
            className="px-1.5 font-mono"
            onClick={() => setSqlMode((v) => !v)}
          >
            <span className={sqlMode ? "text-accent" : "text-muted"}>WHERE</span>
          </Button>
          <IconButton label={t("common.refresh")} size="sm" onClick={() => guard(() => (loadMeta(), load()))} disabled={loading}>
            <RefreshCw size={14} className={loading ? "animate-spin" : undefined} />
          </IconButton>
          <IconButton label={t("table.showSql")} size="sm" onClick={() => setShowSql((v) => !v)}>
            <Code2 size={15} className={showSql ? "text-accent" : undefined} />
          </IconButton>
          <IconButton label={t("export.title")} size="sm" onClick={() => setExporting(true)}>
            <Download size={15} />
          </IconButton>
        </div>
      </div>

      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2 text-xs">
        {editable ? (
          <>
            <Button size="sm" variant="ghost" icon={<Plus size={14} />} disabled={!data} onClick={addRow}>
              {t("table.addRow")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Minus size={14} />} disabled={!rows.length} onClick={deleteSelected}>
              {t("table.deleteRow")}
            </Button>
            <span className="mx-1 h-3.5 w-px bg-line" />
            <Button size="sm" variant="ghost" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || saving} onClick={requestCommit}>
              {t("table.commit")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Undo2 size={14} />} disabled={!dirty || saving} onClick={clearChanges}>
              {t("table.revert")}
            </Button>
            <Button size="sm" variant="ghost" icon={<FileCode2 size={14} />} disabled={!dirty} onClick={showPreview}>
              {t("table.previewSql")}
            </Button>
            {dirty && <span className="ml-1 text-amber-600 dark:text-amber-400">{t("table.pending", { n: dirtyCount })}</span>}
          </>
        ) : (
          readOnlyReason && (
            <span className="flex min-w-0 items-center gap-1.5 px-1 text-muted" title={readOnlyReason}>
              <Lock size={13} className="shrink-0" />
              <span className="truncate">{t("table.readOnly", { reason: readOnlyReason })}</span>
            </span>
          )
        )}
        <span className="flex-1" />
        <ConnFlags conn={conn} />
        <IconButton label={t("table.gridView")} size="sm" onClick={() => setForm(null)}>
          <Rows3 size={14} className={form === null ? "text-accent" : undefined} />
        </IconButton>
        <IconButton
          label={t("table.formView")}
          size="sm"
          disabled={!rows.length}
          onClick={() => setForm(Math.min(grid.current?.selected()?.r ?? 0, rows.length - 1))}
        >
          <SquareStack size={14} className={form !== null ? "text-accent" : undefined} />
        </IconButton>
      </div>

      {showSql && data && (
        <div className="flex shrink-0 items-center gap-2 border-b border-line bg-subtle/50 px-3 py-1.5">
          <code className="min-w-0 flex-1 truncate font-mono text-xs selectable" title={data.sql}>
            {data.sql}
          </code>
          <IconButton label={t("common.copy")} size="sm" onClick={() => copy(data.sql)}>
            <Copy size={13} />
          </IconButton>
        </div>
      )}

      {error ? (
        <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">
          {error}
        </div>
      ) : data && form !== null && rows[form] ? (
        <RecordForm
          columns={columns}
          info={meta?.columns ?? []}
          row={rows[form]}
          index={form}
          total={rows.length}
          rowMark={rowMark(form)}
          cellMark={(c) => cellMark(form, c)}
          onEdit={editable ? (c, v) => onEdit(form, c, v) : undefined}
          onMove={setForm}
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
          columns={columns}
          rows={rows}
          rowOffset={from}
          sort={sort}
          onSort={toggleSort}
          edit={gridEdit}
          sqlTable={sqlTable}
          columnIcon={fkIcon}
          cellMenu={fkMenu}
          layout={gridLayout}
          onLayoutChange={setGridLayout}
        />
      ) : (
        <div className="flex flex-1 items-center justify-center text-xs text-muted">
          <Loader2 size={14} className="mr-1.5 animate-spin" />
          {t("common.loading")}
        </div>
      )}

      <div className="flex h-9 shrink-0 items-center gap-2 border-t border-line px-3 text-xs text-muted">
        <IconButton label={t("table.prevPage")} size="sm" disabled={page === 0 || loading} onClick={() => guard(() => setPage((p) => p - 1))}>
          <ChevronLeft size={15} />
        </IconButton>
        <span className="tabular-nums">{n ? t("table.range", { from: from + 1, to: from + n }) : t("table.noRows")}</span>
        <IconButton label={t("table.nextPage")} size="sm" disabled={!data?.hasMore || loading} onClick={() => guard(() => setPage((p) => p + 1))}>
          <ChevronRight size={15} />
        </IconButton>
        <span className="mx-1 h-3.5 w-px bg-line" />
        {total !== null ? (
          <span className="tabular-nums">{t("table.total", { n: total })}</span>
        ) : (
          <Button size="sm" variant="ghost" icon={counting ? <Loader2 size={12} className="animate-spin" /> : <Hash size={12} />} disabled={counting} onClick={count}>
            {t("table.count")}
          </Button>
        )}
        {data && <span className="ml-auto">{formatDuration(data.elapsedMs)}</span>}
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
      <ExportDialog
        open={exporting}
        onClose={() => setExporting(false)}
        session={session}
        name={table}
        source={{ table: { database, schema, table, sort: sort ? [sort] : [], filter: applied } }}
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
        open={confirmCommit}
        title={t("conn.productionConfirmTitle")}
        message={t("conn.productionConfirmCommit", { name: conn.name, n: dirtyCount })}
        confirmText={t("table.commit")}
        danger
        onConfirm={commit}
        onClose={() => setConfirmCommit(false)}
      />
    </div>
  );
}
