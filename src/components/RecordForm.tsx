import { ChevronLeft, ChevronRight, Eraser, KeyRound } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { cellText, keepEol } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { useSettings } from "../lib/store";
import type { Cell, Column, ColumnInfo, EditValue } from "../lib/types";
import type { CellMark, RowMark } from "./ResultGrid";
import { cx, IconButton } from "./ui";

interface Props {
  columns: Column[];
  /** 表结构里的列，用来显示类型、注释和主键。 */
  info: ColumnInfo[];
  rows: Cell[][];
  index: number;
  /** 主键或唯一键所在的列，左侧列表按它显示每一行；为空时显示行号。 */
  keyCols: number[];
  rowMark: (r: number) => RowMark;
  /** 这一行有没有暂存的修改。 */
  edited: (r: number) => boolean;
  cellMark: (c: number) => CellMark;
  /** 不传时只读。 */
  onEdit?: (c: number, v: EditValue) => void;
  onMove: (index: number) => void;
  /** 输入框后面追加的按钮。 */
  actions?: (c: number) => ReactNode;
  /** 当前页查找命中的列，给这一列的输入框加上标记。 */
  highlight?: number;
  /** 打开时定位的列：滚动到这一列，可以编辑时把光标放到输入框开头。 */
  focusCol?: number;
  /** 这一列不能编辑。 */
  readOnly?: (c: number) => boolean;
}

