import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, Copy, ExternalLink, FileCode2, Link2, Lock, Minus, PencilLine, Plus, Undo2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import FkPicker, { type FkTarget } from "./FkPicker";
import ResultGrid, { type CellMark, type GridEdit, type GridHandle, type RowMark } from "./ResultGrid";
import { Button, Confirm, Dialog, type MenuItem } from "./ui";
import { dbApi, errorMessage, fileApi, tabApi } from "../lib/api";
import type { SqlTable } from "../lib/copyAs";
import { columnChoices, conditionSql, editChoice } from "../lib/filter";
import { fileName, qualified } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { isCancelled, type useTabSession } from "../lib/session";
import { useToast } from "../lib/store";
import type { Cell, CellReq, Change, Column, ConnView, EditReq, EditValue, ForeignKeyDef, KeyPart, TableMeta } from "../lib/types";

interface Props {
  conn: ConnView;
  session: ReturnType<typeof useTabSession>;
  /** 执行语句时的数据库；PostgreSQL 的来源列不带数据库，用它定位表。 */
  database: string;
  columns: Column[];
  /** 列来自的表在语句里出现了不止一次，各列不一定来自同一行，不能编辑。 */
  repeated?: boolean;
  rows: Cell[][];
  sqlTable?: SqlTable;
  /** 手动提交模式：修改留在事务里，由用户提交或回滚。 */
  manual: boolean;
  /** 标签正在执行语句，会话被占用。 */
  busy: boolean;
  /** 提交后的结果：修改过的行按键重新读取，删除的行去掉，新增的行读回后加在最后。 */
  onRows: (rows: Cell[][]) => void;
  onTx: (inTx: boolean) => void;
  /** 未提交的修改数变化，卸载时报告 0。 */
  onPending: (n: number) => void;
  /** 打开另一张表并按 filter 过滤（外键跳转）。 */
  onOpenTable?: (database: string, schema: string, table: string, filter: string) => void;
  /** 底栏里编辑按钮后面的内容。 */
  children?: ReactNode;
}

interface Target {
  database: string;
  schema: string;
  table: string;
}

const toCell = (v: EditValue): Cell => (v.t === "text" ? v.v : v.t === "file" ? { hex: v.v.hex, len: v.v.len } : null);

/** 十六进制查看时最多读取的字节数。 */
const HEX_VIEW_BYTES = 64 * 1024;

