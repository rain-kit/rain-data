import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { ArrowDown, ArrowUp, BetweenHorizontalStart, Check, ClipboardPaste, Copy, Ellipsis, Key, Loader2, Lock, Plus, Trash2 } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import ConnFlags from "../components/ConnFlags";
import { useObjectActions } from "../components/ObjectActions";
import PartsPicker, { columnPart } from "../components/PartsPicker";
import { SqlViewer } from "../components/SqlEditor";
import { Button, Confirm, ContextMenu, cx, Dialog, Field, IconButton, Input, Segmented, Select, Switch, Tag, TextArea, type MenuItem } from "../components/ui";
import { dbApi, designApi, errorMessage } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { clipText, DESIGN_PARTS, makeClip, newColumn, parseClip, pasteClip, type DesignClip, type DesignPart } from "../lib/designClip";
import { formatDuration, isMac, MOD, upperNames } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { eventKey, isHotkey, useKeymap } from "../lib/keys";
import { useToast } from "../lib/store";
import type { CheckDef, ColumnDef, ConnView, DesignInfo, ForeignKeyDef, IndexDef, IndexPart, MergeTree, TableDef } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";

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

type Sub = DesignPart | "options" | "sql";

type Picked = Record<DesignPart, number[]>;
const noPicks = (): Picked => ({ columns: [], indexes: [], foreignKeys: [], checks: [] });

const isPart = (s: Sub): s is DesignPart => (DESIGN_PARTS as Sub[]).includes(s);

const isTextInput = (el: EventTarget | null) =>
  (el instanceof HTMLInputElement && el.type !== "checkbox" && el.type !== "radio") || el instanceof HTMLTextAreaElement || (el instanceof HTMLElement && el.isContentEditable);

/** 输入框里选中了文字，或页面上选中了文字时，复制交给系统。 */
function hasTextSelection(el: EventTarget | null) {
  if ((el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) && el.selectionStart !== el.selectionEnd) return true;
  return !!window.getSelection()?.toString();
}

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
const formatList = (parts: IndexPart[]) => parts.map((p) => p.column).join(", ");
const parseListParts = (s: string) => parseList(s).map(columnPart);