/** 记录表单：一次看一行，每列一个输入框。 */
export default function RecordForm({ columns, info, rows, index, keyCols, rowMark: markOf, edited, cellMark, onEdit, onMove, actions, highlight, focusCol, readOnly }: Props) {
  const { t } = useI18n();
  const { settings } = useSettings();
  const nullText = settings?.data.nullText ?? "(NULL)";
  const byName = new Map(info.map((c) => [c.name, c]));
  const row = rows[index];
  const total = rows.length;
  const rowMark = markOf(index);
  const editable = !!onEdit && rowMark !== "deleted";
  const body = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (highlight === undefined) return;
    body.current?.querySelector(`[data-find-col="${highlight}"]`)?.scrollIntoView({ block: "nearest" });
  }, [highlight, index]);
  useEffect(() => {
    if (focusCol === undefined) return;
    // 字段可能在打开后才从单行换成多行，等下一帧再找输入框。
    const id = requestAnimationFrame(() => {
      const field = body.current?.querySelector<HTMLElement>(`[data-find-col="${focusCol}"]`);
      field?.scrollIntoView({ block: "center" });
      const input = field?.querySelector<HTMLInputElement | HTMLTextAreaElement>("input, textarea");
      if (!input || input.disabled) return;
      input.focus({ preventScroll: true });
      input.setSelectionRange(0, 0);
      input.scrollLeft = 0;
      input.scrollTop = 0;
    });
    return () => cancelAnimationFrame(id);
  }, []);

  return (
    <div className="flex min-h-0 flex-1">
      <RecordList
        rows={rows}
        index={index}
        keyCols={keyCols}
        keyNames={keyCols.map((c) => columns[c]?.name ?? "")}
        rowMark={markOf}
        edited={edited}
        nullText={nullText}
        newText={t("table.newRow")}
        onMove={onMove}
      />
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-3 text-xs text-muted">
          <IconButton label={t("table.prevRecord")} size="sm" disabled={index <= 0} onClick={() => onMove(index - 1)}>
            <ChevronLeft size={15} />
          </IconButton>
          <span className="tabular-nums">{t("table.record", { n: index + 1, total })}</span>
          <IconButton label={t("table.nextRecord")} size="sm" disabled={index >= total - 1} onClick={() => onMove(index + 1)}>
            <ChevronRight size={15} />
          </IconButton>
          {rowMark === "new" && <span className="ml-2 text-emerald-600 dark:text-emerald-400">{t("table.newRow")}</span>}
          {rowMark === "deleted" && <span className="ml-2 text-red-600 dark:text-red-400">{t("table.deletedRow")}</span>}
        </div>
        <div ref={body} className="min-h-0 flex-1 overflow-auto px-4 py-3">
          <div className="grid max-w-3xl grid-cols-[minmax(120px,auto)_1fr] items-start gap-x-4 gap-y-2">
            {columns.map((col, c) => {
              const meta = byName.get(col.name);
              return (
                <div key={c} className="contents">
                  <div className="flex min-h-7.5 items-center gap-1.5 text-[13px]" title={meta?.comment || undefined}>
                    {meta?.primaryKey && <KeyRound size={12} className="shrink-0 text-amber-500" />}
                    <span className="truncate font-medium">{col.name}</span>
                    <span className="truncate text-[11px] text-muted">{meta?.typeName ?? col.typeName}</span>
                  </div>
                  <Field
                    col={c}
                    row={index}
                    value={row[c]}
                    mark={cellMark(c)}
                    found={highlight === c}
                    nullText={nullText}
                    defaultText={t("grid.default")}
                    editable={editable && !readOnly?.(c)}
                    setNullLabel={t("grid.setNull")}
                    onCommit={(v) => onEdit?.(c, v)}
                    actions={actions?.(c)}
                  />
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
}

const ITEM_H = 26;
/** 多行文本框最多占窗口高度的比例。 */
const AREA_MAX = 0.5;
const OVERSCAN = 10;

/** 表单左侧的记录列表：每行显示主键的值，点击或用方向键切换。一页的行可能很多，只渲染可见的部分。 */
function RecordList({
  rows,
  index,
  keyCols,
  keyNames,
  rowMark,
  edited,
  nullText,
  newText,
  onMove,
}: {
  rows: Cell[][];
  index: number;
  keyCols: number[];
  keyNames: string[];
  rowMark: (r: number) => RowMark;
  edited: (r: number) => boolean;
  nullText: string;
  newText: string;
  onMove: (index: number) => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 0 });
  useEffect(() => {
    const el = list.current;
    if (!el) return;
    const update = () => setView((v) => (v.top === el.scrollTop && v.height === el.clientHeight ? v : { top: el.scrollTop, height: el.clientHeight }));
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    el.addEventListener("scroll", update, { passive: true });
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", update);
    };
  }, []);
  useEffect(() => {
    const el = list.current;
    if (!el) return;
    const top = index * ITEM_H;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + ITEM_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ITEM_H - el.clientHeight;
  }, [index]);

  const first = Math.max(0, Math.floor(view.top / ITEM_H) - OVERSCAN);
  const last = Math.min(rows.length, Math.ceil((view.top + (view.height || 800)) / ITEM_H) + OVERSCAN);
  const label = (r: number) => {
    if (!keyCols.length) return `#${r + 1}`;
    const vals = keyCols.map((c) => rows[r][c]);
    if (rowMark(r) === "new" && vals.every((v) => v === null)) return newText;
    return vals.map((v) => cellText(v, nullText)).join(", ");
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    const page = Math.max(1, Math.floor((list.current?.clientHeight ?? 0) / ITEM_H) - 1);
    const to = ({ ArrowUp: index - 1, ArrowDown: index + 1, PageUp: index - page, PageDown: index + page, Home: 0, End: rows.length - 1 } as Record<string, number>)[e.key];
    if (to === undefined) return;
    e.preventDefault();
    onMove(Math.max(0, Math.min(rows.length - 1, to)));
  };

  return (
    <div className="flex w-44 shrink-0 flex-col border-r border-line">
      <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-line px-3 text-xs text-muted">
        {keyCols.length > 0 && <KeyRound size={12} className="shrink-0 text-amber-500" />}
        <span className="truncate font-medium">{keyCols.length ? keyNames.join(", ") : "#"}</span>
      </div>
      <div ref={list} tabIndex={0} onKeyDown={onKeyDown} className="min-h-0 flex-1 overflow-auto outline-none">
        <div className="relative" style={{ height: rows.length * ITEM_H }}>
          {Array.from({ length: last - first }, (_, i) => {
            const r = first + i;
            const mark = rowMark(r);
            const text = label(r);
            return (
              <button
                key={r}
                type="button"
                tabIndex={-1}
                title={text}
                onClick={() => onMove(r)}
                className={cx(
                  "absolute inset-x-0 flex items-center gap-1.5 border-b border-line px-3 text-left font-mono text-xs tabular-nums",
                  r === index ? "bg-accent/12 text-accent" : "hover:bg-subtle",
                  mark === "new" && r !== index && "text-emerald-600 dark:text-emerald-400",
                  mark === "deleted" && "text-red-600 line-through dark:text-red-400",
                )}
                style={{ top: r * ITEM_H, height: ITEM_H }}
              >
                <span className="min-w-0 flex-1 truncate">{text}</span>
                {edited(r) && <span className="size-1.5 shrink-0 rounded-full bg-amber-500" />}
              </button>
            );
          })}
        </div>
      </div>
    </div>
  );
}

function Field({
  col,
  row,
  value,
  mark,
  found,
  nullText,
  defaultText,
  editable,
  setNullLabel,
  onCommit,
  actions,
}: {
  col: number;
  row: number;
  value: Cell;
  mark: CellMark;
  found?: boolean;
  nullText: string;
  defaultText: string;
  editable: boolean;
  setNullLabel: string;
  onCommit: (v: EditValue) => void;
  actions?: ReactNode;
}) {
  const km = useKeymap();
  const binary = value !== null && typeof value === "object";
  const text = typeof value === "string" ? value : "";
  const [draft, setDraft] = useState(text);
  const [dirty, setDirty] = useState(false);
  /** 还没写入的内容和它所在行的写入函数；用快捷键换行时输入框不会失去焦点，要写回原来的行。 */
  const unsaved = useRef<{ row: number; v: string; commit: (v: EditValue) => void } | null>(null);
  useEffect(() => {
    const u = unsaved.current;
    unsaved.current = null;
    if (u && u.row !== row) u.commit({ t: "text", v: u.v });
    setDraft(text);
    setDirty(false);
  }, [value, mark, row]);
  const change = (v: string) => {
    unsaved.current = { row, v: keepEol(text, v), commit: onCommit };
    setDraft(v);
    setDirty(true);
  };

  const placeholder = mark === "default" ? defaultText : value === null ? nullText : undefined;
  const commit = () => {
    if (dirty) onCommit({ t: "text", v: keepEol(text, draft) });
    unsaved.current = null;
    setDirty(false);
  };
  const onKey = (e: React.KeyboardEvent) => {
    // 有没写入的内容时，保存快捷键和失去焦点一样只写入这个字段，不提交；再按一次才提交。
    if (dirty && isHotkey(e, km, "save")) {
      e.preventDefault();
      e.stopPropagation();
      commit();
    } else if (e.key === "Enter" && e.target instanceof HTMLInputElement) commit();
  };
  // 单行放不下的值改用多行文本框；记下是哪个值量出来的，换了值重新量。
  // 没有空格的长串（URL、Base64 等）按字符换行，否则只能在 - 处断开，前一行会空出一大截。
  const inputRef = useRef<HTMLInputElement>(null);
  const areaRef = useRef<HTMLTextAreaElement>(null);
  const [wideText, setWideText] = useState<string | null>(null);
  const multiline = text.includes("\n") || wideText === text;
  useLayoutEffect(() => {
    const el = inputRef.current;
    if (el && el.scrollWidth > el.clientWidth + 1) setWideText(text);
  }, [text]);
  // 文本框按内容撑高，太长时最多占窗口高度的 AREA_MAX，再多才滚动。
  useLayoutEffect(() => {
    const el = areaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight + el.offsetHeight - el.clientHeight, window.innerHeight * AREA_MAX)}px`;
  }, [draft, multiline]);
  const cls = cx(
    "w-full rounded-md border border-line bg-surface px-2 py-1 font-mono text-[13px] outline-none focus:border-accent disabled:opacity-70",
    mark && "bg-amber-400/15",
    found && "border-amber-400 bg-amber-300/40 ring-2 ring-amber-400/50 dark:bg-amber-300/20",
  );
  return (
    <div className="flex items-start gap-1" data-find-col={col}>
      {binary ? (
        <div className={cx("min-h-7.5 flex-1 truncate rounded-md border border-line bg-subtle/40 px-2 py-1 font-mono text-[13px] text-muted", found && "border-amber-400 bg-amber-300/40 ring-2 ring-amber-400/50")}>
          {cellText(value, nullText)}
        </div>
      ) : multiline ? (
        <textarea
          ref={areaRef}
          rows={1}
          spellCheck={false}
          disabled={!editable}
          value={draft}
          placeholder={placeholder}
          onChange={(e) => change(e.target.value)}
          onBlur={commit}
          onKeyDown={onKey}
          className={cx(cls, "resize-y", !/[^\S\r\n]/.test(draft) && "break-all")}
        />
      ) : (
        <input
          ref={inputRef}
          spellCheck={false}
          disabled={!editable}
          value={draft}
          placeholder={placeholder}
          onChange={(e) => change(e.target.value)}
          onBlur={commit}
          onKeyDown={onKey}
          className={cx(cls, "h-7.5")}
        />
      )}
      {editable && !binary && (
        <IconButton label={setNullLabel} size="sm" disabled={value === null && mark !== "default"} onClick={() => onCommit({ t: "null" })}>
          <Eraser size={13} />
        </IconButton>
      )}
      {actions}
    </div>
  );
}
