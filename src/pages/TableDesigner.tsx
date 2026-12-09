import { ArrowDown, ArrowUp, BetweenHorizontalStart, Check, Key, Loader2, Lock, Plus, Trash2 } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import ConnFlags from "../components/ConnFlags";
import { useObjectActions } from "../components/ObjectActions";
import { SqlViewer } from "../components/SqlEditor";
import { Button, Confirm, cx, Field, IconButton, Input, Segmented, Select, Switch, Tag } from "../components/ui";
import { designApi, errorMessage } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { useToast } from "../lib/store";
import type { CheckDef, ColumnDef, ConnView, DesignInfo, ForeignKeyDef, IndexDef, IndexPart, TableDef } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  /** 为空时新建表。 */
  table: string;
  /** 变化时重新读取表结构。 */
  reload?: number;
  onDirty: (dirty: boolean) => void;
  /** 保存后表名（新建或改名）。 */
  onSaved: (table: string) => void;
}

type Sub = "columns" | "indexes" | "foreignKeys" | "checks" | "options" | "sql";

const newColumn = (): ColumnDef => ({
  name: "",
  dataType: "",
  notNull: false,
  default: "",
  autoIncrement: false,
  generated: "",
  stored: false,
  onUpdate: "",
  charset: "",
  collation: "",
  comment: "",
  orig: "",
});

const newTable = (): TableDef => ({
  name: "",
  columns: [newColumn()],
  primaryKey: [],
  primaryKeyName: "",
  indexes: [],
  foreignKeys: [],
  checks: [],
  engine: "",
  charset: "",
  collation: "",
  autoIncrement: null,
  comment: "",
  options: "",
});

/** 按顶层逗号拆开，括号和引号里的逗号不算。 */
function splitTop(s: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let quote = "";
  let start = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote) {
      if (c === quote) quote = "";
    } else if (c === "'" || c === '"' || c === "`") quote = c;
    else if (c === "(") depth++;
    else if (c === ")") depth--;
    else if (c === "," && depth === 0) {
      out.push(s.slice(start, i));
      start = i + 1;
    }
  }
  out.push(s.slice(start));
  return out.map((x) => x.trim()).filter(Boolean);
}

/** 索引的列写成文本：`a, b(10) DESC, (lower(c))`，括号里的是表达式。 */
const formatParts = (parts: IndexPart[]) =>
  parts.map((p) => (p.expr ? `(${p.expr})` : p.column + (p.length ? `(${p.length})` : "")) + (p.desc ? " DESC" : "")).join(", ");

function parseParts(s: string): IndexPart[] {
  return splitTop(s).map((text) => {
    let p = text;
    let desc = false;
    const order = /\s+(asc|desc)$/i.exec(p);
    if (order) {
      desc = order[1].toLowerCase() === "desc";
      p = p.slice(0, order.index).trim();
    }
    if (p.startsWith("(") && p.endsWith(")")) return { column: "", expr: p.slice(1, -1).trim(), length: null, desc };
    const len = /^(.*?)\s*\((\d+)\)$/.exec(p);
    if (len) return { column: len[1], expr: "", length: Number(len[2]), desc };
    return { column: p, expr: "", length: null, desc };
  });
}

const parseList = (s: string) => splitTop(s);

/** 列改名时，主键、索引和外键里的引用跟着改。 */
function renameRefs(d: TableDef, from: string, to: string): TableDef {
  if (!from) return d;
  const map = (n: string) => (n === from ? to : n);
  return {
    ...d,
    primaryKey: d.primaryKey.map(map),
    indexes: d.indexes.map((i) => ({ ...i, columns: i.columns.map((p) => (p.expr ? p : { ...p, column: map(p.column) })) })),
    foreignKeys: d.foreignKeys.map((f) => ({ ...f, columns: f.columns.map(map) })),
  };
}

/** 删除列时去掉对它的引用，没有列了的索引和用到它的外键一起删除。 */
function dropRefs(d: TableDef, name: string): TableDef {
  if (!name) return d;
  return {
    ...d,
    primaryKey: d.primaryKey.filter((n) => n !== name),
    indexes: d.indexes
      .map((i) => ({ ...i, columns: i.columns.filter((p) => p.expr || p.column !== name) }))
      .filter((i) => i.columns.length > 0),
    foreignKeys: d.foreignKeys.filter((f) => !f.columns.includes(name)),
  };
}

