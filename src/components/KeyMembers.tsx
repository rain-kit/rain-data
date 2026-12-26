import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { ArrowDown, ArrowUp, ArrowUpDown, Check, Copy, FileCode2, Loader2, Pencil, Plus, Search, Trash2, Undo2 } from "lucide-react";
import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { reformatJson, keepEol } from "../lib/format";
import { blobBytes, blobLabel, blobTruncated, bytesLabel, isBinary, labelToBytes, showBytes, type Bytes, type KvBlob, type ValueFormat, isScore } from "../lib/kv";
import { useToast } from "../lib/store";
import type { Column } from "../lib/types";
import KvDecode from "./KvDecode";
import { textareaClass } from "./KvDialogs";
import ResultGrid, { type CellMark, type RowMark } from "./ResultGrid";
import { Button, ContextMenu, cx, Dialog, Field, IconButton, Input, Segmented, Select, type MenuItem } from "./ui";

/** 暂存修改的状态：新增、修改、删除。 */
export type RowState = "new" | "edit" | "del" | undefined;

/**
 * 成员表格的一个单元格：bytes、blob 按显示格式转换，plain 总按文本（如 hash 的字段名），
 * fields 是 stream 条目的字段（field=value 依次排开，值按显示格式），字符串原样显示。
 */
export type MemberCell = { bytes: Bytes } | { blob: KvBlob } | { plain: Bytes } | { fields: { field: Bytes; value: KvBlob }[] } | string;

export interface MemberRow {
  id: string;
  cells: MemberCell[];
  state?: RowState;
  onEdit?: () => void;
  /** 删除，或撤销这一行的暂存修改。 */
  onDelete?: () => void;
  onUndo?: () => void;
  /** 复制最后一列（值）的完整内容；没有时复制显示的文本。 */
  copy?: (fmt: ValueFormat) => Promise<string>;
}

/** 成员和值单元格的显示格式。 */
export const CellFormat = createContext<ValueFormat>("text");

/** 值按格式显示的文本；只读取了开头部分时末尾加省略号。 */
export function blobText(v: KvBlob, fmt: ValueFormat): string {
  const s = fmt === "text" || fmt === "json" ? blobLabel(v) : showBytes(blobBytes(v), fmt);
  return blobTruncated(v) ? s + "…" : s;
}

function cellOf(c: MemberCell, fmt: ValueFormat): string {
  if (typeof c === "string") return c;
  if ("bytes" in c) return showBytes(c.bytes, fmt);
  if ("blob" in c) return blobText(c.blob, fmt);
  if ("fields" in c) return c.fields.map((f) => `${bytesLabel(f.field)}=${blobText(f.value, fmt)}`).join("  ");
  return bytesLabel(c.plain);
}

/** 选择成员的显示格式。 */
export function CellFormatSwitch({ value, onChange }: { value: ValueFormat; onChange: (v: ValueFormat) => void }) {
  const { t } = useI18n();
  return (
    <Select<ValueFormat>
      size="sm"
      className="w-24 shrink-0"
      value={value === "json" ? "text" : value}
      options={[
        { value: "text", label: t("kv.string.text") },
        { value: "hex", label: t("kv.string.hex") },
        { value: "base64", label: "Base64" },
      ]}
      onChange={onChange}
    />
  );
}

/**
 * 成员列表：用结果表格显示，复制、复制为 CSV / JSON、隐藏列等与 SQL 结果一致。
 * 行按暂存状态着色；双击编辑，右键菜单里编辑、删除或撤销这一行的修改。
 */
