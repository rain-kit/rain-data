import { ArrowDown, ArrowUp, ChevronDown, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import type { IndexPart } from "../lib/types";
import { cx, IconButton, Input, Menu } from "./ui";

/** 可选的列：直接给出，或打开时读取（外键引用的表）。 */
export type PartColumns = string[] | (() => Promise<string[]>);

interface Props {
  parts: IndexPart[];
  columns: PartColumns;
  /** 显示升序、降序。 */
  order?: boolean;
  /** 选中的列和直接输入的文字之间互相转换。 */
  format: (parts: IndexPart[]) => string;
  parse: (text: string) => IndexPart[];
  placeholder?: string;
  /** 没有可选的列时的说明。 */
  emptyText?: string;
  onChange: (parts: IndexPart[]) => void;
}

export const columnPart = (column: string): IndexPart => ({ column, expr: "", length: null, desc: false });

const partLabel = (p: IndexPart) => (p.expr ? `(${p.expr})` : p.column + (p.length ? `(${p.length})` : ""));

function PartsEditor({ parts, columns, order, format, parse, placeholder, emptyText, onChange }: Props) {
  const { t } = useI18n();
  const [list, setList] = useState<string[] | null>(Array.isArray(columns) ? columns : null);
  const [error, setError] = useState("");
  const [q, setQ] = useState("");
  const formatted = format(parts);
  const [text, setText] = useState(formatted);

  useEffect(() => {
    if (typeof columns !== "function") return;
    columns().then(setList, (e) => {
      setList([]);
      setError(errorMessage(e));
    });
  }, []);
  useEffect(() => setText(formatted), [formatted]);

  const needle = q.trim().toLowerCase();
  const rest = (list ?? []).filter((c) => !parts.some((p) => !p.expr && p.column === c) && c.toLowerCase().includes(needle));
  const set = (i: number, patch: Partial<IndexPart>) => onChange(parts.map((p, j) => (j === i ? { ...p, ...patch } : p)));
  const move = (i: number, j: number) => {
    const next = [...parts];
    [next[i], next[j]] = [next[j], next[i]];
    onChange(next);
  };
  const commitText = () => text !== formatted && onChange(parse(text));
  // 点击外面关闭时输入框来不及失去焦点，关闭前写入；按 Esc 关闭时不写入。
  const pending = useRef(commitText);
  pending.current = commitText;
  const cancelled = useRef(false);
  useEffect(
    () => () => {
      if (!cancelled.current) pending.current();
    },
    [],
  );

  return (
    <div className="flex flex-col gap-1.5 p-1.5 text-xs" onMouseDown={(e) => e.stopPropagation()} onContextMenu={(e) => e.stopPropagation()}>
      {(list?.length ?? 0) > 8 && <Input value={q} placeholder={t("design.parts.search")} onChange={(e) => setQ(e.target.value)} />}
      <div className="max-h-72 overflow-y-auto">
        {parts.map((p, i) => (
          <div key={i} className="flex items-center gap-2 rounded px-1.5 py-0.5 hover:bg-subtle">
            <input type="checkbox" className="size-3.5 shrink-0 accent-accent" checked onChange={() => onChange(parts.filter((_, j) => j !== i))} />
            <span className="w-4 shrink-0 text-right text-muted tabular-nums">{i + 1}</span>
            <span className="min-w-0 flex-1 truncate font-mono" title={partLabel(p)}>
              {partLabel(p)}
            </span>
            {order && (
              <span className="flex shrink-0 overflow-hidden rounded border border-line text-[10px] font-medium">
                {[false, true].map((desc) => (
                  <button
                    key={String(desc)}
                    type="button"
                    className={cx("px-1.5 py-0.5", p.desc === desc ? "bg-accent text-white" : "text-muted hover:bg-subtle")}
                    onClick={() => set(i, { desc })}
                  >
                    {desc ? "DESC" : "ASC"}
                  </button>
                ))}
              </span>
            )}
            <IconButton label={t("design.moveUp")} size="sm" className="size-5" disabled={i === 0} onClick={() => move(i, i - 1)}>
              <ArrowUp size={12} />
            </IconButton>
            <IconButton label={t("design.moveDown")} size="sm" className="size-5" disabled={i === parts.length - 1} onClick={() => move(i, i + 1)}>
              <ArrowDown size={12} />
            </IconButton>
          </div>
        ))}
        {parts.length > 0 && rest.length > 0 && <div className="mx-1.5 my-1 border-t border-line" />}
        {rest.map((c) => (
          <label key={c} className="flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 hover:bg-subtle">
            <input type="checkbox" className="size-3.5 shrink-0 accent-accent" checked={false} onChange={() => onChange([...parts, columnPart(c)])} />
            <span className="w-4 shrink-0" />
            <span className="truncate font-mono">{c}</span>
          </label>
        ))}
        {list === null && (
          <div className="flex items-center justify-center gap-1.5 py-3 text-muted">
            <Loader2 size={13} className="animate-spin" />
            {t("common.loading")}
          </div>
        )}
        {list !== null && !parts.length && !rest.length && (
          <div className="px-1.5 py-3 text-center whitespace-pre-wrap text-muted">{error || (needle ? t("design.parts.noMatch") : (emptyText ?? t("design.parts.empty")))}</div>
        )}
      </div>
      <div className="flex flex-col gap-1 border-t border-line pt-1.5">
        <span className="px-0.5 text-muted">{t("design.parts.manual")}</span>
        <Input
          mono
          className="h-7"
          value={text}
          placeholder={placeholder}
          onChange={(e) => setText(e.target.value)}
          onBlur={commitText}
          onKeyDown={(e) => {
            cancelled.current = e.key === "Escape";
            if (e.key === "Enter") commitText();
          }}
        />
      </div>
    </div>
  );
}

/** 表设计器里索引、外键的列：点开后勾选列、调整顺序和升降序，也可以直接输入。 */
export default function PartsPicker({ className, ...props }: Props & { className?: string }) {
  const text = props.format(props.parts);
  return (
    <Menu
      align="start"
      panelClassName="w-80"
      anchorClassName="w-full min-w-0"
      trigger={(open, isOpen) => (
        <button type="button" className={cx(className, "flex items-center gap-1 text-left", isOpen && "border-accent bg-surface")} onClick={open}>
          <span className={cx("min-w-0 flex-1 truncate", !text && "text-muted/50")}>{text || props.placeholder}</span>
          <ChevronDown size={12} className="shrink-0 text-muted" />
        </button>
      )}
      footer={() => <PartsEditor {...props} />}
    />
  );
}