/** 查询结果：每列都来自同一张表并且带着它的主键时可以直接修改、删除和新增行，修改先暂存，提交时在一个事务里执行。 */
export default function EditableResult({ conn, session, database, columns, repeated, rows: base, sqlTable, manual, busy, onRows, onTx, onPending, onOpenTable, children }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const [edits, setEdits] = useState<Map<number, Map<number, EditValue>>>(new Map());
  const [deleted, setDeleted] = useState<Set<number>>(new Set());
  const [added, setAdded] = useState<EditValue[][]>([]);
  const [meta, setMeta] = useState<TableMeta | null>(null);
  const [metaError, setMetaError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [confirmCommit, setConfirmCommit] = useState(false);
  /** 正在为第 r 行选择外键 fk 的参考值。 */
  const [picking, setPicking] = useState<{ r: number; c: number; fk: ForeignKeyDef } | null>(null);
  const grid = useRef<GridHandle>(null);

  /** 结果列来自的表；没有列来自表时为 null，来自多张表时为 "multi"，同一张表用了多次时为 "repeated"。 */
  const target = useMemo((): Target | "multi" | "repeated" | null => {
    const first = columns.find((c) => c.source)?.source;
    if (!first) return null;
    const same = columns.every((c) => !c.source || (c.source.database === first.database && c.source.schema === first.schema && c.source.table === first.table));
    if (!same) return "multi";
    if (repeated) return "repeated";
    return { database: conn.kind === "postgres" ? database : first.database, schema: first.schema, table: first.table };
  }, [columns, repeated, conn.kind, database]);
  const tgt = target && typeof target === "object" ? target : null;
  // PostgreSQL 的会话只在一个数据库里，切换后不能再按表名读写原来的表。
  const moved = conn.kind === "postgres" && !!database && !!session.database && session.database !== database;
  const tgtKey = tgt ? `${tgt.database}\u0001${tgt.schema}\u0001${tgt.table}` : "";

  // 只读连接上也要读取，外键跳转用。
  useEffect(() => {
    setMeta(null);
    setMetaError(null);
    if (!tgt) return;
    let live = true;
    dbApi
      .tableMeta(conn.id, tgt.database, tgt.schema, tgt.table)
      .then((m) => live && setMeta(m))
      .catch((e) => live && setMetaError(errorMessage(e)));
    return () => {
      live = false;
    };
  }, [tgtKey, conn.id]);

  /** 每列对应表里的哪一列；不是直接取自表的列和重复出现的列为 null，不能编辑。 */
  const editCols = useMemo(() => {
    const seen = new Set<string>();
    return columns.map((c) => {
      const name = c.source?.column;
      if (!name || seen.has(name)) return null;
      seen.add(name);
      return name;
    });
  }, [columns]);
  const keyIdx = useMemo(() => (meta ? meta.key.map((k) => editCols.indexOf(k)) : []), [meta, editCols]);
  const editable = !!tgt && !moved && !conn.readOnly && !!meta && meta.key.length > 0 && keyIdx.every((i) => i >= 0);
  const tableName = tgt ? qualified(conn.kind, tgt.database, tgt.schema, tgt.table) : "";
  const readOnlyReason = !target
    ? null
    : conn.readOnly
      ? t("table.readOnlyConn")
      : target === "multi"
        ? t("query.editMultiTable")
        : target === "repeated"
          ? t("query.editRepeatedTable")
          : moved
            ? t("query.editOtherDatabase", { database })
            : (metaError ?? (meta && !meta.key.length ? t("table.noKey") : meta && !editable ? t("query.editNoKey", { table: tableName }) : null));

  const n = base.length;
  const dirtyCount = deleted.size + [...edits.keys()].filter((r) => !deleted.has(r)).length + added.length;
  const dirty = dirtyCount > 0;
  useEffect(() => onPending(dirtyCount), [dirtyCount]);
  useEffect(() => () => onPending(0), []);

  const rows = useMemo(
    () =>
      edits.size || added.length
        ? [
            ...base.map((row, r) => {
              const e = edits.get(r);
              return e ? row.map((v, c) => (e.has(c) ? toCell(e.get(c)!) : v)) : row;
            }),
            ...added.map((vals) => vals.map(toCell)),
          ]
        : base,
    [base, n, edits, added],
  );

  const clearChanges = () => {
    setEdits(new Map());
    setDeleted(new Set());
    setAdded([]);
  };

  const rowMark = (r: number): RowMark => (r >= n ? "new" : deleted.has(r) ? "deleted" : undefined);
  const cellMark = (r: number, c: number): CellMark => {
    const v = r >= n ? added[r - n]?.[c] : edits.get(r)?.get(c);
    if (!v) return undefined;
    return v.t === "default" ? "default" : r >= n ? undefined : "edited";
  };

  const onEdit = (r: number, c: number, v: EditValue) => {
    if (saving || !editCols[c]) return;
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
  /** 已有的行标记删除，新增的行直接去掉。 */
  const deleteRows = (rs: number[]) => {
    if (saving) return;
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

  /** 结果里没有的列不写，用表的默认值。 */
  const addRow = () => {
    if (!meta || saving) return;
    setAdded((a) => [...a, columns.map((): EditValue => ({ t: "default" }))]);
    const r = rows.length;
    // 自增列和生成列一般不用填，从第一个其他可编辑的列开始编辑。
    const auto = new Set(meta.columns.filter((c) => c.autoIncrement || c.generated).map((c) => c.name));
    const c = editCols.findIndex((name) => !!name && !auto.has(name));
    grid.current?.select(r, Math.max(0, c), c >= 0);
  };

  /** 每列所在的外键。 */
  const colFks = useMemo(
    () => editCols.map((name) => (name ? (meta?.foreignKeys ?? []).filter((fk) => fk.columns.includes(name)) : [])),
    [meta, editCols],
  );
  const fkTarget = (fk: ForeignKeyDef): FkTarget => ({
    ...(conn.caps.schemas ? { database: tgt!.database, schema: fk.refSchema || tgt!.schema } : { database: fk.refSchema || tgt!.database, schema: tgt!.schema }),
    table: fk.refTable,
    columns: fk.refColumns,
  });
  /** 参考表里第 r 行引用的记录的过滤条件；外键的列不全在结果里，或值有 NULL、二进制值或默认值时为 null。 */
  const fkWhere = (r: number, fk: ForeignKeyDef): string | null => {
    const conds: string[] = [];
    for (const [i, name] of fk.columns.entries()) {
      const c = editCols.indexOf(name);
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
    onOpenTable && tgt
      ? (colFks[c] ?? []).map((fk, i) => ({
          label: t("fk.open", { table: fk.refTable }),
          icon: <ExternalLink size={14} />,
          divider: i === 0,
          disabled: fkWhere(r, fk) === null,
          onClick: () => openRef(r, fk),
        }))
      : [];
  /** 外键的各列都在结果里时才能选择参考值，一起填入。 */
  const pickFk = (c: number) => colFks[c]?.find((fk) => fk.columns.every((name) => editCols.includes(name)));
  const startPick = (r: number, c: number) => {
    const fk = pickFk(c);
    if (fk) setPicking({ r, c, fk });
  };
  const pickValues = (values: Cell[]) => {
    if (!picking) return;
    if (values.some((v) => v !== null && typeof v === "object")) return toast.error(t("fk.binary"));
    const { r, c, fk } = picking;
    fk.columns.forEach((name, i) => {
      const ci = editCols.indexOf(name);
      const v = values[i];
      if (ci >= 0) onEdit(r, ci, typeof v === "string" ? { t: "text", v } : { t: "null" });
    });
    setPicking(null);
    grid.current?.select(r, c);
  };

  const keyOf = (src: Cell[][], r: number): KeyPart[] => meta!.key.map((column, i) => ({ column, value: src[r][keyIdx[i]] }));
  const cellReq = (r: number, c: number): CellReq => ({ ...tgt!, key: keyOf(base, r), column: editCols[c]! });
  /** 数据库里的值和表格里一致（不是新增的行，也没有改过）时才能从数据库读取。 */
  const unchanged = (r: number, c: number) => r < n && !!editCols[c] && !edits.get(r)?.has(c);
  const choices = useMemo(() => columnChoices(meta), [meta]);

  const gridEdit: GridEdit | undefined =
    editable && !busy
      ? {
          rowMark,
          cellMark,
          onEdit,
          onDeleteRows: deleteRows,
          readOnly: (c) => saving || !editCols[c],
          loadCell: (r, c) => (unchanged(r, c) ? session.call((id) => tabApi.cell(id, cellReq(r, c), HEX_VIEW_BYTES)) : Promise.resolve(null)),
          canSaveCell: unchanged,
          saveCell: async (r, c) => {
            try {
              const path = await session.call((id) => tabApi.saveCell(id, cellReq(r, c), `${tgt!.table}_${editCols[c]}.bin`));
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
          canPick: (c) => !!pickFk(c),
          onPick: startPick,
          choice: (c) => (editCols[c] ? editChoice(choices.get(editCols[c])) : null),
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

  const columnIcon = (c: number) => (
    <>
      {colFks[c]?.length ? (
        <span className="flex shrink-0" title={colFks[c].map((fk) => t("fk.column", { table: fk.refTable })).join("\n")}>
          <Link2 size={12} className="text-muted" />
        </span>
      ) : null}
      {editable && !editCols[c] ? (
        <span className="flex shrink-0" title={t("query.editColumnReadOnly")}>
          <Lock size={11} className="text-muted" />
        </span>
      ) : null}
    </>
  );

  const editReq = (): EditReq => {
    const changes: Change[] = [];
    for (const r of [...deleted].sort((a, b) => a - b)) changes.push({ op: "delete", key: keyOf(base, r) });
    for (const [r, set] of [...edits].sort(([a], [b]) => a - b)) {
      if (deleted.has(r)) continue;
      changes.push({ op: "update", key: keyOf(base, r), set: [...set].map(([c, value]) => ({ column: editCols[c]!, value })) });
    }
    for (const vals of added) changes.push({ op: "insert", values: vals.flatMap((value, c) => (editCols[c] ? [{ column: editCols[c]!, value }] : [])) });
    return { ...tgt!, changes, returning: added.length ? meta!.key : undefined };
  };

  const requestCommit = () => {
    if (!dirty || saving || busy) return;
    if (conn.production) setConfirmCommit(true);
    else commit();
  };

  const commit = async () => {
    setSaving(true);
    try {
      const r = await session.call((id) => tabApi.apply(id, editReq(), manual));
      onTx(r.inTx);
      toast.success(t(r.inTx ? "query.editApplied" : "table.committed", { n: r.statements }));
      const next = rows.slice();
      // 修改后的值可能被数据库转换（类型、触发器、默认值），按键重新读取；键改成默认值或文件时不知道新的键，保留表格里的值。
      const reload: { r: number; key: KeyPart[] }[] = [...edits.keys()]
        .filter((r) => !deleted.has(r))
        .filter((r) => keyIdx.every((i) => ["text", "null", undefined].includes(edits.get(r)?.get(i)?.t)))
        .map((r) => ({ r, key: keyOf(next, r) }));
      // 新增的行按数据库带回的键读取。
      r.inserted.forEach((cells, i) => {
        if (cells && i < added.length) reload.push({ r: n + i, key: meta!.key.map((column, k) => ({ column, value: cells[k] ?? null })) });
      });
      if (reload.length) {
        const names = editCols.filter((c): c is string => !!c);
        try {
          const fresh = await session.call((id) => tabApi.rows(id, { ...tgt!, columns: names, keys: reload.map((x) => x.key) }));
          reload.forEach(({ r }, i) => {
            const vals = fresh[i];
            if (!vals) return;
            next[r] = next[r].map((v, c) => {
              const j = columns[c].source ? names.indexOf(columns[c].source!.column) : -1;
              return j >= 0 ? vals[j] : v;
            });
          });
        } catch {
          // 已经提交，读取失败时保留表格里的值。
        }
      }
      clearChanges();
      onRows(next.filter((_, r) => !deleted.has(r)));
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

  const onKey = (e: React.KeyboardEvent) => {
    if (editable && !e.defaultPrevented && isHotkey(e, km, "save")) {
      e.preventDefault();
      requestCommit();
    }
  };

  const footButton = "flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 hover:bg-subtle hover:text-ink disabled:pointer-events-none disabled:opacity-50";

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={onKey}>
      <ResultGrid ref={grid} selectionStats columns={columns} rows={rows} sqlTable={sqlTable} edit={gridEdit} columnIcon={columnIcon} cellMenu={fkMenu} />
      <div className="flex h-7 shrink-0 items-center gap-3 border-t border-line px-3 text-xs text-muted">
        {editable ? (
          <span className="flex shrink-0 items-center gap-0.5">
            <span className="flex items-center gap-1 pr-1" title={t("query.editHint", { table: tableName })}>
              <PencilLine size={12} />
              {tgt!.table}
            </span>
            <button className={footButton} disabled={saving || busy} title={t("query.addRowHint")} onClick={addRow}>
              <Plus size={12} />
              {t("table.addRow")}
            </button>
            {dirty && (
              <>
                <button className={footButton} disabled={saving || busy} onClick={requestCommit}>
                  <Check size={12} />
                  {t("table.commit")}
                </button>
                <button className={footButton} disabled={saving} onClick={clearChanges}>
                  <Undo2 size={12} />
                  {t("table.revert")}
                </button>
                <button className={footButton} onClick={showPreview}>
                  <FileCode2 size={12} />
                  {t("table.previewSql")}
                </button>
                <span className="ml-1 whitespace-nowrap text-amber-600 dark:text-amber-400">{t("table.pending", { n: dirtyCount })}</span>
              </>
            )}
          </span>
        ) : (
          readOnlyReason && (
            <span className="flex max-w-80 min-w-0 shrink-0 items-center gap-1" title={readOnlyReason}>
              <Lock size={11} className="shrink-0" />
              <span className="truncate">{t("table.readOnly", { reason: readOnlyReason })}</span>
            </span>
          )
        )}
        {children}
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
        <div className="mb-1 text-xs text-muted">{t(manual ? "query.editPreviewManual" : "table.previewHint")}</div>
      </Dialog>
      {picking && tgt && (
        <FkPicker
          kind={conn.kind}
          session={session}
          target={fkTarget(picking.fk)}
          current={picking.fk.columns.map((name) => rows[picking.r]?.[editCols.indexOf(name)] ?? null)}
          onPick={pickValues}
          onClose={() => setPicking(null)}
        />
      )}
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
