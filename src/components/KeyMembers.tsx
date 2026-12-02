import { Check, FileCode2, Loader2, Pencil, Plus, Search, Trash2, Undo2 } from "lucide-react";
import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { blobBytes, blobLabel, blobTruncated, bytesLabel, isBinary, labelToBytes, showBytes, type Bytes, type KvBlob, type ValueFormat } from "../lib/kv";
import { useToast } from "../lib/store";
import type { Cell, Column } from "../lib/types";
import KvDecode from "./KvDecode";
import { textareaClass } from "./KvDialogs";
import ResultGrid, { type CellMark, type RowMark } from "./ResultGrid";
import { Button, cx, Dialog, Field, Input, Segmented, type MenuItem } from "./ui";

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
}

/** 成员和值单元格的显示格式。 */
export const CellFormat = createContext<ValueFormat>("text");

/** 值按格式显示的文本；只读取了开头部分时末尾加省略号。 */
export function blobText(v: KvBlob, fmt: ValueFormat): string {
  const s = fmt === "text" || fmt === "json" ? blobLabel(v) : showBytes(blobBytes(v), fmt);
  return blobTruncated(v) ? s + "…" : s;
}

function cellOf(c: MemberCell, fmt: ValueFormat): Cell {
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
    <Segmented
      className="h-7"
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

  useEffect(() => {
    const full = req.value?.full;
    if (!full) return;
    full()
      .then((b) => {
        setValue(bytesLabel(b));
        setBinary(isBinary(b));
      })
      .catch((e) => {
        toast.error(e);
        onClose();
      })
      .finally(() => setLoading(false));
  }, []);

  const scoreOk = req.score === undefined || (score.trim() !== "" && !Number.isNaN(Number(score.trim())));
  const ok = !loading && scoreOk && (!req.field?.editable || field !== "");
  const submit = () => {
    if (!ok) return;
    req.onOk({
      field: req.field ? textToBytes(field, req.field.binary) : "",
      value: req.value ? textToBytes(value, binary) : "",
      score: score.trim(),
      head,
    });
    onClose();
  };
  const formatJson = () => {
    try {
      setValue(JSON.stringify(JSON.parse(value), null, 2));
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