export function MemberTable({
  columns,
  rows,
  ro,
  footer,
  empty,
  onActivate,
}: {
  columns: { label: string; numeric?: boolean }[];
  rows: MemberRow[];
  ro: boolean;
  footer?: ReactNode;
  empty?: string;
  /** 双击或按 Enter 时调用，代替编辑这一行。 */
  onActivate?: (row: MemberRow) => void;
}) {
  const { t } = useI18n();
  const fmt = useContext(CellFormat);
  const sig = columns.map((c) => `${c.label}\u0001${c.numeric ? 1 : 0}`).join("\u0002");
  const cols = useMemo<Column[]>(() => columns.map((c) => ({ name: c.label, typeName: "", numeric: !!c.numeric })), [sig]);
  const cells = useMemo(() => rows.map((r) => r.cells.map((c) => cellOf(c, fmt))), [rows, fmt]);
  const rowMark = (r: number): RowMark => (rows[r]?.state === "new" ? "new" : rows[r]?.state === "del" ? "deleted" : undefined);
  const cellMark = (r: number): CellMark => (rows[r]?.state === "edit" ? "edited" : undefined);
  const menu = (r: number): MenuItem[] => {
    const row = rows[r];
    if (ro || !row) return [];
    const items: MenuItem[] = [];
    if (row.state !== "del" && row.onEdit) items.push({ label: t("common.edit"), icon: <Pencil size={14} />, onClick: row.onEdit });
    if (row.state && row.onUndo) items.push({ label: t("kv.stage.undo"), icon: <Undo2 size={14} />, onClick: row.onUndo });
    else if (!row.state && row.onDelete) items.push({ label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, onClick: row.onDelete });
    if (items.length) items[0] = { ...items[0], divider: true };
    return items;
  };
  const activate = (r: number) => {
    const row = rows[r];
    if (!row) return;
    if (onActivate) onActivate(row);
    else if (row.state !== "del") row.onEdit?.();
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {rows.length === 0 ? (
        <div className="min-h-0 flex-1 px-3 py-8 text-center text-xs text-muted">{empty ?? t("kv.noMembers")}</div>
      ) : (
        <ResultGrid columns={cols} rows={cells} rowMark={rowMark} cellMark={cellMark} cellMenu={menu} onActivate={ro && !onActivate ? undefined : activate} />
      )}
      {footer && <div className="shrink-0 border-t border-line">{footer}</div>}
    </div>
  );
}

/** 成员列表的行高和表头高度（像素），按它只渲染可见的行。 */
const ROW_H = 32;
const HEAD_H = 32;
const OVERSCAN = 10;

export interface ListColumn {
  label: string;
  /** 占剩余宽度的比例，默认 1；设置了 width 时用固定宽度。 */
  weight?: number;
  width?: string;
  /** 右对齐，按数值排序。 */
  numeric?: boolean;
}

/**
 * 带边框的成员列表：序号、各列和每行的复制、编辑、删除按钮，点表头按已加载的部分排序（新增的行总在最前）。
 * 行按暂存状态着色；双击或按 Enter 编辑，Delete 删除或撤销，右键菜单里复制各列。
 */