const cellInput =
  "h-7 w-full min-w-0 rounded border border-transparent bg-transparent px-1.5 text-[13px] text-ink outline-none placeholder:text-muted/50 hover:border-line focus:border-accent focus:bg-surface disabled:opacity-50";
const cellSelect = cx(cellInput, "pr-1");

function CellInput({ mono, className, ...rest }: React.InputHTMLAttributes<HTMLInputElement> & { mono?: boolean }) {
  return <input spellCheck={false} autoComplete="off" className={cx(cellInput, mono && "font-mono text-xs", className)} {...rest} />;
}

/** 编辑时先改草稿，离开输入框或按回车时才解析提交。 */
function DraftInput({ value, onCommit, ...rest }: Omit<React.InputHTMLAttributes<HTMLInputElement>, "value" | "onChange"> & { value: string; onCommit: (v: string) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  return (
    <CellInput
      mono
      {...rest}
      value={draft ?? value}
      onFocus={() => setDraft(value)}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={() => {
        if (draft !== null && draft !== value) onCommit(draft);
        setDraft(null);
      }}
      onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
    />
  );
}

function Checkbox({ checked, onChange, disabled }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return <input type="checkbox" className="size-3.5 accent-accent disabled:opacity-40" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />;
}

function Th({ children, className }: { children?: ReactNode; className?: string }) {
  return <th className={cx("sticky top-0 z-10 border-b border-line bg-surface px-1.5 py-1.5 text-left text-xs font-medium whitespace-nowrap text-muted", className)}>{children}</th>;
}

function Td({ children, className }: { children?: ReactNode; className?: string }) {
  return <td className={cx("border-b border-line/60 px-0.5 py-0.5", className)}>{children}</td>;
}

/** 表设计器：字段、索引、外键、检查约束和表选项，保存前预览 CREATE / ALTER 语句。 */
export default function TableDesigner({ conn, database, schema, table, reload, onDirty, onSaved }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const db = useDb();
  const actions = useObjectActions();
  const caps = conn.caps;
  const ro = !!conn.readOnly;
  const listId = useId();
  const [info, setInfo] = useState<DesignInfo | null>(null);
  /** 读取时的表结构，新建表时为 null。 */
  const [original, setOriginal] = useState<TableDef | null>(null);
  /** 和它比较判断有没有修改。 */
  const [initial, setInitial] = useState<TableDef | null>(null);
  const [def, setDef] = useState<TableDef | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [sub, setSub] = useState<Sub>("columns");
  const [sel, setSel] = useState(0);
  const [preview, setPreview] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(false);

  const load = async (name: string) => {
    try {
      const d = name ? await designApi.load(conn.id, database, schema, name) : null;
      const init = d ?? newTable();
      setOriginal(d);
      setInitial(init);
      setDef(init);
      setSel((s) => Math.min(s, Math.max(init.columns.length - 1, 0)));
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  useEffect(() => {
    designApi.info(conn.id, database).then(setInfo, () => {});
    db.loadObjects(conn.id, database, schema, false, true);
  }, [conn.id, database, schema]);
  useEffect(() => {
    load(table);
  }, [conn.id, database, schema, reload]);

  const defKey = JSON.stringify(def);
  const dirty = !!def && defKey !== JSON.stringify(initial);
  useEffect(() => onDirty(dirty), [dirty]);

  useEffect(() => {
    if (sub !== "sql" || !def) return;
    let stale = false;
    const timer = setTimeout(() => {
      designApi.sql(conn.id, { database, schema, original, table: def }).then(
        (sql) => !stale && setPreview({ sql }),
        (e) => !stale && setPreview({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [sub, defKey]);

  const tables = useMemo(
    () => (db.objects[cacheKey(conn.id, database, schema)] ?? []).filter((o) => o.kind === "table").map((o) => o.name),
    [db.objects, conn.id, database, schema],
  );

  const update = (f: (d: TableDef) => TableDef) => setDef((d) => d && f(d));
  const setTable = (patch: Partial<TableDef>) => update((d) => ({ ...d, ...patch }));
  const setCol = (i: number, patch: Partial<ColumnDef>) =>
    update((d) => {
      const old = d.columns[i];
      const next = { ...d, columns: d.columns.map((c, j) => (j === i ? { ...c, ...patch } : c)) };
      return patch.name !== undefined && patch.name !== old.name ? renameRefs(next, old.name, patch.name) : next;
    });
  const togglePk = (i: number) =>
    update((d) => {
      const name = d.columns[i].name;
      if (!name) return d;
      if (d.primaryKey.includes(name)) return { ...d, primaryKey: d.primaryKey.filter((n) => n !== name) };
      return { ...d, primaryKey: [...d.primaryKey, name], columns: d.columns.map((c, j) => (j === i ? { ...c, notNull: true } : c)) };
    });
  const addColumn = (at: number) => {
    update((d) => ({ ...d, columns: [...d.columns.slice(0, at), newColumn(), ...d.columns.slice(at)] }));
    setSel(at);
  };
  const deleteColumn = (i: number) => {
    update((d) => dropRefs({ ...d, columns: d.columns.filter((_, j) => j !== i) }, d.columns[i].name));
    setSel((s) => Math.max(0, Math.min(s, (def?.columns.length ?? 1) - 2)));
  };
  /** 不能调整已有列顺序的数据库，只能在新加的列之间移动。 */
  const canMove = (i: number, j: number) => {
    const cols = def?.columns ?? [];
    if (j < 0 || j >= cols.length) return false;
    return caps.columnOrder || !original || (!cols[i].orig && !cols[j].orig);
  };
  const move = (i: number, j: number) => {
    if (!canMove(i, j)) return;
    update((d) => {
      const cols = [...d.columns];
      [cols[i], cols[j]] = [cols[j], cols[i]];
      return { ...d, columns: cols };
    });
    setSel(j);
  };

  const setIndex = (i: number, patch: Partial<IndexDef>) => update((d) => ({ ...d, indexes: d.indexes.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  const setFk = (i: number, patch: Partial<ForeignKeyDef>) => update((d) => ({ ...d, foreignKeys: d.foreignKeys.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  const setCheck = (i: number, patch: Partial<CheckDef>) => update((d) => ({ ...d, checks: d.checks.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  const tableName = def?.name.trim() || "t";

  const add = () => {
    if (!def) return;
    if (sub === "columns") return addColumn(def.columns.length);
    if (sub === "indexes")
      return update((d) => ({
        ...d,
        indexes: [...d.indexes, { name: `idx_${tableName}_${d.indexes.length + 1}`, columns: [], unique: false, kind: "", method: "", constraint: false, sql: "" }],
      }));
    if (sub === "foreignKeys")
      return update((d) => ({
        ...d,
        foreignKeys: [
          ...d.foreignKeys,
          { name: `fk_${tableName}_${d.foreignKeys.length + 1}`, columns: [], refSchema: "", refTable: "", refColumns: [], onUpdate: "", onDelete: "" },
        ],
      }));
    if (sub === "checks") return update((d) => ({ ...d, checks: [...d.checks, { name: `ck_${tableName}_${d.checks.length + 1}`, expr: "" }] }));
  };

  const requestSave = () => {
    if (!dirty || ro || saving) return;
    if (conn.production) setConfirm(true);
    else save();
  };
  const save = async () => {
    if (!def) return;
    setSaving(true);
    try {
      const r = await designApi.save(conn.id, { database, schema, original, table: def });
      toast.success(t("design.saved", { time: formatDuration(r.elapsedMs) }));
      const name = def.name.trim();
      onSaved(name);
      actions.notify({ conn, database, schema }, original && original.name !== name ? { type: "rename", name: original.name, to: name } : null);
      await load(name);
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const saveRef = useRef(requestSave);
  saveRef.current = requestSave;
  const onKey = (e: React.KeyboardEvent) => {
    if (!e.defaultPrevented && isHotkey(e, km, "save")) {
      e.preventDefault();
      // 先让正在编辑的输入框提交草稿，渲染后再保存。
      (document.activeElement as HTMLElement | null)?.blur();
      setTimeout(() => saveRef.current());
    }
  };

  if (error && !def)
    return <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{error}</div>;
  if (!def)
    return (
      <div className="flex flex-1 items-center justify-center text-xs text-muted">
        <Loader2 size={14} className="mr-1.5 animate-spin" />
        {t("common.loading")}
      </div>
    );

  const hasOptions = caps.comments || caps.tableOptions || caps.charset;
  const subs: { value: Sub; label: string }[] = [
    { value: "columns", label: t("design.tab.columns") },
    { value: "indexes", label: t("design.tab.indexes") },
    { value: "foreignKeys", label: t("design.tab.foreignKeys") },
    { value: "checks", label: t("design.tab.checks") },
    ...(hasOptions ? [{ value: "options" as const, label: t("design.tab.options") }] : []),
    { value: "sql", label: t("design.tab.sql") },
  ];
  const col = def.columns[sel];
  const collations = (charset: string) => (info?.collations ?? []).filter((c) => !charset || !c.charset || c.charset === charset);
  const opt = (values: string[]) => [{ value: "", label: t("obj.default") }, ...values.map((v) => ({ value: v, label: v }))];
  const rules = info?.fkRules ?? [];

  return (
    <div className="flex h-full min-h-0 flex-col" onKeyDown={onKey}>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="shrink-0 text-xs text-muted">{t("design.tableName")}</span>
        <div className="w-64 min-w-0">
          <Input className="h-7.5" value={def.name} autoFocus={!table} onChange={(e) => setTable({ name: e.target.value })} />
        </div>
        <Button size="sm" variant="primary" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || ro || saving} onClick={requestSave}>
          {t("design.save")}
        </Button>
        {ro && (
          <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted">
            <Lock size={13} className="shrink-0" />
            <span className="truncate">{t("design.readOnly")}</span>
          </span>
        )}
        <span className="flex-1" />
        <ConnFlags conn={conn} />
      </div>

      <div className="flex h-10 shrink-0 items-center gap-1 border-b border-line px-2">
        <Segmented className="h-7.5" value={sub} onChange={setSub} options={subs} />
        <span className="flex-1" />
        {sub !== "options" && sub !== "sql" && (
          <Button size="sm" variant="ghost" icon={<Plus size={14} />} onClick={add}>
            {t("design.add")}
          </Button>
        )}
        {sub === "columns" && (
          <>
            <Button size="sm" variant="ghost" icon={<BetweenHorizontalStart size={14} />} onClick={() => addColumn(Math.min(sel, def.columns.length))}>
              {t("design.insert")}
            </Button>
            <Button size="sm" variant="ghost" icon={<Trash2 size={14} />} disabled={!col} onClick={() => deleteColumn(sel)}>
              {t("design.delete")}
            </Button>
            <IconButton label={t("design.moveUp")} size="sm" disabled={!canMove(sel, sel - 1)} onClick={() => move(sel, sel - 1)}>
              <ArrowUp size={14} />
            </IconButton>
            <IconButton label={t("design.moveDown")} size="sm" disabled={!canMove(sel, sel + 1)} onClick={() => move(sel, sel + 1)}>
              <ArrowDown size={14} />
            </IconButton>
          </>
        )}
      </div>

      <datalist id={`${listId}-types`}>
        {info?.types.map((ty) => <option key={ty} value={ty} />)}
      </datalist>
      <datalist id={`${listId}-tables`}>
        {tables.map((n) => <option key={n} value={n} />)}
      </datalist>

      {sub === "columns" ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <div className="min-h-0 flex-1 overflow-auto">
            <table className="w-full border-separate border-spacing-0">
              <thead>
                <tr>
                  <Th className="w-7" />
                  <Th className="min-w-36">{t("design.col.name")}</Th>
                  <Th className="min-w-40">{t("design.col.type")}</Th>
                  <Th className="w-16 text-center">{t("design.col.notNull")}</Th>
                  <Th className="w-14 text-center">{t("design.col.primaryKey")}</Th>
                  <Th className="w-14 text-center">{t("design.col.autoIncrement")}</Th>
                  <Th className="min-w-32">{t("design.col.default")}</Th>
                  {caps.comments && <Th className="min-w-40">{t("design.col.comment")}</Th>}
                </tr>
              </thead>
              <tbody>
                {def.columns.map((c, i) => {
                  const pk = !!c.name && def.primaryKey.includes(c.name);
                  return (
                    <tr key={i} onFocus={() => setSel(i)} onMouseDown={() => setSel(i)} className={sel === i ? "bg-accent/10" : "hover:bg-subtle/60"}>
                      <Td className="text-center text-amber-500">{pk && <Key size={12} className="inline" />}</Td>
                      <Td>
                        <CellInput value={c.name} autoFocus={!table && i === 0 && !!def.name} onChange={(e) => setCol(i, { name: e.target.value })} />
                      </Td>
                      <Td>
                        <CellInput mono list={`${listId}-types`} value={c.dataType} onChange={(e) => setCol(i, { dataType: e.target.value })} />
                      </Td>
                      <Td className="text-center">
                        <Checkbox checked={c.notNull} onChange={(v) => setCol(i, { notNull: v })} />
                      </Td>
                      <Td className="text-center">
                        <Checkbox checked={pk} disabled={!c.name} onChange={() => togglePk(i)} />
                      </Td>
                      <Td className="text-center">
                        <Checkbox checked={c.autoIncrement} onChange={(v) => setCol(i, { autoIncrement: v })} />
                      </Td>
                      <Td>
                        <CellInput mono value={c.default} disabled={!!c.generated} onChange={(e) => setCol(i, { default: e.target.value })} />
                      </Td>
                      {caps.comments && (
                        <Td>
                          <CellInput value={c.comment} onChange={(e) => setCol(i, { comment: e.target.value })} />
                        </Td>
                      )}
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          {col && (
            <div className="grid shrink-0 grid-cols-[repeat(auto-fill,minmax(14rem,1fr))] gap-3 border-t border-line px-3 py-3">
              {caps.charset && (
                <Field label={t("obj.charset")}>
                  <Select
                    value={col.charset}
                    options={opt((info?.charsets ?? []).map((c) => c.name))}
                    onChange={(charset) => setCol(sel, { charset, collation: collations(charset).some((c) => c.name === col.collation) ? col.collation : "" })}
                  />
                </Field>
              )}
              <Field label={t("obj.collation")}>
                <Select value={col.collation} options={opt(collations(col.charset || def.charset).map((c) => c.name))} onChange={(collation) => setCol(sel, { collation })} />
              </Field>
              {caps.onUpdate && (
                <Field label={t("design.onUpdate")}>
                  <Input mono value={col.onUpdate} placeholder="CURRENT_TIMESTAMP" onChange={(e) => setCol(sel, { onUpdate: e.target.value })} />
                </Field>
              )}
              <Field label={t("design.generated")} hint={t("design.generatedHint")}>
                <Input
                  mono
                  value={col.generated}
                  onChange={(e) => setCol(sel, { generated: e.target.value, ...(col.generated ? {} : { stored: true }) })}
                />
              </Field>
              {!!col.generated && (
                <Field label={t("design.stored")} hint={t("design.storedHint")}>
                  <div className="flex h-8.5 items-center">
                    <Switch checked={col.stored} onChange={(stored) => setCol(sel, { stored })} label={t("design.stored")} />
                  </div>
                </Field>
              )}
            </div>
          )}
        </div>
      ) : sub === "indexes" ? (
        <div className="min-h-0 flex-1 overflow-auto">
          <table className="w-full border-separate border-spacing-0">
            <thead>
              <tr>
                <Th className="min-w-44">{t("design.index.name")}</Th>
                <Th className="min-w-56">{t("design.index.columns")}</Th>
                <Th className="w-32">{t("design.index.type")}</Th>
                {!!info?.indexMethods.length && <Th className="w-28">{t("design.index.method")}</Th>}
                <Th className="w-10" />
              </tr>
            </thead>
            <tbody>
              {def.indexes.map((x, i) => (
                <tr key={i} className="hover:bg-subtle/60">
                  <Td>
                    <div className="flex items-center gap-1">
                      <CellInput value={x.name} placeholder={x.constraint ? t("obj.default") : undefined} onChange={(e) => setIndex(i, { name: e.target.value })} />
                      {x.constraint && <Tag>{t("design.index.constraint")}</Tag>}
                    </div>
                  </Td>
                  <Td>
                    <DraftInput value={formatParts(x.columns)} placeholder={t("design.index.columnsHint")} onCommit={(v) => setIndex(i, { columns: parseParts(v) })} />
                  </Td>
                  <Td>
                    <select
                      className={cellSelect}
                      value={x.kind || (x.unique ? "UNIQUE" : "")}
                      onChange={(e) => {
                        const v = e.target.value;
                        setIndex(i, v === "UNIQUE" ? { unique: true, kind: "" } : v ? { unique: false, kind: v, method: "" } : { unique: false, kind: "" });
                      }}
                    >
                      <option value="">{t("design.index.normal")}</option>
                      <option value="UNIQUE">{t("design.index.unique")}</option>
                      {info?.indexKinds.map((k) => (
                        <option key={k} value={k}>
                          {k}
                        </option>
                      ))}
                    </select>
                  </Td>
                  {!!info?.indexMethods.length && (
                    <Td>
                      <select className={cellSelect} value={x.method} disabled={!!x.kind || x.constraint} onChange={(e) => setIndex(i, { method: e.target.value })}>
                        <option value="">{t("obj.default")}</option>
                        {info.indexMethods.map((m) => (
                          <option key={m} value={m}>
                            {m}
                          </option>
                        ))}
                      </select>
                    </Td>
                  )}
                  <Td className="text-center">
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => update((d) => ({ ...d, indexes: d.indexes.filter((_, j) => j !== i) }))}>
                      <Trash2 size={13} />
                    </IconButton>
                  </Td>
                </tr>
              ))}
            </tbody>
          </table>
          {!def.indexes.length && <div className="px-4 py-6 text-center text-xs text-muted">{t("design.index.empty")}</div>}
        </div>
      ) : sub === "foreignKeys" ? (
        <div className="min-h-0 flex-1 overflow-auto">
          <table className="w-full border-separate border-spacing-0">
            <thead>
              <tr>
                <Th className="min-w-40">{t("design.fk.name")}</Th>
                <Th className="min-w-36">{t("design.fk.columns")}</Th>
                <Th className="min-w-36">{t("design.fk.refTable")}</Th>
                <Th className="min-w-36">{t("design.fk.refColumns")}</Th>
                <Th className="w-32">{t("design.fk.onUpdate")}</Th>
                <Th className="w-32">{t("design.fk.onDelete")}</Th>
                <Th className="w-10" />
              </tr>
            </thead>
            <tbody>
              {def.foreignKeys.map((x, i) => (
                <tr key={i} className="hover:bg-subtle/60">
                  <Td>
                    <CellInput value={x.name} placeholder={t("obj.default")} onChange={(e) => setFk(i, { name: e.target.value })} />
                  </Td>
                  <Td>
                    <DraftInput value={x.columns.join(", ")} placeholder="a, b" onCommit={(v) => setFk(i, { columns: parseList(v) })} />
                  </Td>
                  <Td>
                    <CellInput
                      mono
                      list={`${listId}-tables`}
                      value={x.refSchema ? `${x.refSchema}.${x.refTable}` : x.refTable}
                      onChange={(e) => {
                        const v = e.target.value;
                        const dot = v.indexOf(".");
                        setFk(i, dot > 0 ? { refSchema: v.slice(0, dot), refTable: v.slice(dot + 1) } : { refSchema: "", refTable: v });
                      }}
                    />
                  </Td>
                  <Td>
                    <DraftInput value={x.refColumns.join(", ")} placeholder="id" onCommit={(v) => setFk(i, { refColumns: parseList(v) })} />
                  </Td>
                  {(["onUpdate", "onDelete"] as const).map((k) => (
                    <Td key={k}>
                      <select className={cellSelect} value={x[k]} onChange={(e) => setFk(i, { [k]: e.target.value })}>
                        <option value="">{t("obj.default")}</option>
                        {rules.map((r) => (
                          <option key={r} value={r}>
                            {r}
                          </option>
                        ))}
                      </select>
                    </Td>
                  ))}
                  <Td className="text-center">
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => update((d) => ({ ...d, foreignKeys: d.foreignKeys.filter((_, j) => j !== i) }))}>
                      <Trash2 size={13} />
                    </IconButton>
                  </Td>
                </tr>
              ))}
            </tbody>
          </table>
          {!def.foreignKeys.length && <div className="px-4 py-6 text-center text-xs text-muted">{t("design.fk.empty")}</div>}
        </div>
      ) : sub === "checks" ? (
        <div className="min-h-0 flex-1 overflow-auto">
          <table className="w-full border-separate border-spacing-0">
            <thead>
              <tr>
                <Th className="w-56">{t("design.check.name")}</Th>
                <Th>{t("design.check.expr")}</Th>
                <Th className="w-10" />
              </tr>
            </thead>
            <tbody>
              {def.checks.map((x, i) => (
                <tr key={i} className="hover:bg-subtle/60">
                  <Td>
                    <CellInput value={x.name} placeholder={t("obj.default")} onChange={(e) => setCheck(i, { name: e.target.value })} />
                  </Td>
                  <Td>
                    <CellInput mono value={x.expr} placeholder="price > 0" onChange={(e) => setCheck(i, { expr: e.target.value })} />
                  </Td>
                  <Td className="text-center">
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => update((d) => ({ ...d, checks: d.checks.filter((_, j) => j !== i) }))}>
                      <Trash2 size={13} />
                    </IconButton>
                  </Td>
                </tr>
              ))}
            </tbody>
          </table>
          {!def.checks.length && <div className="px-4 py-6 text-center text-xs text-muted">{t("design.check.empty")}</div>}
        </div>
      ) : sub === "options" ? (
        <div className="min-h-0 flex-1 overflow-auto p-4">
          <div className="grid max-w-2xl grid-cols-2 gap-4">
            {caps.comments && (
              <Field label={t("design.tableComment")} className="col-span-2">
                <Input value={def.comment} onChange={(e) => setTable({ comment: e.target.value })} />
              </Field>
            )}
            {caps.tableOptions && (
              <Field label={t("design.engine")}>
                <Select value={def.engine} options={opt(info?.engines ?? [])} onChange={(engine) => setTable({ engine })} />
              </Field>
            )}
            {caps.tableOptions && (
              <Field label={t("design.autoIncrementStart")}>
                <Input
                  mono
                  inputMode="numeric"
                  value={def.autoIncrement ?? ""}
                  onChange={(e) => {
                    const v = e.target.value.replace(/\D/g, "");
                    setTable({ autoIncrement: v ? Number(v) : null });
                  }}
                />
              </Field>
            )}
            {caps.charset && (
              <Field label={t("obj.charset")}>
                <Select
                  value={def.charset}
                  options={opt((info?.charsets ?? []).map((c) => c.name))}
                  onChange={(charset) => setTable({ charset, collation: collations(charset).some((c) => c.name === def.collation) ? def.collation : "" })}
                />
              </Field>
            )}
            {caps.charset && (
              <Field label={t("obj.collation")}>
                <Select value={def.collation} options={opt(collations(def.charset).map((c) => c.name))} onChange={(collation) => setTable({ collation })} />
              </Field>
            )}
          </div>
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col">
          {!preview ? (
            <div className="flex flex-1 items-center justify-center text-xs text-muted">
              <Loader2 size={14} className="mr-1.5 animate-spin" />
              {t("common.loading")}
            </div>
          ) : "error" in preview ? (
            <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{preview.error}</div>
          ) : preview.sql.length === 0 ? (
            <div className="px-4 py-6 text-center text-xs text-muted">{t("design.noChanges")}</div>
          ) : (
            <SqlViewer kind={conn.kind} value={preview.sql.map((s) => (s.trimEnd().endsWith(";") ? s : `${s};`)).join("\n\n")} className="min-h-0 flex-1" />
          )}
        </div>
      )}

      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("design.productionConfirm", { name: conn.name })}
        confirmText={t("design.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirm(false)}
      />
    </div>
  );
}
