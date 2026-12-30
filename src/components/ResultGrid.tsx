import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  ArrowDown,
  ArrowUp,
  Braces,
  ChevronDown,
  ClipboardList,
  ClipboardPaste,
  Clock,
  Columns3,
  Copy,
  Eraser,
  Eye,
  EyeOff,
  FileDown,
  FileUp,
  ListChecks,
  PencilLine,
  Pin,
  PinOff,
  RefreshCw,
  Rows3,
  Search,
  TextCursorInput,
} from "lucide-react";
import {
  forwardRef,
  useContext,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { copyAs, type CopyFormat, type SqlTable } from "../lib/copyAs";
import { dateKind } from "../lib/filter";
import { editorFont } from "../lib/fonts";
import { cellCopyText, cellText, MOD, reformatJson, sqlDateText, keepEol } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { eventKey, hotkey, isHotkey, useKeymap, withHotkey } from "../lib/keys";
import { cellStats, isPlainText, setSelStats, TabKeyContext } from "../lib/runStatus";
import { useSettings, useToast } from "../lib/store";
import { charCount } from "../lib/tools";
import type { Cell, Column, ColumnChoice, EditValue, Sort } from "../lib/types";
import { ChoicePopup, type ChoiceItem } from "./ChoiceList";
import DatePick from "./DatePick";
import HexView from "./HexView";
import { Button, ContextMenu, cx, Dialog, Input, Select, type MenuItem } from "./ui";

/** 渲染可见区域上下多出的行数，滚动时不露白。 */
const OVERSCAN = 8;
/** 表格里一个值最多显示的字符数，完整内容双击查看。 */
const DISPLAY_CHARS = 300;
const MIN_WIDTH = 56;
/** 内容需要的宽度达到列宽的这么多倍时算显示不全。 */
const LONG_RATIO = 1.5;
/** 单元格左右内边距和右边框。 */
const CELL_PAD = 17;
const MAX_AUTO_WIDTH = 360;

type Pos = { r: number; c: number };

/** TSV 字段：含制表符、换行或引号时加引号（与 Excel 一致）。 */
const tsvField = (s: string) => (/[\t\n\r"]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s);

/** 拆开 TSV：按 tsvField 的规则处理引号，末尾的一个换行不算一行。 */
function parseTsv(text: string): string[][] {
  const out: string[][] = [];
  let line: string[] = [];
  let field = "";
  let i = 0;
  const end = text.endsWith("\r\n") ? text.length - 2 : text.endsWith("\n") ? text.length - 1 : text.length;
  while (i < end) {
    const ch = text[i];
    if (ch === '"' && field === "") {
      i++;
      while (i < end) {
        if (text[i] === '"') {
          if (text[i + 1] === '"') {
            field += '"';
            i += 2;
            continue;
          }
          i++;
          break;
        }
        field += text[i++];
      }
      continue;
    }
    if (ch === "\t") {
      line.push(field);
      field = "";
    } else if (ch === "\n" || ch === "\r") {
      if (ch === "\r" && text[i + 1] === "\n") i++;
      line.push(field);
      out.push(line);
      line = [];
      field = "";
    } else field += ch;
    i++;
  }
  line.push(field);
  out.push(line);
  return out;
}

/** 最近一次从表格复制的内容。剪贴板文字没变时粘贴回表格用它，NULL 和默认值不会变成空字符串；二进制值为 null，粘贴时跳过。 */
let lastCopy: { text: string; cells: (EditValue | null)[][] } | null = null;

export type RowMark = "new" | "deleted" | undefined;
export type CellMark = "edited" | "default" | undefined;

/** 传给表格的编辑能力，不传时表格只读。 */
export interface GridEdit {
  rowMark: (r: number) => RowMark;
  cellMark: (r: number, c: number) => CellMark;
  onEdit: (r: number, c: number, v: EditValue) => void;
  /** Ctrl+Delete 删除选区覆盖的行，rows 从小到大。 */
  onDeleteRows: (rows: number[]) => void;
  /** 右键菜单里追加的项。 */
  menu?: (r: number, c: number) => MenuItem[];
  /** 读取二进制值的更多内容用于十六进制查看；返回 null 表示用表格里的值。 */
  loadCell?: (r: number, c: number) => Promise<Cell | null>;
  /** 把值保存到文件；返回 false 表示这个单元格不能保存（例如有未提交的修改）。 */
  canSaveCell?: (r: number, c: number) => boolean;
  saveCell?: (r: number, c: number) => void;
  /** 选择文件，提交时用文件内容作为这个单元格的值。 */
  loadFile?: (r: number, c: number) => void;
  /** 这一列可以从参考表选择值（外键列），编辑时显示选择按钮，Alt+↓ 打开。 */
  canPick?: (c: number) => boolean;
  onPick?: (r: number, c: number) => void;
  /** 这一列不能编辑（例如查询结果里不是直接取自表的列）。 */
  readOnly?: (c: number, r: number) => boolean;
  /** 这一列的值从固定选项里取（枚举、SET、布尔），编辑时显示下拉列表。 */
  choice?: (c: number) => ColumnChoice | null;
  /** 粘贴的行超出最后一行时在末尾新增 n 行；不传时多出的部分丢掉。 */
  onAddRows?: (n: number) => void;
  /** 粘贴时这一列不写入值 v。 */
  pasteSkip?: (c: number, v: EditValue) => boolean;
}

const NULL_KEY = "\u0000null";
const DEFAULT_KEY = "\u0000default";

/** 枚举、SET 列编辑时的单元格：children 是输入框，右侧的箭头打开选项列表。 */
function ChoiceCell({
  choice,
  value,
  isDefault,
  nullText,
  force,
  open,
  title,
  style,
  onOpen,
  onClose,
  onDone,
  children,
}: {
  choice: ColumnChoice;
  value: Cell;
  isDefault: boolean;
  nullText: string;
  /** 选的值和当前值相同时也写入（选中了多个单元格，其他单元格的值可能不同）。 */
  force: boolean;
  open: boolean;
  /** 箭头按钮的提示。 */
  title: string;
  style: CSSProperties;
  onOpen: () => void;
  onClose: () => void;
  onDone: (v: EditValue | null, move?: [number, number]) => void;
  children: ReactNode;
}) {
  const { t } = useI18n();
  const anchor = useRef<HTMLDivElement>(null);
  const text = typeof value === "string" ? value : null;
  const multi = choice.kind === "set";
  const members = multi && text ? text.split(",") : [];
  // 不在选项里的旧值也列出来，不会被悄悄改掉。
  const extra = multi ? members.filter((m) => !choice.options.includes(m)) : text !== null && !choice.options.includes(text) ? [text] : [];
  const items: ChoiceItem[] = [
    ...(!multi && choice.nullable ? [{ key: NULL_KEY, label: nullText, special: true }] : []),
    ...(!multi && choice.hasDefault ? [{ key: DEFAULT_KEY, label: t("grid.default"), special: true }] : []),
    ...choice.options.map((o, i) => ({ key: o, label: o, hint: choice.kind === "bool" ? (i === 0 ? "true" : "false") : undefined })),
    ...extra.map((o) => ({ key: o, label: o })),
  ];
  const current = isDefault ? DEFAULT_KEY : text === null ? NULL_KEY : text;
  const pick = (key: string, move?: [number, number]) => {
    if (key === current && !force) return onDone(null, move);
    onDone(key === NULL_KEY ? { t: "null" } : key === DEFAULT_KEY ? { t: "default" } : { t: "text", v: key }, move);
  };
  return (
    <div ref={anchor} className="flex shrink-0 items-center border-r border-line/70 bg-surface" style={style}>
      {children}
      <button
        type="button"
        title={title}
        className={cx("flex w-6 shrink-0 items-center justify-center self-stretch text-muted hover:bg-line/50 hover:text-ink", open && "bg-line/50 text-ink")}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => (open ? onClose() : onOpen())}
      >
        <ChevronDown size={13} />
      </button>
      {open && (
        <ChoicePopup
          anchor={anchor}
          items={items}
          selected={multi ? members : [current]}
          multi={multi}
          search={false}
          onPick={(key, viaTab) => pick(key, viaTab ? [0, 1] : undefined)}
          onConfirm={(keys) => pick(keys.join(","))}
          onClose={onClose}
        />
      )}
    </div>
  );
}

const BINARY_TYPE = /blob|binary|bytea|image|varbinary/i;

/** 二进制值：MySQL、SQLite 返回 { hex, len }；PostgreSQL 的 bytea 是 \x 开头的文本。 */
function asBinary(v: Cell | undefined, col: Column | undefined): { hex: string; len: number } | null {
  if (v && typeof v === "object") return v;
  if (typeof v === "string" && /bytea/i.test(col?.typeName ?? "") && /^\\x([0-9a-f]{2})*$/i.test(v)) {
    return { hex: v.slice(2).toUpperCase(), len: (v.length - 2) / 2 };
  }
  return null;
}

/** 列的显示方式：隐藏的列、冻结到哪一列（都是列下标）。sig 是列名拼成的签名，结果的列变了就不再适用。 */
export interface GridLayout {
  sig: string;
  hidden: number[];
  frozenTo: number | null;
}

const columnsSig = (columns: Column[]) => columns.map((c) => c.name).join("\u0001");
const NONE: number[] = [];

export interface GridHandle {
  /** 选中单元格并滚动到可见区域，edit 为 true 时开始编辑。 */
  select: (r: number, c: number, edit?: boolean) => void;
  /** 选中单元格并滚到可见区域，不抢走当前焦点（查找框跳转时用）。c 是列下标。 */
  show: (r: number, c: number) => void;
  selected: () => { r: number; c: number } | null;
  /** 选区只有第 c 列（列下标）时，选中的行；否则为空。 */
  selectedRows: (c: number) => number[];
  /** 选区覆盖的行，从小到大；没有选区时为空。 */
  rangeRows: () => number[];
  /** 从上一次滚动到的位置纵向滚动 dy 像素；表格下方弹出或收起面板时用来保持底部的行可见。 */
  scrollBy: (dy: number) => void;
}

interface Props {
  columns: Column[];
  rows: Cell[][];
  /** 行号从 rowOffset + 1 开始（分页时用）。 */
  rowOffset?: number;
  sort?: Sort | Sort[] | null;
  /** 列头右键菜单里的排序：desc 为 null 时取消排序；不传时菜单里没有排序项。 */
  onSort?: (column: string, desc: boolean | null) => void;
  edit?: GridEdit;
  /** 复制为 INSERT / UPDATE 语句时用的表，不传时只能复制为 CSV、JSON、Markdown。 */
  sqlTable?: SqlTable;
  /** 列头上列名后面显示的图标。 */
  columnIcon?: (c: number) => ReactNode;
  /** 列有需要注意的问题时返回说明：列头显示为黄色，鼠标移上去显示说明。 */
  columnWarning?: (c: number) => string | undefined;
  /** 右键菜单里追加的项，表格只读时也显示。 */
  cellMenu?: (r: number, c: number) => MenuItem[];
  /** 双击或按 Enter 时调用（例如选择这一行），代替查看完整内容；表格可编辑时不用。 */
  onActivate?: (r: number) => void;
  /** 由外部保存列的显示方式（例如切换到记录表单再切回来时保留），不传时保存在表格内部。 */
  layout?: GridLayout | null;
  onLayoutChange?: (layout: GridLayout) => void;
  /** 只读时标出行和单元格的状态（例如在别处暂存的修改）；可编辑时用 edit 里的。 */
  rowMark?: (r: number) => RowMark;
  cellMark?: (r: number, c: number) => CellMark;
  /** 重新加载当前数据；传入后单元格右键菜单末尾有“刷新”。 */
  onRefresh?: () => void;
  /** 正在加载时禁用刷新。 */
  refreshing?: boolean;
  /** 当前页查找命中的单元格（列下标）。 */
  findHits?: { r: number; c: number }[];
  /** 正在查看的那一个命中，没有时为 null；不传表示所在页面不能查找。 */
  findCurrent?: { r: number; c: number } | null;
  /** 选中的单元格内容要比列宽多 LONG_RATIO 倍才显示得下时为 true，选中别的单元格时为 false。 */
  onLongCell?: (long: boolean) => void;
  /** 在底部栏显示选区的统计：多个单元格时是行数、求和与平均值，一个内容是字符串的单元格时是字符数（所在标签由 TabKeyContext 给出）。 */
  selectionStats?: boolean;
}

/** 文本的显示宽度，以等宽字符为单位：中日韩文字和全角符号约占 1.7 个。 */
function textWidth(s: string, limit: number) {
  let w = 0;
  for (const ch of s) {
    w += ch.codePointAt(0)! >= 0x2e80 ? 1.7 : 1;
    if (w >= limit) return limit;
  }
  return w;
}

/** 按列头和前面一些行的内容估算列宽。 */
function autoWidths(columns: Column[], rows: Cell[][], charWidth: number, nullText: string): number[] {
  const sample = rows.slice(0, 200);
  return columns.map((c, i) => {
    let len = textWidth(c.name, 60) + 2;
    for (const r of sample) len = Math.max(len, textWidth(cellText(r[i], nullText), 60));
    return Math.round(Math.min(MAX_AUTO_WIDTH, Math.max(MIN_WIDTH, len * charWidth + 20)));
  });
}

function formatJson(s: string): string | null {
  const v = s.trim();
  if (!v.startsWith("{") && !v.startsWith("[")) return null;
  try {
    return reformatJson(v);
  } catch {
    return null;
  }
}

/** 选择显示哪些列；至少保留一列。 */
function ColumnsDialog({
  open,
  columns,
  hidden,
  onChange,
  onClose,
}: {
  open: boolean;
  columns: Column[];
  hidden: number[];
  onChange: (hidden: number[]) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  useEffect(() => {
    if (open) setQ("");
  }, [open]);
  const hid = new Set(hidden);
  const needle = q.trim().toLowerCase();
  const list = columns.map((col, i) => ({ col, i })).filter(({ col }) => !needle || col.name.toLowerCase().includes(needle));
  const toggle = (i: number) => {
    const next = new Set(hid);
    if (next.has(i)) next.delete(i);
    else if (columns.length - next.size > 1) next.add(i);
    onChange([...next].sort((a, b) => a - b));
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t("grid.columnsTitle", { shown: columns.length - hid.size, total: columns.length })}
      width="max-w-sm"
      footer={
        <>
          <Button icon={<Eye size={14} />} disabled={!hid.size} onClick={() => onChange([])}>
            {t("grid.showAllColumns")}
          </Button>
          <span className="flex-1" />
          <Button variant="primary" onClick={onClose}>
            {t("common.close")}
          </Button>
        </>
      }
    >
      <Input autoFocus value={q} placeholder={t("grid.columnsSearch")} onChange={(e) => setQ(e.target.value)} suffix={<Search size={14} className="mr-1.5 text-muted" />} />
      <div className="mt-2 mb-2 max-h-[50vh] overflow-y-auto rounded-lg border border-line py-1">
        {list.map(({ col, i }) => {
          const on = !hid.has(i);
          return (
            <label key={i} className="flex cursor-pointer items-center gap-2 px-3 py-1 text-[13px] hover:bg-subtle">
              <input
                type="checkbox"
                className="accent-[var(--color-accent)]"
                checked={on}
                disabled={on && columns.length - hid.size <= 1}
                onChange={() => toggle(i)}
              />
              <span className="min-w-0 flex-1 truncate">{col.name}</span>
              {col.typeName && <span className="shrink-0 text-[11px] text-muted">{col.typeName}</span>}
            </label>
          );
        })}
        {!list.length && <div className="px-3 py-4 text-center text-xs text-muted">{t("grid.columnsNone")}</div>}
      </div>
    </Dialog>
  );
}

/** 结果表格：虚拟滚动、拖动列宽、隐藏和冻结列、单元格选择和复制；传入 edit 时可以就地编辑。 */
export default forwardRef<GridHandle, Props>(function ResultGrid(
  { columns, rows, rowOffset = 0, sort, onSort, edit, sqlTable, columnIcon, columnWarning, cellMenu, onActivate, layout, onLayoutChange, rowMark, cellMark, onRefresh, refreshing, findHits, findCurrent, onLongCell, selectionStats },
  ref,
) {
  const { t } = useI18n();
  const toast = useToast();
  const { settings } = useSettings();
  const km = useKeymap();
  const nullText = settings?.data.nullText ?? "(NULL)";
  const fontSize = settings?.editor.fontSize ?? 13;
  const fontFamily = editorFont(settings?.editor.fontFamily ?? "");
  const rowHeight = Math.round(fontSize * 1.85);
  const charWidth = fontSize * 0.62;

  const box = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState({ top: 0, height: 400 });
  const [widths, setWidths] = useState<number[]>([]);

  const sig = useMemo(() => columnsSig(columns), [columns]);
  const [ownLayout, setOwnLayout] = useState<GridLayout | null>(null);
  const stored = onLayoutChange ? layout : ownLayout;
  const lay = stored?.sig === sig ? stored : { sig, hidden: NONE, frozenTo: null };
  const saveLayout = (patch: Partial<Omit<GridLayout, "sig">>) => (onLayoutChange ?? setOwnLayout)({ ...lay, ...patch });
  /** 显示的列，按显示顺序存放列下标。选区、键盘移动用的是这里的位置，访问数据和回调时再换成列下标。 */
  const order = useMemo(() => {
    const hidden = new Set(lay.hidden);
    return columns.map((_, i) => i).filter((i) => !hidden.has(i));
  }, [columns, lay.hidden]);
  /** 冻结的列数：冻结列是显示的前 nf 列。 */
  const nf = lay.frozenTo === null ? 0 : order.filter((i) => i <= lay.frozenTo!).length;

  /** 选区：a 是起点，f 是当前单元格（键盘移动、编辑、右键菜单都针对它）；c 是在显示的列中的位置。 */
  const [range, setRange] = useState<{ a: Pos; f: Pos } | null>(null);
  const sel = range?.f ?? null;
  /** 选中单元格；extend 为 true 时保留起点，扩展选区。 */
  const setSel = (p: Pos | null, extend = false) => setRange((cur) => (p ? { a: extend && cur ? cur.a : p, f: p } : null));
  const bounds = range && {
    r0: Math.min(range.a.r, range.f.r),
    r1: Math.max(range.a.r, range.f.r),
    c0: Math.min(range.a.c, range.f.c),
    c1: Math.max(range.a.c, range.f.c),
  };
  const multi = !!bounds && (bounds.r0 !== bounds.r1 || bounds.c0 !== bounds.c1);
  const rangeRows = () => (bounds ? Array.from({ length: Math.min(bounds.r1, rows.length - 1) - bounds.r0 + 1 }, (_, i) => bounds.r0 + i) : []);
  const inRange = (r: number, c: number) => !!bounds && r >= bounds.r0 && r <= bounds.r1 && c >= bounds.c0 && c <= bounds.c1;
  /** 按住鼠标拖动选择：cell 选单元格，row 点在行号上按整行选，col 点在列头上按整列选。 */
  const dragSel = useRef<"cell" | "row" | "col" | null>(null);
  /** 显示位置 c 的整列是否都在选区里。 */
  const colSelected = (c: number) => !!bounds && rows.length > 0 && c >= bounds.c0 && c <= bounds.c1 && bounds.r0 === 0 && bounds.r1 === rows.length - 1;
  useEffect(() => {
    const up = () => (dragSel.current = null);
    window.addEventListener("mouseup", up);
    return () => window.removeEventListener("mouseup", up);
  }, []);
  /** 右键菜单；col 是在列头上点的列（显示位置）。 */
  const [menu, setMenu] = useState<{ x: number; y: number; col?: number } | null>(null);
  const [choosing, setChoosing] = useState(false);
  const [viewing, setViewing] = useState<{ r: number; c: number } | null>(null);
  const [draft, setDraft] = useState("");
  /** 值编辑器里改过内容；NULL 没改时保存不写成空字符串。 */
  const touched = useRef(false);
  /** 正在就地编辑的单元格；open 表示枚举、SET 列的选项列表打开着。 */
  const [editing, setEditing] = useState<{ r: number; c: number; text: string; dirty: boolean; open?: boolean } | null>(null);
  /** 十六进制查看时从数据库读出的更多内容。 */
  const [fullBin, setFullBin] = useState<{ hex: string; len: number } | null>(null);
  const binReq = useRef("");

  // 换了结果集才重新估算列宽，追加行时保持不变。
  useEffect(() => {
    setWidths(autoWidths(columns, rows, charWidth, nullText));
    setSel(null);
    setEditing(null);
  }, [columns, charWidth]);
  useEffect(() => {
    if (rows.length) setWidths(autoWidths(columns, rows, charWidth, nullText));
  }, [rows.length === 0]);
  useEffect(() => {
    if (!edit || (editing && editing.r >= rows.length)) setEditing(null);
  }, [!!edit, rows.length]);
  useEffect(() => {
    const last = rows.length - 1;
    setRange((cur) => {
      if (!cur || last < 0) return null;
      if (cur.a.r <= last && cur.f.r <= last) return cur;
      const clamp = (p: Pos) => ({ r: Math.min(p.r, last), c: p.c });
      return { a: clamp(cur.a), f: clamp(cur.f) };
    });
  }, [rows.length]);

  const tabKey = useContext(TabKeyContext);
  const statsKey = selectionStats ? tabKey : null;
  const oneCol = sel && !multi ? order[sel.c] : undefined;
  const selValue = oneCol === undefined ? undefined : rows[sel!.r]?.[oneCol];
  /** 只选中一个单元格时的内容，正在编辑时是输入框里的；显示为默认值的单元格没有内容。 */
  const selText = (() => {
    if (!statsKey || oneCol === undefined || selValue === undefined) return null;
    if (editing?.dirty && editing.r === sel!.r && editing.c === oneCol) return editing.text;
    const mark = edit ? edit.cellMark(sel!.r, oneCol) : cellMark?.(sel!.r, oneCol);
    return typeof selValue === "string" && mark !== "default" && !asBinary(selValue, columns[oneCol]) ? selValue : null;
  })();
  const selType = oneCol === undefined ? "" : (columns[oneCol]?.typeName ?? "");
  const chars = useMemo(() => (selText !== null && isPlainText(selText, selType) ? charCount(selText) : null), [selText, selType]);
  useEffect(() => {
    if (!statsKey) return;
    if (!multi || !bounds || !rows.length) return setSelStats(statsKey, chars === null ? null : { chars });
    const r1 = Math.min(bounds.r1, rows.length - 1);
    const cols = order.slice(bounds.c0, bounds.c1 + 1);
    const cells: { value: Cell; numeric: boolean }[] = [];
    if (cols.every((c) => columns[c].numeric)) {
      for (let r = bounds.r0; r <= r1; r++) for (const c of cols) cells.push({ value: rows[r][c], numeric: true });
    } else cells.push({ value: "", numeric: false });
    setSelStats(statsKey, { rows: r1 - bounds.r0 + 1, ...cellStats(cells) });
  }, [statsKey, range, rows, order, columns, chars]);
  useEffect(() => () => void (statsKey && setSelStats(statsKey, null)), [statsKey]);

  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setScroll((s) => ({ ...s, height: el.clientHeight })));
    ro.observe(el);
    setScroll({ top: el.scrollTop, height: el.clientHeight });
    return () => ro.disconnect();
  }, []);

  const rnWidth = Math.max(40, String(rowOffset + rows.length).length * charWidth + 20);
  const colWidths = columns.map((_, i) => widths[i] ?? 120);
  const shownWidths = order.map((i) => colWidths[i]);

  const measureCtx = useRef<CanvasRenderingContext2D | null>(null);
  const selWidth = oneCol === undefined ? 0 : colWidths[oneCol];
  useEffect(() => {
    if (!onLongCell) return;
    if (typeof selValue !== "string" || !selValue) {
      onLongCell(false);
      return;
    }
    measureCtx.current ??= document.createElement("canvas").getContext("2d");
    const ctx = measureCtx.current;
    if (!ctx) return;
    ctx.font = `${fontSize}px ${fontFamily}`;
    const shown = selValue.slice(0, DISPLAY_CHARS).replace(/\r?\n/g, "↵");
    onLongCell(ctx.measureText(shown).width + CELL_PAD >= selWidth * LONG_RATIO);
  }, [selValue, selWidth, fontSize, fontFamily]);
  const total = rnWidth + shownWidths.reduce((a, b) => a + b, 0);
  /** 每个显示位置的左边距，冻结的列也用它作为 sticky 的 left。 */
  const lefts = useMemo(() => {
    const out: number[] = [];
    let x = rnWidth;
    for (const w of shownWidths) {
      out.push(x);
      x += w;
    }
    return out;
  }, [rnWidth, shownWidths.join(",")]);
  const frozenWidth = nf ? lefts[nf - 1] + shownWidths[nf - 1] - rnWidth : 0;

  /** 隐藏或显示列后显示位置会变，清掉选区。 */
  const setHidden = (hidden: number[]) => {
    if (hidden.length >= columns.length) return;
    saveLayout({ hidden });
    setRange(null);
  };

  const headerHeight = rowHeight + 2;
  const first = Math.max(0, Math.floor(scroll.top / rowHeight) - OVERSCAN);
  const last = Math.min(rows.length, Math.ceil((scroll.top + scroll.height) / rowHeight) + OVERSCAN);

  const copy = (text: string) =>
    writeText(text)
      .then(() => toast.success(t("common.copied")))
      .catch(toast.error);

  const markOf = (r: number, c: number) => (edit ? edit.cellMark(r, c) : cellMark?.(r, c));
  const asEdit = (r: number, c: number): EditValue | null => {
    if (markOf(r, c) === "default") return { t: "default" };
    const v = rows[r][c];
    return v === null ? { t: "null" } : typeof v === "string" ? { t: "text", v } : null;
  };
  /** 复制选区里的行（rows 为 r0..r1）和显示位置 c0..c1 的列（跳过隐藏的列），TSV 格式；只有一个单元格且不带列名时复制原值。 */
  const copyCells = (r0: number, r1: number, c0: number, c1: number, header: boolean) => {
    const cols = order.slice(c0, c1 + 1);
    const cells: (EditValue | null)[][] = [];
    for (let r = r0; r <= r1; r++) cells.push(cols.map((c) => asEdit(r, c)));
    let text: string;
    if (!header && r0 === r1 && cols.length === 1) text = cellCopyText(rows[r0][cols[0]]);
    else {
      const lines: string[] = [];
      if (header) lines.push(cols.map((c) => tsvField(columns[c].name)).join("\t"));
      for (let r = r0; r <= r1; r++) lines.push(cols.map((c) => tsvField(cellCopyText(rows[r][c]))).join("\t"));
      text = lines.join("\n");
    }
    lastCopy = { text, cells };
    copy(text);
  };
  const copySelection = (header: boolean) => bounds && copyCells(bounds.r0, bounds.r1, bounds.c0, bounds.c1, header);
  /** 复制选区覆盖的整行。 */
  const copyRows = (header: boolean) => bounds && copyCells(bounds.r0, bounds.r1, 0, order.length - 1, header);
  /** 选区复制为 SQL 语句、CSV、JSON 或 Markdown。 */
  const copySelectionAs = (format: CopyFormat) => {
    if (!bounds) return;
    const cols = order.slice(bounds.c0, bounds.c1 + 1);
    const r = copyAs(format, { columns, rows: rows.slice(bounds.r0, bounds.r1 + 1), cols }, { table: sqlTable, nullText });
    writeText(r.text)
      .then(() => (r.truncated ? toast.info(t("grid.copiedTruncated", { n: r.truncated })) : toast.success(t("common.copied"))))
      .catch(toast.error);
  };

  /** 让选中的单元格（c 为显示位置）滚动到可见区域；冻结的列始终可见，其他列要露在冻结列右边。 */
  const reveal = (r: number, c: number) => {
    const el = box.current;
    if (!el) return;
    const top = r * rowHeight;
    const viewTop = el.scrollTop;
    const viewH = el.clientHeight - headerHeight;
    if (top < viewTop) el.scrollTop = top;
    else if (top + rowHeight > viewTop + viewH) el.scrollTop = top + rowHeight - viewH;
    // 只渲染可见的行：不等滚动事件，这一次渲染就要画出这一行（例如在里面就地编辑）。
    const now = el.scrollTop;
    setScroll((s) => (s.top === now ? s : { ...s, top: now }));
    if (c < nf || lefts[c] === undefined) return;
    const left = lefts[c] - rnWidth - frozenWidth;
    const right = lefts[c] + shownWidths[c];
    if (left < el.scrollLeft) el.scrollLeft = left;
    else if (right > el.scrollLeft + el.clientWidth) el.scrollLeft = right - el.clientWidth;
  };
  /** 列下标对应的显示位置；列被隐藏时取它后面（没有就取前面）最近的显示列。 */
  const shownPos = (c: number) => {
    const p = order.indexOf(c);
    if (p >= 0) return p;
    const next = order.findIndex((i) => i > c);
    return next >= 0 ? next : order.length - 1;
  };

  const canEdit = (r: number, c: number) => !!edit && edit.rowMark(r) !== "deleted" && !edit.readOnly?.(c, r);
  const canPick = (r: number, c: number) => canEdit(r, c) && !!edit!.onPick && !!edit!.canPick?.(c);
  /** 写入的单元格（c 为列下标）：选中多个单元格时是选区里所有能编辑的，否则只有 (r, c)。 */
  const editTargets = (r: number, c: number): [number, number][] => {
    if (!multi || !bounds) return [[r, c]];
    const out: [number, number][] = [];
    for (let i = bounds.r0; i <= bounds.r1; i++)
      for (let p = bounds.c0; p <= bounds.c1; p++) if (canEdit(i, order[p])) out.push([i, order[p]]);
    return out;
  };
  /**
   * 粘贴剪贴板里的内容：从选区左上角开始按行列写入，超出最后一行时新增行；
   * 只有一个值而选中了多个单元格时写入每一格。
   */
  const pasteCells = async () => {
    if (!edit || !bounds) return;
    let text: string;
    try {
      text = await readText();
    } catch (e) {
      toast.error(e);
      return;
    }
    // 复制的 NULL 在剪贴板里是空的，仍然可以粘贴。
    if (!text && lastCopy?.text !== "") return;
    let block: (EditValue | null)[][];
    if (lastCopy && lastCopy.text === text) block = lastCopy.cells;
    else {
      const lines = parseTsv(text);
      // 带列名复制的内容，第一行是列名。
      const names = order.slice(bounds.c0).map((c) => columns[c].name);
      const head = lines.length > 1 && lines[0].every((v, i) => v === names[i]);
      block = (head ? lines.slice(1) : lines).map((l) => l.map((v): EditValue => ({ t: "text", v })));
    }
    if (!block.length) return;
    const width = Math.max(...block.map((l) => l.length));
    const skip = (c: number, v: EditValue) => !!edit.pasteSkip?.(c, v);
    const textIntoBinary = (r: number, c: number, v: EditValue) => {
      const cell = rows[r]?.[c];
      return v.t === "text" && cell !== null && cell !== undefined && typeof cell === "object";
    };
    if (block.length === 1 && width === 1 && multi) {
      const v = block[0][0];
      if (v) writeCells(bounds.r0, order[bounds.c0], (i, j) => (skip(j, v) || textIntoBinary(i, j, v) ? null : v));
      return;
    }
    const r0 = bounds.r0;
    const c0 = bounds.c0;
    let height = block.length;
    const extra = r0 + height - rows.length;
    if (extra > 0) {
      if (edit.onAddRows) edit.onAddRows(extra);
      else height = rows.length - r0;
    }
    for (let i = 0; i < height; i++) {
      block[i].forEach((v, k) => {
        const p = c0 + k;
        if (!v || p >= order.length) return;
        const r = r0 + i;
        const c = order[p];
        if (!canEdit(r, c) || skip(c, v) || textIntoBinary(r, c, v)) return;
        edit.onEdit(r, c, v);
      });
    }
    const f = { r: r0 + height - 1, c: Math.min(order.length - 1, c0 + width - 1) };
    setRange({ a: { r: r0, c: c0 }, f });
    requestAnimationFrame(() => reveal(f.r, f.c));
  };

  /** 把值写入 editTargets；v 是函数时按单元格计算，返回 null 跳过这一格。 */
  const writeCells = (r: number, c: number, v: EditValue | ((r: number, c: number) => EditValue | null)) => {
    for (const [i, j] of editTargets(r, c)) {
      const x = typeof v === "function" ? v(i, j) : v;
      const cell = rows[i]?.[j];
      // 选区里其他的二进制值不写入文本。
      if (!x || (x.t === "text" && (i !== r || j !== c) && cell !== null && typeof cell === "object")) continue;
      edit!.onEdit(i, j, x);
    }
  };

  const openViewer = (r: number, c: number) => {
    const v = rows[r][c];
    setDraft(typeof v === "string" ? v : "");
    touched.current = false;
    setViewing({ r, c });
    setFullBin(null);
    const bin = asBinary(v, columns[c]);
    if (bin && bin.hex.length < bin.len * 2 && edit?.loadCell) {
      const key = `${r}:${c}`;
      binReq.current = key;
      edit
        .loadCell(r, c)
        .then((cell) => binReq.current === key && cell && setFullBin(asBinary(cell, columns[c])))
        .catch(toast.error);
    }
  };

  /** 开始就地编辑；二进制值和多行文本改用值编辑器。initial 是按下的字符，替换原来的内容。 */
  const startEdit = (r: number, c: number, initial?: string) => {
    // 整列的第一行可能已标记删除，直接输入时仍要能修改选区内其余行。
    if (initial !== undefined && multi && bounds && edit?.rowMark(r) === "deleted") {
      r = bounds.r0;
      while (r <= bounds.r1 && edit.rowMark(r) === "deleted") r++;
      if (r > bounds.r1) return;
    }
    if (!canEdit(r, c)) {
      if (initial === undefined) openViewer(r, c);
      return;
    }
    const v = rows[r][c];
    const multiline = typeof v === "string" && v.includes("\n") && initial === undefined && !edit!.choice?.(c);
    if ((v !== null && typeof v === "object") || multiline) {
      openViewer(r, c);
      return;
    }
    const isDefault = edit!.cellMark(r, c) === "default";
    reveal(r, shownPos(c));
    setEditing({ r, c, text: initial ?? (isDefault ? "" : (v ?? "")), dirty: initial !== undefined });
  };

  // 结束编辑时焦点回到表格会触发输入框的 blur，用 ref 保证只处理一次。
  const editRef = useRef(editing);
  editRef.current = editing;
  /** 结束编辑，v 不为 null 时写入；move 是结束后选中格的移动方向。 */
  const closeEdit = (v: EditValue | null, move?: [number, number]) => {
    const cur = editRef.current;
    if (!cur) return;
    editRef.current = null;
    if (v && edit) writeCells(cur.r, cur.c, v);
    setEditing(null);
    box.current?.focus();
    // 改了多个单元格时保留选区，看得到改了哪些。
    if (move && !multi) {
      const r = Math.max(0, Math.min(rows.length - 1, cur.r + move[0]));
      const c = Math.max(0, Math.min(order.length - 1, shownPos(cur.c) + move[1]));
      setSel({ r, c });
      reveal(r, c);
    }
  };
  const endEdit = (commit: boolean, move?: [number, number]) => {
    const cur = editRef.current;
    closeEdit(commit && cur?.dirty ? { t: "text", v: cur.text } : null, move);
  };

  const findSet = useMemo(() => new Set((findHits ?? []).map((h) => `${h.r}\0${h.c}`)), [findHits]);

  useImperativeHandle(ref, () => ({
    select: (r, c, startEditing) => {
      if (!order.length) return;
      const p = shownPos(c);
      setSel({ r, c: p });
      // 新增的行要等下一次渲染才在 rows 里。
      requestAnimationFrame(() => {
        reveal(r, p);
        box.current?.focus();
        if (startEditing) setEditing({ r, c: order[p], text: "", dirty: false });
      });
    },
    show: (r, c) => {
      if (!order.length || r < 0 || r >= rows.length) return;
      const p = shownPos(c);
      setSel({ r, c: p });
      requestAnimationFrame(() => reveal(r, p));
    },
    selected: () => (sel && order[sel.c] !== undefined ? { r: sel.r, c: order[sel.c] } : null),
    selectedRows: (c) => {
      if (!bounds || bounds.c0 !== bounds.c1 || order[bounds.c0] !== c) return [];
      return rangeRows();
    },
    rangeRows,
    scrollBy: (dy) => {
      // 表格变高时浏览器已经把 scrollTop 收回到新的最大值，按滚动事件记下的位置计算才不会多滚。
      if (box.current) box.current.scrollTop = Math.max(0, scroll.top + dy);
    },
  }));

  const onKey = (e: React.KeyboardEvent) => {
    // 对话框和菜单通过 portal 渲染，按键事件仍会冒泡到这里。
    if (e.target !== box.current || !sel || !rows.length || !order.length || editing) return;
    const mod = e.ctrlKey || e.metaKey;
    const col = order[sel.c];
    const key = eventKey(e);
    if (isHotkey(e, km, "copyWithHeader") || key === "Mod-c") {
      e.preventDefault();
      copySelection(key !== "Mod-c");
      return;
    }
    if (key === "Mod-a") {
      e.preventDefault();
      setRange({ a: { r: 0, c: 0 }, f: { r: rows.length - 1, c: order.length - 1 } });
      return;
    }
    if (key === "Mod-v" && edit) {
      e.preventDefault();
      void pasteCells();
      return;
    }
    if (edit) {
      if (isHotkey(e, km, "pickFk")) {
        e.preventDefault();
        if (canPick(sel.r, col)) edit.onPick!(sel.r, col);
        return;
      }
      if (isHotkey(e, km, "deleteRow")) {
        e.preventDefault();
        edit.onDeleteRows(rangeRows());
        return;
      }
      if (isHotkey(e, km, "viewCell")) {
        e.preventDefault();
        openViewer(sel.r, col);
        return;
      }
      if (isHotkey(e, km, "editCell") || key === "Enter") {
        e.preventDefault();
        startEdit(sel.r, col);
        return;
      }
      if (e.key.length === 1 && !mod && !e.altKey) {
        e.preventDefault();
        startEdit(sel.r, col, e.key);
        return;
      }
    }
    const page = Math.max(1, Math.floor((scroll.height - headerHeight) / rowHeight) - 1);
    const moves: Record<string, [number, number]> = {
      ArrowUp: [-1, 0],
      ArrowDown: [1, 0],
      ArrowLeft: [0, -1],
      ArrowRight: [0, 1],
      PageUp: [-page, 0],
      PageDown: [page, 0],
      Home: [0, -order.length],
      End: [0, order.length],
    };
    const m = moves[e.key];
    if (!m) {
      if (e.key === "Enter") {
        e.preventDefault();
        if (onActivate) onActivate(sel.r);
        else openViewer(sel.r, col);
      }
      return;
    }
    e.preventDefault();
    const dr = mod && (e.key === "Home" || e.key === "End") ? (e.key === "Home" ? -rows.length : rows.length) : m[0];
    const r = Math.max(0, Math.min(rows.length - 1, sel.r + dr));
    const c = Math.max(0, Math.min(order.length - 1, sel.c + m[1]));
    setSel({ r, c }, e.shiftKey);
    reveal(r, c);
  };

  const startResize = (i: number, e: React.PointerEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = colWidths[i];
    const move = (ev: PointerEvent) =>
      setWidths((cur) => {
        const next = [...cur];
        next[i] = Math.max(MIN_WIDTH, startW + ev.clientX - startX);
        return next;
      });
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  const isBinaryCell = (r: number, c: number) => !!asBinary(rows[r]?.[c], columns[c]) || BINARY_TYPE.test(columns[c]?.typeName ?? "");
  const binItems = (r: number, c: number): MenuItem[] => {
    if (!edit || !isBinaryCell(r, c)) return [];
    const items: MenuItem[] = [];
    if (canEdit(r, c) && edit.loadFile) items.push({ label: t("grid.loadFile"), icon: <FileUp size={14} />, onClick: () => edit.loadFile!(r, c) });
    if (edit.saveCell && rows[r][c] !== null)
      items.push({ label: t("grid.saveFile"), icon: <FileDown size={14} />, disabled: !edit.canSaveCell?.(r, c), onClick: () => edit.saveCell!(r, c) });
    if (items.length) items[0].divider = true;
    return items;
  };

  const editItems = (r: number, c: number): MenuItem[] => {
    if (!canEdit(r, c)) return binItems(r, c);
    const dk = dateKind(columns[c]?.typeName ?? "", sqlTable?.kind);
    const targets = editTargets(r, c);
    const dateOf = (j: number) => dateKind(columns[j]?.typeName ?? "", sqlTable?.kind);
    const count = (n: number) => (multi ? t("grid.cellCount", { n }) : undefined);
    const setNow = () => {
      const now = new Date();
      writeCells(r, c, (_, j) => {
        const k = dateOf(j);
        return k ? { t: "text", v: sqlDateText(now, k) } : null;
      });
    };
    return [
      { label: t("grid.editValue"), icon: <PencilLine size={14} />, divider: true, hint: count(targets.length), onClick: () => openViewer(r, c) },
      ...(canPick(r, c) ? [{ label: t("fk.pick"), icon: <ListChecks size={14} />, hint: hotkey(km, "pickFk"), onClick: () => edit!.onPick!(r, c) }] : []),
      ...(dk ? [{ label: t("grid.setNow"), icon: <Clock size={14} />, hint: count(targets.filter(([, j]) => dateOf(j)).length), onClick: setNow }] : []),
      { label: t("grid.setNull"), icon: <Eraser size={14} />, hint: count(targets.length), onClick: () => writeCells(r, c, { t: "null" }) },
      { label: t("grid.setEmpty"), hint: count(targets.length), onClick: () => writeCells(r, c, { t: "text", v: "" }) },
      { label: t("grid.setDefault"), hint: count(targets.length), onClick: () => writeCells(r, c, { t: "default" }) },
      ...binItems(r, c),
    ];
  };

  const sortList = Array.isArray(sort) ? sort : sort ? [sort] : [];
  /** 列头的右键菜单，p 为显示位置。 */
  const columnItems = (p: number): MenuItem[] => {
    const ci = order[p];
    if (ci === undefined) return [];
    const name = columns[ci].name;
    const sole = sortList.length === 1 && sortList[0].column === name ? sortList[0] : null;
    const sortItems: MenuItem[] = onSort
      ? [
          { label: t("grid.sortAsc"), icon: <ArrowUp size={14} />, checked: !!sole && !sole.desc, onClick: () => onSort(name, false) },
          { label: t("grid.sortDesc"), icon: <ArrowDown size={14} />, checked: !!sole?.desc, onClick: () => onSort(name, true) },
          { label: t("grid.clearSort"), disabled: !sortList.length, onClick: () => onSort(name, null) },
        ]
      : [];
    return [
      ...sortItems,
      {
        divider: sortItems.length > 0,
        label: t("grid.hideColumn"),
        icon: <EyeOff size={14} />,
        disabled: order.length <= 1,
        onClick: () => setHidden([...lay.hidden, ci].sort((a, b) => a - b)),
      },
      { label: t("grid.showAllColumns"), icon: <Eye size={14} />, disabled: !lay.hidden.length, onClick: () => setHidden([]) },
      { label: t("grid.chooseColumns"), icon: <Columns3 size={14} />, onClick: () => setChoosing(true) },
      { label: t("grid.freezeTo"), icon: <Pin size={14} />, divider: true, disabled: p === nf - 1, onClick: () => saveLayout({ frozenTo: ci }) },
      { label: t("grid.unfreeze"), icon: <PinOff size={14} />, disabled: !nf, onClick: () => saveLayout({ frozenTo: null }) },
      { label: t("grid.copyColumnName"), icon: <TextCursorInput size={14} />, divider: true, onClick: () => copy(columns[ci].name) },
    ];
  };

  const selCol = sel ? order[sel.c] : undefined;
  const cellItems: MenuItem[] =
    menu && menu.col === undefined && sel && bounds && selCol !== undefined
      ? [
          {
            label: t(multi ? "grid.copySelection" : "grid.copyValue"),
            hint: `${MOD}+C`,
            icon: <Copy size={14} />,
            onClick: () => copySelection(false),
          },
          { label: t("grid.copyWithHeader"), hint: hotkey(km, "copyWithHeader"), onClick: () => copySelection(true) },
          { label: t(bounds.r0 === bounds.r1 ? "grid.copyRow" : "grid.copyRows"), icon: <Rows3 size={14} />, onClick: () => copyRows(false) },
          {
            label: t("grid.copyColumnName"),
            icon: <TextCursorInput size={14} />,
            onClick: () => copy(order.slice(bounds.c0, bounds.c1 + 1).map((c) => columns[c].name).join("\t")),
          },
          {
            label: t("grid.copyAs"),
            icon: <ClipboardList size={14} />,
            items: [
              ...(sqlTable
                ? [
                    { label: t("grid.copyAsInsert"), onClick: () => copySelectionAs("insert") },
                    { label: t("grid.copyAsUpdate"), onClick: () => copySelectionAs("update") },
                  ]
                : []),
              { label: "CSV", divider: !!sqlTable, onClick: () => copySelectionAs("csv") },
              { label: "JSON", onClick: () => copySelectionAs("json") },
              { label: "Markdown", onClick: () => copySelectionAs("markdown") },
            ],
          },
          ...(edit ? [{ label: t("grid.paste"), hint: `${MOD}+V`, icon: <ClipboardPaste size={14} />, onClick: () => void pasteCells() }] : []),
          ...(canEdit(sel.r, selCol) ? [] : [{ label: t("grid.viewValue"), divider: true, onClick: () => openViewer(sel.r, selCol) }]),
          ...(cellMenu?.(sel.r, selCol) ?? []),
          ...editItems(sel.r, selCol),
          ...(edit?.menu?.(sel.r, selCol) ?? []),
          ...(onRefresh
            ? [{ divider: true, label: t("common.refresh"), icon: <RefreshCw size={14} />, disabled: refreshing, onClick: onRefresh }]
            : []),
        ]
      : [];
  const menuItems = menu?.col !== undefined ? columnItems(menu.col) : cellItems;

  const font: CSSProperties = { fontSize, fontFamily };
  const lastCol = order.length - 1;
  /** 冻结的列：外层固定在左边并铺上不透明的底色 base，里层再叠上行的底色 tint，看起来和没冻结的列一样。 */
  const freeze = (c: number, node: ReactNode, base: string, tint?: string) =>
    c < nf ? (
      <div key={c} className={cx("sticky z-[1] flex shrink-0", base, c === nf - 1 && "shadow-[3px_0_5px_-3px_rgb(0_0_0/0.25)]")} style={{ left: lefts[c] }}>
        <div className={cx("flex", tint)}>{node}</div>
      </div>
    ) : (
      node
    );
  /** 选中多个单元格编辑时，选区里其他单元格跟着显示正在输入的内容，结束编辑时一起写入。 */
  const previewText = editing?.dirty && multi ? editing.text : null;
  /** 第 r 行第 ci 列（显示位置 c）的单元格。 */
  function renderCell(r: number, row: Cell[], ci: number, c: number, selRow: boolean, mark: RowMark) {
    const col = columns[ci];
    const v = row[ci];
    const cm = edit ? edit.cellMark(r, ci) : cellMark?.(r, ci);
    const preview = previewText !== null && inRange(r, c) && canEdit(r, ci) && !(v !== null && typeof v === "object");
    const changed = !!cm || preview;
    const text = preview ? previewText : cm === "default" ? t("grid.default") : cellText(v, nullText);
    const active = selRow && sel?.c === c;
    const found = findSet.has(`${r}\0${ci}`);
    const currentHit = findCurrent?.r === r && findCurrent?.c === ci;
    if (edit && editing && editing.r === r && editing.c === ci) {
      const choice = edit.choice?.(ci);
      const pickable = !choice && canPick(r, ci);
      const dk = choice ? null : dateKind(col.typeName, sqlTable?.kind);
      const pick = () => {
        endEdit(false);
        edit!.onPick!(r, ci);
      };
      const input = (
        <input
          key={c}
          autoFocus
          // 打开后全选，粘贴或输入时替换原来的值；直接按字符开始编辑时光标留在后面。
          onFocus={(e) => !editing.dirty && e.currentTarget.select()}
          spellCheck={false}
          value={editing.text}
          onChange={(e) => setEditing({ ...editing, text: e.target.value, dirty: true })}
          onKeyDown={(e) => {
            // 所在页面可以查找时，查找快捷键先结束编辑，再交给页面打开查找栏。
            if (findCurrent !== undefined && isHotkey(e, km, "findInPage")) return endEdit(true);
            e.stopPropagation();
            // 保存快捷键和失去焦点一样只结束编辑，不提交。
            if (isHotkey(e, km, "save")) {
              e.preventDefault();
              endEdit(true);
            } else if (choice && (isHotkey(e, km, "pickFk") || e.key === "F4")) {
              e.preventDefault();
              setEditing({ ...editing, open: !editing.open });
            } else if (pickable && isHotkey(e, km, "pickFk")) {
              e.preventDefault();
              pick();
            } else if (e.key === "Enter") {
              e.preventDefault();
              endEdit(true);
            } else if (e.key === "Escape") {
              e.preventDefault();
              endEdit(false);
            } else if (e.key === "Tab") {
              e.preventDefault();
              endEdit(true, [0, e.shiftKey ? -1 : 1]);
            }
          }}
          onBlur={() => endEdit(true)}
          className={cx(
            "border-line/70 bg-surface px-2 outline-2 -outline-offset-2 outline-accent",
            choice || pickable || dk ? "min-w-0 flex-1" : "shrink-0 border-r",
            choice && "self-stretch",
          )}
          style={choice || pickable || dk ? font : { width: colWidths[ci], ...font }}
        />
      );
      if (choice)
        return (
          <ChoiceCell
            key={c}
            choice={choice}
            value={v}
            isDefault={cm === "default"}
            nullText={nullText}
            force={multi}
            open={!!editing.open}
            title={withHotkey(t("grid.pickValue"), km, "pickFk")}
            style={{ width: colWidths[ci] }}
            onOpen={() => setEditing({ ...editing, open: true })}
            onClose={() => setEditing((cur) => (cur ? { ...cur, open: false } : cur))}
            onDone={closeEdit}
          >
            {input}
          </ChoiceCell>
        );
      if (!pickable && !dk) return input;
      return (
        <div key={c} className="flex shrink-0 items-center border-r border-line/70 bg-surface" style={{ width: colWidths[ci] }}>
          {input}
          {dk && (
            <DatePick
              kind={dk}
              className="size-6 rounded-none"
              label={t(dk === "time" ? "filter.pickTime" : "filter.pickDate")}
              // 系统选择器打开时输入框可能已经失焦结束了编辑，这时直接写入。
              onPick={(picked) => (editRef.current ? closeEdit({ t: "text", v: picked }) : writeCells(r, ci, { t: "text", v: picked }))}
            />
          )}
          {pickable && (
            <button
              type="button"
              title={withHotkey(t("fk.pick"), km, "pickFk")}
              className="flex w-6 shrink-0 items-center justify-center self-stretch text-muted hover:bg-line/50 hover:text-ink"
              onMouseDown={(e) => e.preventDefault()}
              onClick={pick}
            >
              <ChevronDown size={13} />
            </button>
          )}
        </div>
      );
    }
    return (
      <div
        key={c}
        onMouseDown={(e) => {
          if (e.button === 0) {
            // 不让浏览器选中文字，拖动时只改单元格选区。
            e.preventDefault();
            box.current?.focus();
            dragSel.current = "cell";
            setSel({ r, c }, e.shiftKey);
          } else if (e.button === 2 && !inRange(r, c)) setSel({ r, c });
        }}
        onMouseEnter={() => dragSel.current === "cell" && setSel({ r, c }, true)}
        onDoubleClick={() => (edit ? startEdit(r, ci) : onActivate ? onActivate(r) : openViewer(r, ci))}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
        className={cx(
          "flex shrink-0 items-center overflow-hidden border-r border-line/70 px-2 whitespace-pre",
          multi && inRange(r, c) && !changed && "bg-accent/12",
          col.numeric && "justify-end",
          !preview && (v === null || cm === "default") && "text-muted italic",
          v !== null && typeof v === "object" && "font-mono text-muted",
          changed && mark !== "new" && "bg-amber-400/20",
          mark === "deleted" && "text-muted line-through",
          active && "outline-2 -outline-offset-2 outline-accent",
          currentHit && "ring-2 ring-inset ring-amber-500",
        )}
        style={{ width: colWidths[ci] }}
      >
        <span className={cx("truncate", found && "rounded-sm bg-amber-300/80 text-ink dark:bg-amber-300/45")}>
          {text.length > DISPLAY_CHARS ? text.slice(0, DISPLAY_CHARS) + "…" : text.replace(/\r?\n/g, "↵")}
        </span>
      </div>
    );
  }

  /** 数据不满一屏时，在最后一行下面补一段空白，让列的分隔线画到底部。 */
  const fillHeight = order.length ? Math.max(0, scroll.height - headerHeight - rows.length * rowHeight) : 0;
  const visible: ReactNode[] = [];
  const addRow = (r: number) => {
    const row = rows[r];
    const selRow = sel?.r === r;
    const mark = edit ? edit.rowMark(r) : rowMark?.(r);
    const rowBg = mark === "new" ? "bg-emerald-500/10" : mark === "deleted" ? "bg-red-500/10" : selRow ? "bg-accent/6" : r % 2 ? "bg-subtle/40" : "";
    visible.push(
      <div
        key={r}
        className={cx("absolute left-0 flex border-b border-line/70", rowBg)}
        style={{ top: headerHeight + r * rowHeight, height: rowHeight, width: total }}
      >
        <div
          className={cx(
            "sticky left-0 z-[1] flex shrink-0 items-center justify-end border-r border-line px-2 text-[11px] tabular-nums",
            mark === "new" ? "bg-emerald-50 text-emerald-600 dark:bg-emerald-950 dark:text-emerald-400" : mark === "deleted" ? "bg-red-50 text-red-600 dark:bg-red-950 dark:text-red-400" : "bg-surface text-muted",
            bounds && r >= bounds.r0 && r <= bounds.r1 && bounds.c0 === 0 && bounds.c1 === lastCol && "font-semibold text-accent",
          )}
          style={{ width: rnWidth }}
          onMouseDown={(e) => {
            if (e.button !== 0 || !order.length) return;
            e.preventDefault();
            box.current?.focus();
            dragSel.current = "row";
            setRange((cur) => ({ a: e.shiftKey && cur ? { r: cur.a.r, c: 0 } : { r, c: 0 }, f: { r, c: lastCol } }));
          }}
          onMouseEnter={() => dragSel.current === "row" && setRange((cur) => cur && { a: cur.a, f: { r, c: lastCol } })}
          onContextMenu={(e) => {
            e.preventDefault();
            e.stopPropagation();
            if (!order.length) return;
            if (!inRange(r, 0)) setRange({ a: { r, c: 0 }, f: { r, c: lastCol } });
            setMenu({ x: e.clientX, y: e.clientY });
          }}
        >
          {mark === "new" ? "+" : rowOffset + r + 1}
        </div>
        {order.map((ci, c) => freeze(c, renderCell(r, row, ci, c, selRow, mark), "bg-surface", rowBg))}
      </div>,
    );
  };
  // 编辑中滚出虚拟窗口时保留这一行，卸载输入框不一定触发 blur。
  const pinned = editing && rows[editing.r] ? editing.r : null;
  if (pinned !== null && pinned < first) addRow(pinned);
  for (let r = first; r < last; r++) addRow(r);
  if (pinned !== null && pinned >= last) addRow(pinned);

  const viewValue = viewing ? rows[viewing.r]?.[viewing.c] : undefined;
  const viewBin = viewing ? asBinary(viewValue, columns[viewing.c]) : null;
  const shownBin = fullBin ?? viewBin;
  const viewEditable = !!viewing && canEdit(viewing.r, viewing.c) && !viewBin && (viewValue === null || typeof viewValue === "string");
  const json = viewEditable ? formatJson(draft) : null;
  /** 枚举、布尔列在值编辑器里用下拉框；SET 仍用文本框。 */
  const viewChoice = viewEditable ? edit!.choice?.(viewing!.c) : null;
  const viewOptions = viewChoice && viewChoice.kind !== "set" ? viewChoice.options : null;
  const saveDraft = () => {
    // 下拉框没改时不写入，免得 NULL 变成空字符串；选中多个单元格时，选了值就写入，其他单元格的值可能不同。
    const untouchedNull = viewValue === null && draft === "" && !touched.current;
    const write = !viewOptions || multi ? !untouchedNull : draft !== (viewValue ?? "");
    if (write) writeCells(viewing!.r, viewing!.c, { t: "text", v: typeof viewValue === "string" ? keepEol(viewValue, draft) : draft });
    closeViewer();
  };
  const setViewNull = () => {
    writeCells(viewing!.r, viewing!.c, { t: "null" });
    closeViewer();
  };
  const viewCount = viewing && multi && canEdit(viewing.r, viewing.c) ? editTargets(viewing.r, viewing.c).length : 0;
  const closeViewer = () => {
    setViewing(null);
    binReq.current = "";
    box.current?.focus();
  };
  const viewerBinButtons = viewing && (
    <>
      {canEdit(viewing.r, viewing.c) && edit?.loadFile && isBinaryCell(viewing.r, viewing.c) && (
        <Button
          icon={<FileUp size={14} />}
          onClick={() => {
            edit.loadFile!(viewing.r, viewing.c);
            closeViewer();
          }}
        >
          {t("grid.loadFile")}
        </Button>
      )}
      {viewBin && edit?.saveCell && (
        <Button icon={<FileDown size={14} />} disabled={!edit.canSaveCell?.(viewing.r, viewing.c)} onClick={() => edit.saveCell!(viewing.r, viewing.c)}>
          {t("grid.saveFile")}
        </Button>
      )}
    </>
  );

  return (
    <div
      ref={box}
      tabIndex={0}
      onKeyDown={onKey}
      onScroll={(e) => {
        const top = e.currentTarget.scrollTop;
        setScroll((s) => (s.top === top ? s : { ...s, top }));
      }}
      className="relative min-h-0 flex-1 overflow-auto bg-surface outline-none selectable"
      style={font}
    >
      <div className="relative" style={{ width: total, height: headerHeight + rows.length * rowHeight + fillHeight }}>
        <div className="sticky top-0 z-[2] flex border-b border-line bg-subtle" style={{ height: headerHeight, width: total }}>
          <div className="sticky left-0 z-[1] flex shrink-0 border-r border-line bg-subtle" style={{ width: rnWidth }}>
            {columns.length > 0 && (
              <button
                type="button"
                title={lay.hidden.length ? t("grid.columnsHidden", { n: lay.hidden.length }) : t("grid.chooseColumns")}
                className={cx("flex flex-1 items-center justify-center hover:bg-line/50", lay.hidden.length ? "text-accent" : "text-muted hover:text-ink")}
                onClick={() => setChoosing(true)}
              >
                <Columns3 size={13} />
              </button>
            )}
          </div>
          {order.map((i, c) => {
            const col = columns[i];
            const sortIdx = sortList.findIndex((s) => s.column === col.name);
            const sorted = sortIdx >= 0 ? sortList[sortIdx] : null;
            const picked = colSelected(c);
            const warning = columnWarning?.(i);
            const label = col.typeName ? `${col.name} · ${col.typeName}` : col.name;
            return freeze(
              c,
              <div
                key={c}
                title={warning ? `${label}\n${warning}` : label}
                onMouseDown={(e) => {
                  if (e.button !== 0 || !rows.length) return;
                  e.preventDefault();
                  box.current?.focus();
                  dragSel.current = "col";
                  // 整列选中时当前单元格在第一行，直接输入时在这里编辑。
                  const end = rows.length - 1;
                  setRange((cur) => ({ a: e.shiftKey && cur ? { r: end, c: cur.a.c } : { r: end, c }, f: { r: 0, c } }));
                }}
                onMouseEnter={() => dragSel.current === "col" && setRange((cur) => cur && { a: cur.a, f: { r: 0, c } })}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  if (rows.length && !colSelected(c)) setRange({ a: { r: rows.length - 1, c }, f: { r: 0, c } });
                  setMenu({ x: e.clientX, y: e.clientY, col: c });
                }}
                className={cx(
                  "relative flex shrink-0 items-center gap-1 border-r border-line px-2 font-medium select-none hover:bg-line/50",
                  col.numeric && "justify-end",
                  warning && "text-amber-600 dark:text-amber-400",
                  picked && "font-semibold text-accent",
                )}
                style={{ width: colWidths[i] }}
              >
                {c === nf - 1 && <Pin size={11} className="shrink-0 text-muted" />}
                <span className="truncate">{col.name}</span>
                {columnIcon?.(i)}
                {sorted && (
                  <span className="flex shrink-0 items-center text-accent">
                    {sorted.desc ? <ArrowDown size={12} /> : <ArrowUp size={12} />}
                    {sortList.length > 1 && <span className="text-[10px] leading-none font-semibold tabular-nums">{sortIdx + 1}</span>}
                  </span>
                )}
                <span
                  className="absolute inset-y-0 -right-1 z-[1] w-2 cursor-col-resize"
                  onPointerDown={(e) => startResize(i, e)}
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={(e) => e.stopPropagation()}
                  onDoubleClick={() => setWidths((cur) => cur.map((w, j) => (j === i ? autoWidths([col], rows.map((r) => [r[i]]), charWidth, nullText)[0] : w)))}
                />
              </div>,
              "bg-subtle",
            );
          })}
        </div>
        {visible}
        {fillHeight > 0 && (
          <div className="absolute left-0 flex" style={{ top: headerHeight + rows.length * rowHeight, height: fillHeight, width: total }}>
            <div className="sticky left-0 z-[1] shrink-0 border-r border-line bg-surface" style={{ width: rnWidth }} />
            {order.map((ci, c) => freeze(c, <div key={c} className="shrink-0 border-r border-line/70" style={{ width: colWidths[ci] }} />, "bg-surface"))}
          </div>
        )}
      </div>
      <ContextMenu at={menu} items={menuItems} onClose={() => setMenu(null)} />
      <ColumnsDialog
        open={choosing}
        columns={columns}
        hidden={lay.hidden}
        onChange={setHidden}
        onClose={() => {
          setChoosing(false);
          box.current?.focus();
        }}
      />
      <Dialog
        open={!!viewing}
        onClose={closeViewer}
        title={viewing ? `${columns[viewing.c]?.name ?? ""}${viewCount > 1 ? ` · ${t("grid.cellCount", { n: viewCount })}` : ""}` : ""}
        width="max-w-2xl"
        footer={
          viewEditable ? (
            <>
              <Button icon={<Eraser size={14} />} onClick={setViewNull}>
                {t("grid.setNull")}
              </Button>
              <Button icon={<Braces size={14} />} disabled={!json || json === draft} onClick={() => json && setDraft(json)}>
                {t("grid.formatJson")}
              </Button>
              <Button icon={<Copy size={14} />} onClick={() => copy(draft)}>
                {t("common.copy")}
              </Button>
              {viewerBinButtons}
              <span className="flex-1" />
              <Button onClick={closeViewer}>{t("common.cancel")}</Button>
              <Button variant="primary" onClick={saveDraft}>
                {t("common.save")}
              </Button>
            </>
          ) : (
            <>
              {viewBin && canEdit(viewing!.r, viewing!.c) && (
                <Button icon={<Eraser size={14} />} onClick={setViewNull}>
                  {t("grid.setNull")}
                </Button>
              )}
              <Button
                icon={<Copy size={14} />}
                onClick={() => (shownBin ? copy(`0x${shownBin.hex}`) : viewValue !== undefined && copy(cellCopyText(viewValue)))}
              >
                {t("grid.copyValue")}
              </Button>
              {viewerBinButtons}
              <span className="flex-1" />
              <Button variant="primary" onClick={closeViewer}>
                {t("common.close")}
              </Button>
            </>
          )
        }
      >
        {viewOptions ? (
          <div className="mb-2">
            <Select
              value={draft}
              searchPlaceholder={viewOptions.length > 8 ? t("choice.search") : undefined}
              emptyText={t("choice.none")}
              options={[
                ...(viewOptions.includes(draft) ? [] : [{ value: draft, label: viewValue === null && !draft ? nullText : draft }]),
                ...viewOptions.map((o, i) => ({ value: o, label: o, sub: viewChoice!.kind === "bool" ? (i === 0 ? "true" : "false") : undefined })),
              ]}
              onChange={setDraft}
            />
          </div>
        ) : viewEditable ? (
          <textarea
            autoFocus
            spellCheck={false}
            value={draft}
            placeholder={viewValue === null ? nullText : undefined}
            onChange={(e) => {
              touched.current = true;
              setDraft(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                saveDraft();
              }
            }}
            className="mb-2 h-[50vh] w-full resize-none rounded-lg border border-line bg-subtle/40 p-3 font-mono text-[13px] outline-none focus:border-accent"
          />
        ) : shownBin ? (
          <HexView hex={shownBin.hex} len={shownBin.len} />
        ) : (
          <pre className="selectable mb-2 max-h-[60vh] overflow-auto rounded-lg border border-line bg-subtle/40 p-3 font-mono text-[13px] break-all whitespace-pre-wrap">
            {viewValue !== undefined && (viewValue === null ? nullText : typeof viewValue === "string" ? viewValue : cellText(viewValue, nullText))}
          </pre>
        )}
      </Dialog>
    </div>
  );
});