export function MemberList({
  columns,
  rows,
  ro,
  footer,
  empty,
  index = true,
  actions = true,
  copyCol,
  selected: picked,
  onSelect,
  onActivate,
}: {
  columns: ListColumn[];
  rows: MemberRow[];
  ro: boolean;
  footer?: ReactNode;
  empty?: string;
  /** 显示序号列。 */
  index?: boolean;
  /** 显示每行的操作按钮。 */
  actions?: boolean;
  /** 复制按钮复制的列，row.copy 也对应这一列；默认最后一列。 */
  copyCol?: number;
  /** 传了 onSelect 时由外面决定选中哪一行。 */
  selected?: string | null;
  onSelect?: (row: MemberRow) => void;
  /** 双击或按 Enter 时调用，代替编辑这一行。 */
  onActivate?: (row: MemberRow) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const fmt = useContext(CellFormat);
  const [sort, setSort] = useState<{ col: number; desc: boolean } | null>(null);
  const [own, setOwn] = useState<string | null>(null);
  const selected = onSelect ? (picked ?? null) : own;
  const pick = (row: MemberRow) => (onSelect ? onSelect(row) : setOwn(row.id));
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; row: MemberRow } | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 0 });
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const update = () => setView((v) => (v.top === el.scrollTop && v.height === el.clientHeight ? v : { top: el.scrollTop, height: el.clientHeight }));
    update();
    const obs = new ResizeObserver(update);
    obs.observe(el);
    el.addEventListener("scroll", update, { passive: true });
    return () => {
      obs.disconnect();
      el.removeEventListener("scroll", update);
    };
  }, []);

  const texts = useMemo(() => new Map(rows.map((r) => [r.id, r.cells.map((c) => cellOf(c, fmt))])), [rows, fmt]);
  const shown = useMemo(() => {
    if (!sort) return rows;
    const key = (r: MemberRow) => texts.get(r.id)![sort.col] ?? "";
    const num = columns[sort.col]?.numeric;
    const cmp = (a: string, b: string) => {
      if (num) {
        const x = Number(a);
        const y = Number(b);
        if (!Number.isNaN(x) && !Number.isNaN(y)) return x - y;
      }
      return a.localeCompare(b, undefined, { numeric: true });
    };
    const rest = rows.filter((r) => r.state !== "new").sort((a, b) => cmp(key(a), key(b)) * (sort.desc ? -1 : 1));
    return [...rows.filter((r) => r.state === "new"), ...rest];
  }, [rows, texts, sort]);
  const fresh = shown.findIndex((r) => r.state !== "new");
  const added = fresh < 0 ? shown.length : fresh;

  const last = columns.length - 1;
  const main = copyCol ?? last;
  const template = [
    index && "3.25rem",
    ...columns.map((c) => c.width ?? `minmax(0,${c.weight ?? 1}fr)`),
    actions && (ro ? "4rem" : "6.25rem"),
  ]
    .filter(Boolean)
    .join(" ");
  const first = Math.max(0, Math.floor((view.top - HEAD_H) / ROW_H) - OVERSCAN);
  const end = Math.min(shown.length, Math.ceil((view.top + (view.height || 1000)) / ROW_H) + OVERSCAN);

  const toggleSort = (col: number) => setSort((s) => (s?.col !== col ? { col, desc: false } : s.desc ? null : { col, desc: true }));
  const copy = async (row: MemberRow, col: number) => {
    try {
      const text = col === main && row.copy ? await row.copy(fmt) : (texts.get(row.id)?.[col] ?? "");
      await writeText(text);
      toast.success(t("common.copied"));
    } catch (e) {
      toast.error(e);
    }
  };
  const edit = (row: MemberRow) => {
    if (onActivate) onActivate(row);
    else if (!ro && row.state !== "del") row.onEdit?.();
  };
  const remove = (row: MemberRow) => {
    if (ro) return;
    if (row.state) row.onUndo?.();
    else row.onDelete?.();
  };
  const menuItems = (row: MemberRow): MenuItem[] => {
    const items: MenuItem[] = columns.map((c, j) => ({ label: t("kv.members.copyCol", { col: c.label }), icon: <Copy size={14} />, onClick: () => copy(row, j) }));
    if (ro) return items;
    if (row.state !== "del" && row.onEdit) items.push({ label: t("common.edit"), icon: <Pencil size={14} />, divider: true, onClick: row.onEdit });
    if (row.state && row.onUndo) items.push({ label: t("kv.stage.undo"), icon: <Undo2 size={14} />, onClick: row.onUndo });
    else if (!row.state && row.onDelete) items.push({ label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, onClick: row.onDelete });
    return items;
  };

  const move = (step: number) => {
    const i = Math.max(0, Math.min(shown.length - 1, shown.findIndex((r) => r.id === selected) + step));
    const row = shown[i];
    const el = box.current;
    if (!row || !el) return;
    pick(row);
    const top = HEAD_H + i * ROW_H;
    if (top - HEAD_H < el.scrollTop) el.scrollTop = top - HEAD_H;
    else if (top + ROW_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_H - el.clientHeight;
  };
  const onKey = (e: React.KeyboardEvent) => {
    const row = shown.find((r) => r.id === selected);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      move(e.key === "ArrowDown" ? 1 : -1);
    } else if (e.key === "Enter" && row) edit(row);
    else if (e.key === "Delete" && row) remove(row);
  };

  const cellCls = "flex h-full min-w-0 items-center border-l border-line px-2.5 first:border-l-0";
  return (
    <div className="flex min-h-0 flex-1 flex-col p-3">
      <div
        ref={box}
        tabIndex={0}
        className="min-h-0 overflow-auto rounded-lg border border-line bg-surface outline-none focus-visible:border-accent/60"
        onKeyDown={onKey}
      >
        <div
          className="sticky top-0 z-10 grid border-b border-line bg-subtle text-xs font-medium text-muted"
          style={{ gridTemplateColumns: template, height: HEAD_H }}
        >
          {index && <span className={cellCls}>#</span>}
          {columns.map((c, j) => {
            const Icon = sort?.col !== j ? ArrowUpDown : sort.desc ? ArrowDown : ArrowUp;
            return (
              <button
                key={j}
                type="button"
                className={cx(cellCls, "group/sort gap-1 hover:text-ink", c.numeric && "flex-row-reverse")}
                onClick={() => toggleSort(j)}
              >
                <span className="truncate">{c.label}</span>
                <Icon size={12} className={cx("shrink-0", sort?.col === j ? "text-accent" : "opacity-0 group-hover/sort:opacity-100")} />
              </button>
            );
          })}
          {actions && <span className={cx(cellCls, "justify-center")}>{t("kv.members.actions")}</span>}
        </div>
        {shown.length === 0 ? (
          <div className="px-3 py-8 text-center text-xs text-muted">{empty ?? t("kv.noMembers")}</div>
        ) : (
          <div style={{ height: shown.length * ROW_H, position: "relative" }}>
            {shown.slice(first, end).map((row, k) => {
              const i = first + k;
              const cells = texts.get(row.id) ?? [];
              const sel = selected === row.id;
              return (
                <div
                  key={row.id}
                  className={cx(
                    "absolute inset-x-0 grid text-[13px]",
                    i < shown.length - 1 && "border-b border-line",
                    sel
                      ? "bg-accent/10"
                      : row.state === "new"
                        ? "bg-emerald-500/10"
                        : row.state === "del"
                          ? "bg-red-500/10"
                          : cx(i % 2 === 1 && "bg-subtle/40", "hover:bg-subtle"),
                  )}
                  style={{ gridTemplateColumns: template, top: i * ROW_H, height: ROW_H }}
                  onMouseDown={() => pick(row)}
                  onDoubleClick={() => edit(row)}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    pick(row);
                    setMenu({ at: { x: e.clientX, y: e.clientY }, row });
                  }}
                >
                  {index && (
                    <span className={cx(cellCls, "text-xs tabular-nums", row.state === "new" ? "font-medium text-emerald-600 dark:text-emerald-400" : "text-muted")}>
                      {row.state === "new" ? "+" : i - added + 1}
                    </span>
                  )}
                  {cells.map((text, j) => (
                    <span
                      key={j}
                      title={text}
                      className={cx(
                        cellCls,
                        "font-mono text-[12.5px]",
                        columns[j]?.numeric && "justify-end tabular-nums",
                        row.state === "del" && "text-muted line-through",
                        row.state === "edit" && j === last && "bg-amber-400/20",
                      )}
                    >
                      <span className="truncate">{text === "" ? <span className="text-muted/60">""</span> : text}</span>
                    </span>
                  ))}
                  {actions && (
                    <span className={cx(cellCls, "justify-center gap-0.5 px-1")} onDoubleClick={(e) => e.stopPropagation()}>
                      <IconButton label={t("kv.members.copyCol", { col: columns[main].label })} size="sm" onClick={() => copy(row, main)}>
                        <Copy size={13} />
                      </IconButton>
                      {!ro && row.onEdit && (
                        <IconButton label={t("common.edit")} size="sm" disabled={row.state === "del"} onClick={() => edit(row)}>
                          <Pencil size={13} />
                        </IconButton>
                      )}
                      {!ro &&
                        (row.state ? (
                          <IconButton label={t("kv.stage.undo")} size="sm" onClick={() => row.onUndo?.()}>
                            <Undo2 size={13} />
                          </IconButton>
                        ) : (
                          row.onDelete && (
                            <IconButton label={t("common.delete")} size="sm" tone="danger" onClick={() => row.onDelete?.()}>
                              <Trash2 size={13} />
                            </IconButton>
                          )
                        ))}
                    </span>
                  )}
                </div>
              );
            })}
          </div>
        )}
        {footer && <div className="border-t border-line">{footer}</div>}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu ? menuItems(menu.row) : []} onClose={() => setMenu(null)} />
    </div>
  );
}