/** 引号里的括号（enum 的值）不算长度；Oracle 和达梦的长度可以带单位：`varchar2(100 char)`。 */
const SIZE = /^([^'"]*?)\s*\(\s*(\d+(?:\s+(?:byte|char))?)\s*(?:,\s*(\d+)\s*)?\)(.*)$/is;
/** 带单位的长度，如 `100 CHAR`。 */
const UNIT_LENGTH = /^\s*(\d+)\s*(byte|char)\s*$/i;
/** 长度插在这些后缀前面：`int unsigned` → `int(11) unsigned`、`timestamp with time zone`、`varchar[]`。 */
const SIZE_BEFORE = /\s+(?:unsigned|signed|zerofill|with(?:out)?\s+time\s+zone)\b|\s*\[/i;

/** 类型拆成名称、长度和小数位：`decimal(10,2) unsigned` → `decimal unsigned`、10、2；括号里不是数字时（如 enum 的值）不拆。 */
function splitType(t: string) {
  const m = SIZE.exec(t);
  return m ? { name: m[1] + m[4], length: m[2], scale: m[3] ?? "" } : { name: t, length: "", scale: "" };
}

/** 去掉 unsigned 这类后缀后的小写类型名，用来查默认长度。 */
function baseType(name: string) {
  const n = name.trim();
  const m = SIZE_BEFORE.exec(n);
  return (m ? n.slice(0, m.index) : n).trim().toLowerCase();
}

/** 名称里自己带了括号（直接输入 `varchar(20)`、enum 的值）时以它为准。 */
function joinType(name: string, length: string, scale: string) {
  const n = name.trim();
  if (!length || n.includes("(")) return n;
  const size = `(${length}${scale ? `,${scale}` : ""})`;
  const m = SIZE_BEFORE.exec(n);
  return m ? n.slice(0, m.index) + size + n.slice(m.index) : n + size;
}

/** ClickHouse 的 Nullable 写在类型里，LowCardinality 时写在它里面。 */
const NULLABLE = /^(LowCardinality\(\s*)?Nullable\(/i;
/** 这些类型不能放进 Nullable。 */
const NEVER_NULL = /^(Array|Map|Tuple|Nested|AggregateFunction|SimpleAggregateFunction|Variant|Dynamic|JSON|Point|Ring|LineString|MultiLineString|Polygon|MultiPolygon)\b/i;

function setNullable(type: string, on: boolean): string {
  const s = type.trim();
  if (on === NULLABLE.test(s)) return s;
  const low = /^LowCardinality\((.*)\)$/is.exec(s);
  const inner = (low ? low[1] : s).trim();
  const next = on ? `Nullable(${inner})` : inner.slice(inner.indexOf("(") + 1, -1).trim();
  return low ? `LowCardinality(${next})` : next;
}

type DefaultKind = "DEFAULT" | "MATERIALIZED" | "ALIAS" | "EPHEMERAL";
const DEFAULT_KINDS: DefaultKind[] = ["DEFAULT", "MATERIALIZED", "ALIAS", "EPHEMERAL"];
const defaultKindOf = (c: ColumnDef): DefaultKind => (c.generated ? (c.stored ? "MATERIALIZED" : "ALIAS") : c.ephemeral ? "EPHEMERAL" : "DEFAULT");
/** MATERIALIZED、ALIAS 的表达式放在 generated 里，还没填时用一个空格记住选了这一种，生成语句时会去掉。 */
function withDefault(kind: DefaultKind, expr: string): Partial<ColumnDef> {
  const generated = kind === "MATERIALIZED" || kind === "ALIAS";
  return {
    generated: generated ? expr || " " : "",
    stored: kind === "MATERIALIZED",
    ephemeral: kind === "EPHEMERAL",
    default: generated ? "" : expr,
  };
}

const NO_MERGE_TREE: MergeTree = { orderBy: "", primaryKey: "", sampleBy: "", ttl: "", settings: "", projections: [] };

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
const cellPicker = cx(cellInput, "font-mono text-xs");

function CellInput({ mono, className, ...rest }: React.InputHTMLAttributes<HTMLInputElement> & { mono?: boolean }) {
  return <input spellCheck={false} autoComplete="off" className={cx(cellInput, mono && "font-mono text-xs", className)} {...rest} />;
}

/** 每次输入都提交，编辑时显示原样的输入，不被拆分后的结果打断（如名称末尾的空格、刚输入的括号）。 */
function LiveInput({ value, onCommit, ...rest }: Omit<React.ComponentProps<typeof CellInput>, "value" | "onChange"> & { value: string; onCommit: (v: string) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  return (
    <CellInput
      {...rest}
      value={draft ?? value}
      onFocus={(e) => {
        setDraft(value);
        rest.onFocus?.(e);
      }}
      onChange={(e) => {
        setDraft(e.target.value);
        onCommit(e.target.value);
      }}
      onBlur={() => setDraft(null)}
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
  /** 各个分页里选中的行，按住 Ctrl（macOS 上是 ⌘）或 Shift 点击可以多选。 */
  const [picked, setPicked] = useState<Picked>(noPicks);
  const anchor = useRef<Partial<Record<DesignPart, number>>>({});
  /** onRow 为 false 时是在列表空白处右键，只能添加和粘贴。 */
  const [menu, setMenu] = useState<{ x: number; y: number; onRow: boolean } | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const [preview, setPreview] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(false);
  /** 在窗口里编辑的字段注释：行号和草稿。 */
  const [commentEdit, setCommentEdit] = useState<{ row: number; value: string } | null>(null);

  const load = async (name: string) => {
    try {
      await db.open(conn.id);
      const d = name ? await designApi.load(conn.id, database, schema, name) : null;
      const init = d ?? newTable();
      setOriginal(d);
      setInitial(init);
      setDef(init);
      setSel((s) => Math.min(s, Math.max(init.columns.length - 1, 0)));
      setPicked(noPicks());
      anchor.current = {};
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  useEffect(() => {
    void db.open(conn.id).then(() => {
      designApi.info(conn.id, database).then(setInfo, () => {});
      db.loadObjects(conn.id, database, schema, false, true);
    });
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
  const setCol = (i: number, patch: Partial<ColumnDef>) => update((d) => ({ ...d, columns: d.columns.map((c, j) => (j === i ? { ...c, ...patch } : c)) }));
  /** 开始编辑列名时的表结构。输入过程中名称可能碰巧和别的列相同，引用每次都从它重新算，不会带走别的列的主键和索引。 */
  const nameStart = useRef<{ row: number; def: TableDef } | null>(null);
  const setName = (i: number, name: string) =>
    update((d) => {
      const start = nameStart.current?.row === i ? nameStart.current.def : d;
      const next = { ...d, columns: d.columns.map((c, j) => (j === i ? { ...c, name } : c)) };
      const { primaryKey, indexes, foreignKeys } = renameRefs(start, start.columns[i].name, name);
      return { ...next, primaryKey, indexes, foreignKeys };
    });
  /** 开始编辑类型时的完整类型；输入过程中每次都从它算长度，中途碰到的类型名不影响结果。 */
  const typeStart = useRef<{ row: number; type: string } | null>(null);
  const setType = (i: number, name: string) => {
    const cur = splitType(def?.columns[i]?.dataType ?? "");
    const start = typeStart.current?.row === i ? splitType(typeStart.current.type) : cur;
    let { length, scale } = start;
    if (baseType(name) !== baseType(start.name)) {
      const size = info?.sizes.find((s) => s.name === baseType(name));
      if (size) {
        length = size.length?.toString() ?? "";
        scale = size.length !== null ? (size.scale?.toString() ?? "") : "";
      }
    }
    setCol(i, { dataType: joinType(name, length, scale) });
  };
  const togglePk = (i: number) =>
    update((d) => {
      const name = d.columns[i].name;
      if (!name) return d;
      if (d.primaryKey.includes(name)) return { ...d, primaryKey: d.primaryKey.filter((n) => n !== name) };
      return { ...d, primaryKey: [...d.primaryKey, name], columns: d.columns.map((c, j) => (j === i ? { ...c, notNull: true } : c)) };
    });
  const pickOnly = (part: DesignPart, rows: number[]) => {
    setPicked((p) => ({ ...p, [part]: rows }));
    anchor.current[part] = rows[0];
  };
  /** 选中的行，从上到下；字段页没有选中时是当前行。 */
  const rowsOf = (part: DesignPart) => {
    const len = def ? def[part].length : 0;
    const rows = [...new Set(picked[part])].filter((i) => i < len).sort((a, b) => a - b);
    return rows.length || part !== "columns" || sel >= len ? rows : [sel];
  };
  const addColumn = (at: number) => {
    update((d) => ({ ...d, columns: [...d.columns.slice(0, at), newColumn(), ...d.columns.slice(at)] }));
    setSel(at);
    pickOnly("columns", [at]);
  };
  const deleteRows = (part: DesignPart, rows: number[]) => {
    if (!def || !rows.length) return;
    const drop = new Set(rows);
    const without = <T,>(list: T[]) => list.filter((_, j) => !drop.has(j));
    if (part === "columns") {
      update((d) => rows.reduce((acc, i) => dropRefs(acc, d.columns[i].name), { ...d, columns: without(d.columns) }));
      const s = Math.max(0, Math.min(rows[0], def.columns.length - rows.length - 1));
      setSel(s);
      pickOnly("columns", [s]);
      return;
    }
    update((d) => ({
      ...d,
      indexes: part === "indexes" ? without(d.indexes) : d.indexes,
      foreignKeys: part === "foreignKeys" ? without(d.foreignKeys) : d.foreignKeys,
      checks: part === "checks" ? without(d.checks) : d.checks,
    }));
    pickOnly(part, []);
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
    pickOnly("columns", [j]);
  };

  const setIndex = (i: number, patch: Partial<IndexDef>) => update((d) => ({ ...d, indexes: d.indexes.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  const setFk = (i: number, patch: Partial<ForeignKeyDef>) => update((d) => ({ ...d, foreignKeys: d.foreignKeys.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  /** 有排序键、TTL 和设置的表（ClickHouse）。 */
  const mt = !!info?.mergeTree;
  const tree = def?.mergeTree ?? NO_MERGE_TREE;
  const setTree = (patch: Partial<MergeTree>) => update((d) => ({ ...d, mergeTree: { ...(d.mergeTree ?? NO_MERGE_TREE), ...patch } }));
  const setProjection = (i: number, patch: Partial<CheckDef>) => setTree({ projections: tree.projections.map((x, j) => (j === i ? { ...x, ...patch } : x)) });
  const setCheck = (i: number, patch: Partial<CheckDef>) => update((d) => ({ ...d, checks: d.checks.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  const tableName = def?.name.trim() || "t";
  const columnNames = (def?.columns ?? []).map((c) => c.name.trim()).filter(Boolean);
  /** 外键引用的表的列；引用本表时取设计器里的列（包括还没保存的）。 */
  const refColumns = async (fk: ForeignKeyDef) => {
    const self = !fk.refSchema && fk.refTable.trim() === def?.name.trim();
    if (self) return columnNames;
    const [d, s] = caps.schemas ? [database, fk.refSchema || schema] : [fk.refSchema || database, schema];
    return (await dbApi.columns(conn.id, d, s, fk.refTable.trim())).map((c) => c.name);
  };

  const add = () => {
    if (!def) return;
    if (sub === "columns") return addColumn(def.columns.length);
    if (isPart(sub)) pickOnly(sub, [def[sub].length]);
    if (sub === "indexes")
      return update((d) => ({
        ...d,
        indexes: [...d.indexes, { name: `idx_${tableName}_${d.indexes.length + 1}`, columns: [], unique: false, kind: mt ? "minmax" : "", method: "", constraint: false, sql: "", ...(mt ? { granularity: 1 } : {}) }],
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

  const copyRows = (part: DesignPart) => {
    const rows = rowsOf(part);
    if (!def || !rows.length) return;
    writeText(clipText(makeClip(def, conn.kind, part, rows)))
      .then(() => toast.success(t("design.copied", { n: rows.length })))
      .catch(toast.error);
  };
  /** 粘贴到选中的最后一行后面；字段页选中的是一个空行时替换它。 */
  const applyClip = (clip: DesignClip) => {
    if (!def) return;
    // 先让正在编辑的输入框提交草稿。
    rootRef.current?.focus();
    const part = clip.part;
    const rows = sub === part ? rowsOf(part) : [];
    const first = def.columns[rows[0]];
    const blank = part === "columns" && rows.length === 1 && !!first && !first.orig && !first.name.trim() && !first.dataType.trim();
    const prepare = (d: TableDef) => (blank ? { ...d, columns: d.columns.filter((_, j) => j !== rows[0]) } : d);
    const target = { kind: conn.kind, caps, info, at: blank ? rows[0] : rows.length ? rows[rows.length - 1] + 1 : def[part].length };
    update((d) => pasteClip(prepare(d), clip, target).def);
    const added = pasteClip(prepare(def), clip, target).rows;
    setSub(part);
    pickOnly(part, added);
    if (part === "columns") setSel(added[0]);
  };
  const pasteRows = async () => {
    const clip = parseClip(await readText().catch(() => ""));
    if (clip) applyClip(clip);
    else toast.info(t("design.pasteEmpty"));
  };

  const pickRow = (part: DesignPart, i: number, e: React.MouseEvent) => {
    if (e.button !== 0) return;
    const toggle = isMac ? e.metaKey : e.ctrlKey;
    const control = e.target instanceof HTMLElement && !!e.target.closest("input, select, textarea, button");
    if (toggle || e.shiftKey || !control) {
      // 多选时不进入输入框；点在空白处时让键盘复制粘贴落在设计器上。
      e.preventDefault();
      rootRef.current?.focus();
    }
    const cur = rowsOf(part);
    const from = anchor.current[part] ?? (part === "columns" ? sel : undefined);
    if (e.shiftKey && from !== undefined) {
      const [a, b] = from < i ? [from, i] : [i, from];
      setPicked((p) => ({ ...p, [part]: Array.from({ length: b - a + 1 }, (_, k) => a + k) }));
      if (part === "columns") setSel(i);
      return;
    }
    if (toggle && cur.includes(i)) {
      const next = cur.filter((x) => x !== i);
      setPicked((p) => ({ ...p, [part]: next }));
      if (part === "columns" && sel === i && next.length) setSel(next[next.length - 1]);
      return;
    }
    if (part === "columns") setSel(i);
    if (toggle) {
      setPicked((p) => ({ ...p, [part]: [...cur, i] }));
      anchor.current[part] = i;
    } else pickOnly(part, [i]);
  };
  const focusRow = (part: DesignPart, i: number) => {
    if (part === "columns") setSel(i);
    if (!rowsOf(part).includes(i)) pickOnly(part, [i]);
  };
  const openMenu = (part: DesignPart, i: number, e: React.MouseEvent) => {
    if (hasTextSelection(e.target)) return;
    e.preventDefault();
    if (!rowsOf(part).includes(i)) {
      pickOnly(part, [i]);
      if (part === "columns") setSel(i);
    }
    setMenu({ x: e.clientX, y: e.clientY, onRow: true });
  };
  const openBlankMenu = (e: React.MouseEvent) => {
    if (e.defaultPrevented || hasTextSelection(e.target)) return;
    e.preventDefault();
    setMenu({ x: e.clientX, y: e.clientY, onRow: false });
  };
  const applyComment = () => {
    if (commentEdit) setCol(commentEdit.row, { comment: commentEdit.value });
    setCommentEdit(null);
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

  // 保存期间整个区域不能操作，焦点会丢；保存后还回来，快捷键才能继续用。
  const wasSaving = useRef(false);
  useEffect(() => {
    if (wasSaving.current && !saving && document.activeElement === document.body) rootRef.current?.focus();
    wasSaving.current = saving;
  }, [saving]);

  const saveRef = useRef(requestSave);
  saveRef.current = requestSave;
  /** 复制粘贴的快捷键只在行列表里（或点过行之后）生效，表名和字段属性的输入框照常。 */
  const inRows = (el: EventTarget | null) => el === rootRef.current || (el instanceof HTMLElement && !!el.closest("tbody"));
  const onKey = (e: React.KeyboardEvent) => {
    if (!e.defaultPrevented && isHotkey(e, km, "save")) {
      e.preventDefault();
      // 先让正在编辑的输入框提交草稿，渲染后再保存。
      (document.activeElement as HTMLElement | null)?.blur();
      setTimeout(() => saveRef.current());
      return;
    }
    if (e.defaultPrevented || !isPart(sub) || !inRows(e.target)) return;
    const key = eventKey(e);
    const text = isTextInput(e.target);
    if (key === "Mod-c" && !hasTextSelection(e.target)) {
      e.preventDefault();
      copyRows(sub);
    } else if (key === "Mod-v" && !text) {
      e.preventDefault();
      void pasteRows();
    } else if (key === "Mod-a" && !text) {
      e.preventDefault();
      pickOnly(sub, Array.from({ length: def?.[sub].length ?? 0 }, (_, i) => i));
    } else if (key === "Delete" && e.target === rootRef.current) {
      e.preventDefault();
      deleteRows(sub, rowsOf(sub));
    }
  };
  /** 输入框里粘贴的是复制的表结构时，按行粘贴。 */
  const onPaste = (e: React.ClipboardEvent) => {
    if (!isPart(sub) || !isTextInput(e.target) || !inRows(e.target)) return;
    const clip = parseClip(e.clipboardData.getData("text/plain"));
    if (!clip) return;
    e.preventDefault();
    applyClip(clip);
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

  const hasOptions = mt || caps.comments || caps.tableOptions || caps.charset;
  const subs: { value: Sub; label: string }[] = [
    { value: "columns", label: t("design.tab.columns") },
    { value: "indexes", label: t("design.tab.indexes") },
    ...(mt ? [] : [{ value: "foreignKeys" as const, label: t("design.tab.foreignKeys") }]),
    { value: "checks", label: t("design.tab.checks") },
    ...(hasOptions ? [{ value: "options" as const, label: t("design.tab.options") }] : []),
    { value: "sql", label: t("design.tab.sql") },
  ];
  const col = def.columns[sel];
  const sortKey = new Set(mt ? tree.orderBy.replace(/[()`]/g, " ").split(/[\s,]+/) : []);
  /** 建好后不能改的表选项。 */
  const fixed = mt && !!original;
  const treeEngine = /MergeTree/i.test(def.engine.trim() || "MergeTree");
  const collations = (charset: string) => (info?.collations ?? []).filter((c) => !charset || !c.charset || c.charset === charset);
  const opt = (values: string[]) => [{ value: "", label: t("obj.default") }, ...values.map((v) => ({ value: v, label: v }))];
  const rules = info?.fkRules ?? [];
  const part = isPart(sub) ? sub : null;
  const partRows = part ? rowsOf(part) : [];
  const copyLabel = partRows.length > 1 ? t("design.copyN", { n: partRows.length }) : t("design.copy");
  const menuLabels: Record<DesignPart, { add: MessageKey; del: MessageKey }> = {
    columns: { add: "design.menu.add.columns", del: "design.menu.delete.columns" },
    indexes: { add: "design.menu.add.indexes", del: "design.menu.delete.indexes" },
    foreignKeys: { add: "design.menu.add.foreignKeys", del: "design.menu.delete.foreignKeys" },
    checks: { add: "design.menu.add.checks", del: "design.menu.delete.checks" },
  };
  const menuItems = (p: DesignPart, onRow: boolean): MenuItem[] => {
    const one = partRows.length === 1 ? partRows[0] : -1;
    const items: MenuItem[] = [{ label: t(menuLabels[p].add), icon: <Plus size={14} />, onClick: add }];
    if (onRow && p === "columns" && partRows.length)
      items.push({ label: t("design.menu.insertColumn"), icon: <BetweenHorizontalStart size={14} />, onClick: () => addColumn(partRows[0]) });
    if (onRow) items.push({ label: copyLabel, hint: `${MOD}+C`, icon: <Copy size={14} />, divider: true, disabled: !partRows.length, onClick: () => copyRows(p) });
    items.push({ label: t("design.paste"), hint: `${MOD}+V`, icon: <ClipboardPaste size={14} />, divider: !onRow, onClick: () => void pasteRows() });
    if (onRow && p === "columns" && one >= 0)
      items.push(
        { label: t("design.moveUp"), icon: <ArrowUp size={14} />, divider: true, disabled: !canMove(one, one - 1), onClick: () => move(one, one - 1) },
        { label: t("design.moveDown"), icon: <ArrowDown size={14} />, disabled: !canMove(one, one + 1), onClick: () => move(one, one + 1) },
      );
    if (onRow) items.push({ label: t(menuLabels[p].del), icon: <Trash2 size={14} />, danger: true, divider: true, disabled: !partRows.length, onClick: () => deleteRows(p, partRows) });
    return items;
  };
  const rowProps = (p: DesignPart, i: number) => ({
    onMouseDown: (e: React.MouseEvent) => pickRow(p, i, e),
    onFocus: () => focusRow(p, i),
    onContextMenu: (e: React.MouseEvent) => openMenu(p, i, e),
    className: partRows.includes(i) ? "bg-accent/10" : "hover:bg-subtle/60",
  });

  return (
    <div ref={rootRef} tabIndex={-1} inert={saving} className="flex h-full min-h-0 flex-col outline-none" onKeyDown={onKey} onPaste={onPaste}>
      <div className="flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-1.5">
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

      <div className="flex min-h-10 shrink-0 flex-wrap items-center gap-1 border-b border-line px-2 py-1">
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
            <Button size="sm" variant="ghost" icon={<Trash2 size={14} />} disabled={!partRows.length} onClick={() => deleteRows("columns", partRows)}>
              {t("design.delete")}
            </Button>
            <IconButton label={t("design.moveUp")} size="sm" disabled={partRows.length > 1 || !canMove(sel, sel - 1)} onClick={() => move(sel, sel - 1)}>
              <ArrowUp size={14} />
            </IconButton>
            <IconButton label={t("design.moveDown")} size="sm" disabled={partRows.length > 1 || !canMove(sel, sel + 1)} onClick={() => move(sel, sel + 1)}>
              <ArrowDown size={14} />
            </IconButton>
          </>
        )}
        {part && (
          <>
            <span className="mx-1 h-4 w-px bg-line" />
            <Button size="sm" variant="ghost" icon={<Copy size={14} />} title={`${MOD}+C`} disabled={!partRows.length} onClick={() => copyRows(part)}>
              {copyLabel}
            </Button>
            <Button size="sm" variant="ghost" icon={<ClipboardPaste size={14} />} title={`${MOD}+V`} onClick={() => void pasteRows()}>
              {t("design.paste")}
            </Button>
          </>
        )}
      </div>

      <datalist id={`${listId}-types`}>
        {info?.types.map((ty) => <option key={ty} value={ty} />)}
      </datalist>
      <datalist id={`${listId}-tables`}>
        {tables.map((n) => <option key={n} value={n} />)}
      </datalist>
      {mt && (
        <>
          <datalist id={`${listId}-engines`}>
            {info?.engines.map((x) => <option key={x} value={x} />)}
          </datalist>
          <datalist id={`${listId}-kinds`}>
            {info?.indexKinds.map((x) => <option key={x} value={x} />)}
          </datalist>
        </>
      )}

      {sub === "columns" ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <div className="min-h-0 flex-1 overflow-auto" onContextMenu={openBlankMenu}>
            <table className="w-full border-separate border-spacing-0">
              <thead>
                <tr>
                  <Th className="w-7" />
                  <Th className="min-w-36">{t("design.col.name")}</Th>
                  <Th className="min-w-36">{t("design.col.type")}</Th>
                  {!mt && <Th className="w-20 min-w-20">{t("design.col.length")}</Th>}
                  {!mt && <Th className="w-20 min-w-20">{t("design.col.scale")}</Th>}
                  <Th className="w-16 text-center">{t("design.col.notNull")}</Th>
                  {!mt && <Th className="w-14 text-center">{t("design.col.primaryKey")}</Th>}
                  {!mt && <Th className="w-14 text-center">{t("design.col.autoIncrement")}</Th>}
                  <Th className="min-w-32">{t("design.col.default")}</Th>
                  {caps.comments && <Th className="w-72 min-w-72">{t("design.col.comment")}</Th>}
                </tr>
              </thead>
              <tbody>
                {def.columns.map((c, i) => {
                  const pk = !!c.name && (mt ? sortKey.has(c.name) : def.primaryKey.includes(c.name));
                  const ty = splitType(c.dataType);
                  const sized = !ty.name.includes("(");
                  return (
                    <tr key={i} {...rowProps("columns", i)}>
                      <Td className="text-center text-amber-500">{pk && <Key size={12} className="inline" />}</Td>
                      <Td>
                        <CellInput value={c.name} autoFocus={!table && i === 0 && !!def.name} onFocus={() => (nameStart.current = { row: i, def })} onBlur={() => (nameStart.current = null)} onChange={(e) => setName(i, e.target.value)} />
                      </Td>
                      <Td>
                        <LiveInput
                          mono
                          list={`${listId}-types`}
                          value={mt ? c.dataType : ty.name}
                          onFocus={() => (typeStart.current = { row: i, type: c.dataType })}
                          onCommit={(name) => (mt ? setCol(i, { dataType: name.trim(), notNull: !NULLABLE.test(name.trim()) }) : setType(i, name))}
                        />
                      </Td>
                      {!mt && (
                        <Td>
                          <LiveInput
                            mono
                            value={ty.length}
                            disabled={!sized}
                            onCommit={(v) => {
                              const unit = upperNames(conn.kind) ? UNIT_LENGTH.exec(v) : null;
                              const length = unit ? `${unit[1]} ${unit[2].toUpperCase()}` : v.replace(/\D/g, "");
                              setCol(i, { dataType: joinType(ty.name, length, length ? ty.scale : "") });
                            }}
                          />
                        </Td>
                      )}
                      {!mt && (
                        <Td>
                          <CellInput
                            mono
                            inputMode="numeric"
                            value={ty.scale}
                            disabled={!sized || !ty.length}
                            onChange={(e) => setCol(i, { dataType: joinType(ty.name, ty.length, e.target.value.replace(/\D/g, "")) })}
                          />
                        </Td>
                      )}
                      <Td className="text-center">
                        {mt ? (
                          <Checkbox
                            checked={!NULLABLE.test(c.dataType)}
                            disabled={!c.dataType || NEVER_NULL.test(c.dataType)}
                            onChange={(v) => setCol(i, { dataType: setNullable(c.dataType, !v), notNull: v })}
                          />
                        ) : (
                          <Checkbox checked={c.notNull} onChange={(v) => setCol(i, { notNull: v })} />
                        )}
                      </Td>
                      {!mt && (
                        <Td className="text-center">
                          <Checkbox checked={pk} disabled={!c.name} onChange={() => togglePk(i)} />
                        </Td>
                      )}
                      {!mt && (
                        <Td className="text-center">
                          <Checkbox checked={c.autoIncrement} onChange={(v) => setCol(i, { autoIncrement: v })} />
                        </Td>
                      )}
                      <Td>
                        <CellInput mono value={mt && c.generated ? c.generated.trim() : c.default} disabled={!!c.generated} onChange={(e) => setCol(i, { default: e.target.value })} />
                      </Td>
                      {caps.comments && (
                        <Td>
                          <div className="group relative">
                            <CellInput
                              className="pr-6"
                              value={c.comment}
                              title={c.comment || undefined}
                              onChange={(e) => setCol(i, { comment: e.target.value })}
                              onDoubleClick={(e) => {
                                const el = e.currentTarget;
                                if (el.scrollWidth > el.clientWidth) setCommentEdit({ row: i, value: c.comment });
                              }}
                            />
                            <button
                              type="button"
                              tabIndex={-1}
                              title={t("design.commentEdit", { name: c.name })}
                              aria-label={t("design.commentEdit", { name: c.name })}
                              className="absolute inset-y-1 right-1 flex w-5 items-center justify-center rounded text-muted opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 hover:bg-subtle hover:text-ink"
                              onClick={() => setCommentEdit({ row: i, value: c.comment })}
                            >
                              <Ellipsis size={14} />
                            </button>
                          </div>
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
              {(!!info?.collations.length || !!col.collation) && (
                <Field label={t("obj.collation")}>
                  <Select value={col.collation} options={opt(collations(col.charset || def.charset).map((c) => c.name))} onChange={(collation) => setCol(sel, { collation })} />
                </Field>
              )}
              {caps.onUpdate && (
                <Field label={t("design.onUpdate")}>
                  <Input mono value={col.onUpdate} placeholder="CURRENT_TIMESTAMP" onChange={(e) => setCol(sel, { onUpdate: e.target.value })} />
                </Field>
              )}
              {!!info?.identityOptions && col.autoIncrement && (
                <Field label={t("design.identity")} hint={t("design.identityHint")}>
                  <Input mono value={col.identity} placeholder="1, 1" onChange={(e) => setCol(sel, { identity: e.target.value })} />
                </Field>
              )}
              {mt && (
                <>
                  <Field label={t("design.defaultKind")} hint={t(`design.defaultKind.${defaultKindOf(col)}`)}>
                    <Select<DefaultKind>
                      value={defaultKindOf(col)}
                      options={DEFAULT_KINDS.map((k) => ({ value: k, label: k }))}
                      onChange={(k) => setCol(sel, withDefault(k, col.generated.trim() || col.default))}
                    />
                  </Field>
                  <Field label={t("design.defaultExpr")}>
                    <Input mono value={col.generated ? col.generated.trimStart() : col.default} onChange={(e) => setCol(sel, withDefault(defaultKindOf(col), e.target.value))} />
                  </Field>
                  <Field label="CODEC" hint={t("design.codecHint")}>
                    <Input mono value={col.codec ?? ""} placeholder="ZSTD(3)" onChange={(e) => setCol(sel, { codec: e.target.value })} />
                  </Field>
                  <Field label="TTL" hint={t("design.columnTtlHint")}>
                    <Input mono value={col.ttl ?? ""} placeholder="created_at + INTERVAL 1 MONTH" onChange={(e) => setCol(sel, { ttl: e.target.value })} />
                  </Field>
                </>
              )}
              {!mt && (
                <Field label={t("design.generated")} hint={t("design.generatedHint")}>
                  <Input
                    mono
                    value={col.generated}
                    onChange={(e) => setCol(sel, { generated: e.target.value, ...(col.generated ? {} : { stored: !info?.virtualOnly }) })}
                  />
                </Field>
              )}
              {!mt && !!col.generated && !info?.virtualOnly && (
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
        <div className="min-h-0 flex-1 overflow-auto" onContextMenu={openBlankMenu}>
          <table className="w-full border-separate border-spacing-0">
            <thead>
              <tr>
                <Th className="min-w-44">{t("design.index.name")}</Th>
                <Th className="min-w-56">{t(mt ? "design.index.expr" : "design.index.columns")}</Th>
                <Th className={mt ? "w-56" : "w-32"}>{t("design.index.type")}</Th>
                {mt && <Th className="w-28">GRANULARITY</Th>}
                {!!info?.indexMethods.length && <Th className="w-28">{t("design.index.method")}</Th>}
                <Th className="w-10" />
              </tr>
            </thead>
            <tbody>
              {def.indexes.map((x, i) => (
                <tr key={i} {...rowProps("indexes", i)}>
                  <Td>
                    <div className="flex items-center gap-1">
                      <CellInput value={x.name} placeholder={x.constraint ? t("obj.default") : undefined} onChange={(e) => setIndex(i, { name: e.target.value })} />
                      {x.constraint && <Tag>{t("design.index.constraint")}</Tag>}
                    </div>
                  </Td>
                  {mt ? (
                    <>
                      <Td>
                        <CellInput
                          mono
                          value={x.columns.map((p) => p.expr || p.column).join(", ")}
                          placeholder="lower(name)"
                          onChange={(e) => setIndex(i, { columns: e.target.value ? [{ column: "", expr: e.target.value, length: null, desc: false }] : [] })}
                        />
                      </Td>
                      <Td>
                        <CellInput mono list={`${listId}-kinds`} value={x.kind} onChange={(e) => setIndex(i, { kind: e.target.value })} />
                      </Td>
                      <Td>
                        <CellInput
                          mono
                          inputMode="numeric"
                          value={x.granularity ?? ""}
                          placeholder="1"
                          onChange={(e) => {
                            const v = e.target.value.replace(/\D/g, "");
                            setIndex(i, { granularity: v ? Number(v) : null });
                          }}
                        />
                      </Td>
                    </>
                  ) : (
                    <>
                      <Td>
                        <PartsPicker
                          className={cellPicker}
                          parts={x.columns}
                          columns={columnNames}
                          order
                          format={formatParts}
                          parse={parseParts}
                          placeholder={t("design.index.columnsHint")}
                          onChange={(columns) => setIndex(i, { columns })}
                        />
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
                    </>
                  )}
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
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => deleteRows("indexes", [i])}>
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
        <div className="min-h-0 flex-1 overflow-auto" onContextMenu={openBlankMenu}>
          <table className="w-full border-separate border-spacing-0">
            <thead>
              <tr>
                <Th className="min-w-40">{t("design.fk.name")}</Th>
                <Th className="min-w-36">{t("design.fk.columns")}</Th>
                <Th className="min-w-36">{t("design.fk.refTable")}</Th>
                <Th className="min-w-36">{t("design.fk.refColumns")}</Th>
                {!info?.fkDeleteOnly && <Th className="w-32">{t("design.fk.onUpdate")}</Th>}
                <Th className="w-32">{t("design.fk.onDelete")}</Th>
                <Th className="w-10" />
              </tr>
            </thead>
            <tbody>
              {def.foreignKeys.map((x, i) => (
                <tr key={i} {...rowProps("foreignKeys", i)}>
                  <Td>
                    <CellInput value={x.name} placeholder={t("obj.default")} onChange={(e) => setFk(i, { name: e.target.value })} />
                  </Td>
                  <Td>
                    <PartsPicker
                      className={cellPicker}
                      parts={x.columns.map(columnPart)}
                      columns={columnNames}
                      format={formatList}
                      parse={parseListParts}
                      placeholder="a, b"
                      onChange={(ps) => setFk(i, { columns: ps.map((p) => p.column) })}
                    />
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
                    <PartsPicker
                      key={`${x.refSchema}.${x.refTable}`}
                      className={cellPicker}
                      parts={x.refColumns.map(columnPart)}
                      columns={x.refTable.trim() ? () => refColumns(x) : []}
                      format={formatList}
                      parse={parseListParts}
                      placeholder="id"
                      emptyText={x.refTable.trim() ? undefined : t("design.parts.noRefTable")}
                      onChange={(ps) => setFk(i, { refColumns: ps.map((p) => p.column) })}
                    />
                  </Td>
                  {(info?.fkDeleteOnly ? (["onDelete"] as const) : (["onUpdate", "onDelete"] as const)).map((k) => (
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
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => deleteRows("foreignKeys", [i])}>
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
        <div className="min-h-0 flex-1 overflow-auto" onContextMenu={openBlankMenu}>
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
                <tr key={i} {...rowProps("checks", i)}>
                  <Td>
                    <CellInput value={x.name} placeholder={t("obj.default")} onChange={(e) => setCheck(i, { name: e.target.value })} />
                  </Td>
                  <Td>
                    <CellInput mono value={x.expr} placeholder="price > 0" onChange={(e) => setCheck(i, { expr: e.target.value })} />
                  </Td>
                  <Td className="text-center">
                    <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => deleteRows("checks", [i])}>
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
            {mt && (
              <>
                {fixed && <p className="col-span-2 text-xs text-muted">{t("design.mt.fixed")}</p>}
                <Field label={t("design.engine")} hint={t("design.mt.engineHint")} className="col-span-2">
                  <Input mono list={`${listId}-engines`} value={def.engine} placeholder="MergeTree" disabled={fixed} onChange={(e) => setTable({ engine: e.target.value })} />
                </Field>
                <Field label="ORDER BY" hint={t("design.mt.orderByHint")} className="col-span-2">
                  <Input mono value={tree.orderBy} placeholder="(user_id, created_at)" disabled={fixed || (!treeEngine && !tree.orderBy)} onChange={(e) => setTree({ orderBy: e.target.value })} />
                </Field>
                <Field label="PARTITION BY" hint={t("design.mt.partitionByHint")}>
                  <Input
                    mono
                    value={def.partitionBy ?? ""}
                    placeholder="toYYYYMM(created_at)"
                    disabled={fixed || (!treeEngine && !def.partitionBy)}
                    onChange={(e) => setTable({ partitionBy: e.target.value })}
                  />
                </Field>
                <Field label="PRIMARY KEY" hint={t("design.mt.primaryKeyHint")}>
                  <Input mono value={tree.primaryKey} disabled={fixed || (!treeEngine && !tree.primaryKey)} onChange={(e) => setTree({ primaryKey: e.target.value })} />
                </Field>
                <Field label="SAMPLE BY" hint={t("design.mt.sampleByHint")}>
                  <Input mono value={tree.sampleBy} placeholder="intHash32(user_id)" disabled={fixed || (!treeEngine && !tree.sampleBy)} onChange={(e) => setTree({ sampleBy: e.target.value })} />
                </Field>
                <Field label="TTL" hint={t("design.mt.ttlHint")}>
                  <Input mono value={tree.ttl} placeholder="created_at + INTERVAL 90 DAY" disabled={!treeEngine && !tree.ttl} onChange={(e) => setTree({ ttl: e.target.value })} />
                </Field>
                <Field label="SETTINGS" hint={t("design.mt.settingsHint")} className="col-span-2">
                  <Input mono value={tree.settings} placeholder="index_granularity = 8192" onChange={(e) => setTree({ settings: e.target.value })} />
                </Field>
                {(treeEngine || tree.projections.length > 0) && (
                  <div className="col-span-2 flex flex-col gap-1.5">
                    <div className="flex items-center justify-between">
                      <span className="text-xs font-medium text-muted">{t("design.mt.projections")}</span>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={<Plus size={14} />}
                        onClick={() => setTree({ projections: [...tree.projections, { name: `prj_${tree.projections.length + 1}`, expr: "" }] })}
                      >
                        {t("design.add")}
                      </Button>
                    </div>
                    {tree.projections.map((p, i) => (
                      <div key={i} className="flex items-center gap-2">
                        <Input className="w-40 shrink-0" value={p.name} onChange={(e) => setProjection(i, { name: e.target.value })} />
                        <Input
                          mono
                          className="min-w-0 flex-1"
                          value={p.expr}
                          placeholder="SELECT user_id, count() GROUP BY user_id"
                          onChange={(e) => setProjection(i, { expr: e.target.value })}
                        />
                        <IconButton label={t("design.delete")} size="sm" tone="danger" onClick={() => setTree({ projections: tree.projections.filter((_, j) => j !== i) })}>
                          <Trash2 size={13} />
                        </IconButton>
                      </div>
                    ))}
                    <p className="text-xs text-muted">{t("design.mt.projectionsHint")}</p>
                  </div>
                )}
              </>
            )}
            {!mt && caps.tableOptions && (
              <Field label={t("design.engine")}>
                <Select value={def.engine} options={opt(info?.engines ?? [])} onChange={(engine) => setTable({ engine })} />
              </Field>
            )}
            {!mt && caps.tableOptions && (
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
      <Dialog
        open={!!commentEdit}
        onClose={() => setCommentEdit(null)}
        title={t("design.commentEdit", { name: (commentEdit && def.columns[commentEdit.row]?.name) || "" })}
        width="max-w-lg"
        footer={
          <>
            <Button onClick={() => setCommentEdit(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" title={`${MOD}+Enter`} onClick={applyComment}>
              {t("common.confirm")}
            </Button>
          </>
        }
      >
        <div
          onKeyDown={(e) => {
            if (e.key === "Escape") return;
            e.stopPropagation();
            if (eventKey(e) === "Mod-Enter") {
              e.preventDefault();
              applyComment();
            }
          }}
        >
          <TextArea
            autoFocus
            rows={8}
            className="w-full font-sans!"
            value={commentEdit?.value ?? ""}
            onChange={(e) => setCommentEdit((s) => s && { ...s, value: e.target.value })}
          />
        </div>
      </Dialog>
      {part && <ContextMenu at={menu} onClose={() => setMenu(null)} items={menu ? menuItems(part, menu.onRow) : []} />}
    </div>
  );
}