/** 列表末尾的“加载更多”。 */
export function LoadMore({ loading, done, count, onMore }: { loading: boolean; done: boolean; count: number; onMore: () => void }) {
  const { t } = useI18n();
  return (
    <div className="flex items-center gap-3 px-3 py-2 text-xs text-muted">
      {loading && <Loader2 size={12} className="animate-spin" />}
      <span>{done ? t("kv.members.total", { count }) : t("kv.members.loaded", { count })}</span>
      {!done && !loading && (
        <button type="button" className="text-accent hover:underline" onClick={onMore}>
          {t("kv.scan.more")}
        </button>
      )}
    </div>
  );
}

/** 搜索框：回车时应用。 */
export function SearchBox({ value, onApply, placeholder }: { value: string; onApply: (v: string) => void; placeholder: string }) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  return (
    <div className="w-56">
      <Input
        className="h-7 text-xs"
        mono
        value={text}
        placeholder={placeholder}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => e.key === "Enter" && onApply(text.trim())}
        onBlur={() => text.trim() !== value && onApply(text.trim())}
        suffix={<Search size={12} className="mr-1.5 text-muted" />}
      />
    </div>
  );
}

/** 成员视图上方的工具栏：左边是搜索、分页等，右边是新增和提交、撤销暂存的修改。 */
export function StageBar({
  children,
  ro,
  changes,
  busy,
  onAdd,
  onCommit,
  onRevert,
  onPreview,
}: {
  children?: ReactNode;
  ro: boolean;
  changes: number;
  busy: boolean;
  onAdd?: () => void;
  onCommit: () => void;
  onRevert: () => void;
  /** 预览提交时会执行的命令。 */
  onPreview?: () => void;
}) {
  const { t } = useI18n();
  return (
    <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3">
      {children}
      <div className="ml-auto flex items-center gap-2">
        {onAdd && (
          <Button size="sm" icon={<Plus size={13} />} disabled={ro || busy} onClick={onAdd}>
            {t("kv.stage.add")}
          </Button>
        )}
        {onPreview && (
          <Button size="sm" icon={<FileCode2 size={13} />} disabled={!changes || busy} onClick={onPreview}>
            {t("kv.stage.preview")}
          </Button>
        )}
        <Button size="sm" icon={<Undo2 size={13} />} disabled={!changes || busy} onClick={onRevert}>
          {t("kv.stage.revert")}
        </Button>
        <Button size="sm" variant="primary" icon={busy ? <Loader2 size={13} className="animate-spin" /> : <Check size={13} />} disabled={ro || !changes || busy} onClick={onCommit}>
          {changes ? t("kv.stage.commitN", { n: changes }) : t("kv.stage.commit")}
        </Button>
      </div>
    </div>
  );
}

/** 输入框里的文本换回字节：原来不是 UTF-8 时按 \xHH 转义解析。 */
export const textToBytes = (text: string, binary: boolean): Bytes => (binary ? labelToBytes(text) : text);

export interface EditReq {
  title: string;
  /** hash 的字段；editable 为 false 时只显示。 */
  field?: { text: string; editable: boolean; binary: boolean };
  /** 成员或值；full 在只读取了开头部分时读取完整内容。 */
  value?: { label: string; text: string; binary: boolean; editable?: boolean; full?: () => Promise<Bytes> };
  score?: string;
  /** list 新增时选择加在开头还是末尾。 */
  head?: boolean;
  onOk: (r: { field: Bytes; value: Bytes; score: string; head: boolean }) => void;
}

/** 编辑一个成员：字段、值、分数。值可以按 JSON 格式化。 */
export function EditDialog({ req, onClose }: { req: EditReq | null; onClose: () => void }) {
  if (!req) return null;
  return <EditForm req={req} onClose={onClose} />;
}

function EditForm({ req, onClose }: { req: EditReq; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [field, setField] = useState(req.field?.text ?? "");
  const [value, setValue] = useState(req.value?.text ?? "");
  const [binary, setBinary] = useState(req.value?.binary ?? false);
  const [score, setScore] = useState(req.score ?? "");
  const [head, setHead] = useState(req.head ?? false);
  const [loading, setLoading] = useState(!!req.value?.full);
  const [decoding, setDecoding] = useState(false);
  const original = useRef(req.value?.text ?? "");

  useEffect(() => {
    const full = req.value?.full;
    if (!full) return;
    full()
      .then((b) => {
        original.current = bytesLabel(b);
        setValue(original.current);
        setBinary(isBinary(b));
      })
      .catch((e) => {
        toast.error(e);
        onClose();
      })
      .finally(() => setLoading(false));
  }, []);

  const scoreOk = req.score === undefined || isScore(score);
  const ok = !loading && scoreOk && (!req.field?.editable || field !== "");
  const submit = () => {
    if (!ok) return;
    req.onOk({
      field: req.field ? textToBytes(field, req.field.binary) : "",
      value: req.value ? textToBytes(keepEol(original.current, value), binary) : "",
      score: score.trim(),
      head,
    });
    onClose();
  };
  const formatJson = () => {
    try {
      setValue(reformatJson(value));
    } catch {
      toast.error(t("kv.notJson"));
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      title={req.title}
      width="max-w-2xl"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={!ok} onClick={submit}>
            {t("common.confirm")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 pb-1">
        {req.head !== undefined && (
          <Segmented
            className="self-start"
            value={head ? "head" : "tail"}
            options={[
              { value: "tail", label: t("kv.list.tail") },
              { value: "head", label: t("kv.list.head") },
            ]}
            onChange={(v) => setHead(v === "head")}
          />
        )}
        {req.field && (
          <Field label={t("kv.field")}>
            <Input mono autoFocus={req.field.editable} disabled={!req.field.editable} value={field} onChange={(e) => setField(e.target.value)} />
          </Field>
        )}
        {req.score !== undefined && (
          <Field label={t("kv.score")}>
            <Input mono value={score} invalid={!scoreOk} onChange={(e) => setScore(e.target.value)} />
          </Field>
        )}
        {req.value && (
          <Field
            label={req.value.label}
            hint={binary ? t("kv.binaryHint") : undefined}
            extra={
              <div className="flex items-center gap-3">
                <button type="button" className="text-xs text-accent hover:underline disabled:opacity-50" disabled={loading} onClick={() => setDecoding((d) => !d)}>
                  {decoding ? t("kv.decode.hide") : t("kv.decode.title")}
                </button>
                <button type="button" className="text-xs text-accent hover:underline disabled:opacity-50" disabled={loading} onClick={formatJson}>
                  {t("kv.formatJson")}
                </button>
              </div>
            }
          >
            <div className="relative">
              <textarea
                className={cx(textareaClass, "h-64")}
                spellCheck={false}
                autoFocus={!req.field?.editable}
                disabled={loading || req.value.editable === false}
                value={value}
                onChange={(e) => setValue(e.target.value)}
              />
              {loading && <Loader2 size={16} className="absolute top-3 right-3 animate-spin text-muted" />}
            </div>
            {decoding && (
              <div className="mt-2 flex h-64 flex-col rounded border border-line">
                <KvDecode source={`${binary}\n${value}`} load={() => Promise.resolve(textToBytes(value, binary))} />
              </div>
            )}
          </Field>
        )}
      </div>
    </Dialog>
  );
}
