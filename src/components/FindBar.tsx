import { ChevronDown, ChevronUp, Highlighter, Search, X } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from "react";
import { cellText } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap, withHotkey } from "../lib/keys";
import { useToast } from "../lib/store";
import type { Cell, EditValue } from "../lib/types";
import type { GridHandle } from "./ResultGrid";
import { Button, cx, IconButton, Menu } from "./ui";

const HISTORY_KEY = "table.findHistory";
const HISTORY_MAX = 15;
const HIGHLIGHT_KEY = "table.findHighlightAll";

export type FindHit = { r: number; c: number };

interface FindOptions {
  /** 所在的标签正在显示；只有这时才响应快捷键。 */
  active: boolean;
  rows: Cell[][];
  /** 参与查找的列（列下标）。 */
  cols: number[];
  grid: RefObject<GridHandle | null>;
  /** 记录表单正在显示的行；显示表格时为 null。 */
  form: number | null;
  setForm: (r: number) => void;
  /** 每次重新读取数据时换一个值，查找从选中的单元格重新开始。 */
  reload: unknown;
  /** 当前视图不能查找时为 true，查找栏收起。 */
  disabled?: boolean;
  /** 传入时可以替换：只替换 replaceable 的单元格，修改经 onEdit 暂存。 */
  replace?: { replaceable: (h: FindHit) => boolean; onEdit: (r: number, c: number, v: EditValue) => void };
}

/**
 * 表格的页内查找：Ctrl+F 在底部栏上方打开查找栏，只查当前页已经载入的数据，不访问数据库。
 * 标签正在显示时，焦点在主界面任何地方按快捷键都有效。
 * 返回给表格的高亮、给记录表单的高亮列、底部栏的开关按钮和查找栏本身。
 */
export function useGridFind({ active, rows, cols, grid, form, setForm, reload, disabled, replace }: FindOptions) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [matchCase, setMatchCase] = useState(false);
  const [highlightAll, setHighlightAll] = useState(() => localStorage.getItem(HIGHLIGHT_KEY) !== "0");
  const [index, setIndex] = useState(0);
  const [replaceOpen, setReplaceOpen] = useState(false);
  const [replaceText, setReplaceText] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  /** 替换后要跳到的单元格：替换前的下一个匹配。 */
  const replaceNext = useRef<FindHit | null>(null);
  const shown = open && !disabled;
  const needle = shown ? query.trim() : "";

  const hits = useMemo(() => {
    if (!needle) return [] as FindHit[];
    const n = matchCase ? needle : needle.toLocaleLowerCase();
    const out: FindHit[] = [];
    for (let r = 0; r < rows.length; r++) {
      const row = rows[r];
      for (const c of cols) {
        const v = row[c];
        if (v === null || v === undefined) continue;
        const raw = cellText(v, "");
        if (raw && (matchCase ? raw : raw.toLocaleLowerCase()).includes(n)) out.push({ r, c });
      }
    }
    return out;
  }, [rows, cols, needle, matchCase]);
  const at = hits.length ? Math.min(index, hits.length - 1) : 0;
  const current = hits[at] ?? null;

  const formRef = useRef(form);
  formRef.current = form;
  const reveal = (h: FindHit) => {
    if (formRef.current !== null) setForm(h.r);
    else grid.current?.show(h.r, h.c);
  };
  const step = (dir: 1 | -1) => {
    if (!hits.length) return;
    const i = (at + dir + hits.length) % hits.length;
    setIndex(i);
    reveal(hits[i]);
  };

  // 查找文字、大小写、查找的列变了或重新读取了数据才跳转；改单元格只更新高亮，不抢走正在编辑的格子。
  const jumpKey = `${needle}\0${matchCase ? 1 : 0}\0${cols.join(",")}`;
  const jumped = useRef<{ key: string; reload: unknown }>({ key: "", reload: undefined });
  useEffect(() => {
    const changed = jumped.current.key !== jumpKey || jumped.current.reload !== reload;
    jumped.current = { key: jumpKey, reload };
    if (!needle || !hits.length) {
      setIndex(0);
      return;
    }
    if (!changed) {
      const next = replaceNext.current;
      replaceNext.current = null;
      const i = next ? hits.findIndex((h) => h.r === next.r && h.c === next.c) : -1;
      if (i >= 0) {
        setIndex(i);
        reveal(hits[i]);
        return;
      }
      setIndex((i) => {
        const cur = hits[Math.min(i, hits.length - 1)];
        const stay = hits.findIndex((h) => cur && h.r === cur.r && h.c === cur.c);
        return stay >= 0 ? stay : Math.min(i, hits.length - 1);
      });
      return;
    }
    const sel = formRef.current !== null ? { r: formRef.current, c: -1 } : grid.current?.selected();
    let i = -1;
    if (sel) {
      i = hits.findIndex((h) => h.r === sel.r && h.c === sel.c);
      if (i < 0) i = hits.findIndex((h) => h.r > sel.r || (h.r === sel.r && h.c > sel.c));
    }
    if (i < 0) i = 0;
    setIndex(i);
    reveal(hits[i]);
  }, [hits, jumpKey, reload]);

  const openFind = () => {
    setOpen(true);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  };
  /** 关掉查找栏，焦点回到表格里选中的单元格。 */
  const closeFind = () => {
    setOpen(false);
    const cell = formRef.current === null ? grid.current?.selected() : null;
    if (cell) grid.current?.select(cell.r, cell.c);
  };

  // 查找栏占的高度变了，表格跟着滚动同样的距离，原来在最下面的行不被挡住。
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    let last = el.offsetHeight;
    const ro = new ResizeObserver(() => {
      const h = el.offsetHeight;
      if (h !== last) grid.current?.scrollBy(h - last);
      last = h;
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const replaced = (h: FindHit) => {
    const re = new RegExp(needle.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), matchCase ? "g" : "gi");
    return (rows[h.r][h.c] as string).replace(re, () => replaceText);
  };
  const canReplace = (h: FindHit) => typeof rows[h.r]?.[h.c] === "string" && !!replace?.replaceable(h);
  const replaceCurrent = () => {
    if (!current || !replace) return;
    if (!canReplace(current)) return toast.error(t("table.replaceLocked"));
    const v = replaced(current);
    if (v === rows[current.r][current.c]) return step(1);
    replaceNext.current = hits.length > 1 ? hits[(at + 1) % hits.length] : null;
    replace.onEdit(current.r, current.c, { t: "text", v });
  };
  const replaceAll = () => {
    if (!replace) return;
    let done = 0;
    let skipped = 0;
    for (const h of hits) {
      if (!canReplace(h)) {
        skipped++;
        continue;
      }
      const v = replaced(h);
      if (v === rows[h.r][h.c]) continue;
      replace.onEdit(h.r, h.c, { t: "text", v });
      done++;
    }
    if (!done) return toast.error(t("table.replaceLocked"));
    toast.success(skipped ? t("table.replacedSkip", { n: done, skipped }) : t("table.replaced", { n: done }));
  };

  /** Ctrl+F 打开查找栏，F3、Shift+F3 跳到下一个、上一个匹配。焦点在 SQL 编辑器里时由编辑器先处理，打开着对话框时不处理。 */
  const onKey = (e: KeyboardEvent) => {
    if (e.defaultPrevented || disabled || document.querySelector('[role="dialog"]')) return;
    if (isHotkey(e, km, "findInPage")) {
      e.preventDefault();
      openFind();
    } else if (needle && (isHotkey(e, km, "findNext") || isHotkey(e, km, "findPrev"))) {
      if ((e.target as HTMLElement).closest("textarea, [contenteditable='true']")) return;
      e.preventDefault();
      step(isHotkey(e, km, "findPrev") ? -1 : 1);
    }
  };
  // 监听整个窗口：刚打开标签、焦点在对象树或工具栏上时也能用。
  const keyRef = useRef(onKey);
  keyRef.current = onKey;
  useEffect(() => {
    if (!active) return;
    const fn = (e: KeyboardEvent) => keyRef.current(e);
    window.addEventListener("keydown", fn);
    return () => window.removeEventListener("keydown", fn);
  }, [active]);

  const button: ReactNode = (
    <IconButton
      label={withHotkey(t("table.find"), km, "findInPage")}
      size="sm"
      disabled={disabled}
      className={cx(shown && "bg-subtle text-ink")}
      onClick={() => (shown ? closeFind() : openFind())}
    >
      <Search size={14} />
    </IconButton>
  );

  const bar: ReactNode = (
    <div ref={box} className="shrink-0">
      {shown && (
        <FindBar
          inputRef={inputRef}
          query={query}
          onQuery={setQuery}
          matchCase={matchCase}
          onMatchCase={setMatchCase}
          highlightAll={highlightAll}
          onHighlightAll={(on) => {
            setHighlightAll(on);
            localStorage.setItem(HIGHLIGHT_KEY, on ? "1" : "0");
          }}
          total={hits.length}
          index={at}
          onStep={step}
          onClose={closeFind}
          replace={
            replace
              ? { open: replaceOpen, onOpen: setReplaceOpen, text: replaceText, onText: setReplaceText, onReplace: replaceCurrent, onReplaceAll: replaceAll }
              : undefined
          }
        />
      )}
    </div>
  );

  return {
    /** 传给 ResultGrid 的 findHits、findCurrent。 */
    grid: { findHits: needle && highlightAll ? hits : undefined, findCurrent: needle ? current : null },
    /** 记录表单里当前匹配所在的列。 */
    formHighlight: form !== null && current?.r === form ? current.c : undefined,
    button,
    bar,
  };
}

function loadHistory(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(HISTORY_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string").slice(0, HISTORY_MAX) : [];
  } catch {
    return [];
  }
}

interface Props {
  inputRef: RefObject<HTMLInputElement | null>;
  query: string;
  onQuery: (v: string) => void;
  matchCase: boolean;
  onMatchCase: (v: boolean) => void;
  highlightAll: boolean;
  onHighlightAll: (v: boolean) => void;
  total: number;
  /** 当前匹配的下标，从 0 开始。 */
  index: number;
  onStep: (dir: 1 | -1) => void;
  onClose: () => void;
  /** 不传时不显示替换。 */
  replace?: {
    open: boolean;
    onOpen: (v: boolean) => void;
    text: string;
    onText: (v: string) => void;
    /** 替换当前匹配的单元格并跳到下一个。 */
    onReplace: () => void;
    onReplaceAll: () => void;
  };
}

/** 表格底部的查找栏：在当前页已加载的数据里查找和替换，查找记录保存在本机。 */
function FindBar({ inputRef, query, onQuery, matchCase, onMatchCase, highlightAll, onHighlightAll, total, index, onStep, onClose, replace }: Props) {
  const { t } = useI18n();
  const km = useKeymap();
  const id = useId();
  const [history, setHistory] = useState(loadHistory);
  const needle = query.trim();

  const remember = () => {
    if (!needle) return;
    setHistory((h) => {
      const next = [needle, ...h.filter((x) => x !== needle)].slice(0, HISTORY_MAX);
      localStorage.setItem(HISTORY_KEY, JSON.stringify(next));
      return next;
    });
  };
  const step = (dir: 1 | -1) => {
    remember();
    onStep(dir);
  };
  const clearHistory = () => {
    localStorage.removeItem(HISTORY_KEY);
    setHistory([]);
  };
  const escape = (e: React.KeyboardEvent) => {
    if (e.key !== "Escape") return false;
    e.preventDefault();
    e.stopPropagation();
    onClose();
    return true;
  };

  const input = "h-full min-w-0 flex-1 bg-transparent px-2 text-ink outline-none placeholder:text-muted/70";
  const box = "flex h-6 w-64 shrink-0 items-center rounded-md border border-line bg-surface focus-within:border-accent";
  const label = "flex w-[5.5rem] shrink-0 items-center gap-1 text-muted";

  return (
    <div className="shrink-0 border-t border-line bg-subtle/40 text-xs">
      <div className="flex h-9 min-w-0 items-center gap-1.5 pr-3 pl-1.5">
        <IconButton label={t("table.findClose")} size="sm" onClick={onClose}>
          <X size={14} />
        </IconButton>
        <label htmlFor={`${id}-find`} className={label} title={t("table.findHint")}>
          <Search size={13} className="shrink-0" />
          <span className="truncate">{t("table.findLabel")}</span>
        </label>
        <div className={box}>
          <input
            id={`${id}-find`}
            ref={inputRef}
            value={query}
            onChange={(e) => onQuery(e.target.value)}
            onKeyDown={(e) => {
              if (escape(e)) return;
              if (e.key === "Enter") {
                e.preventDefault();
                step(e.shiftKey ? -1 : 1);
              }
            }}
            placeholder={t("table.findPlaceholder")}
            spellCheck={false}
            autoComplete="off"
            className={input}
          />
          <Menu
            align="end"
            panelClassName="max-w-80"
            items={[
              ...history.map((h) => ({ label: h, checked: h === needle, onClick: () => onQuery(h) })),
              { label: t("table.findHistoryClear"), divider: true, onClick: clearHistory },
            ]}
            trigger={(open, isOpen) => (
              <button
                type="button"
                tabIndex={-1}
                title={t("table.findHistory")}
                aria-label={t("table.findHistory")}
                disabled={!history.length}
                onClick={open}
                className="flex h-6 w-5 shrink-0 items-center justify-center text-muted hover:text-ink disabled:opacity-40"
              >
                <ChevronDown size={13} className={cx("transition-transform", isOpen && "rotate-180")} />
              </button>
            )}
          />
        </div>
        <span className={cx("w-16 shrink-0 truncate tabular-nums", needle && !total ? "text-amber-600 dark:text-amber-400" : "text-muted")}>
          {needle ? (total ? t("table.findCount", { index: index + 1, total }) : t("table.findNone")) : ""}
        </span>
        <Button size="sm" variant="secondary" icon={<ChevronUp size={14} />} title={withHotkey(t("table.findPrev"), km, "findPrev")} disabled={!total} onClick={() => step(-1)}>
          {t("table.findPrev")}
        </Button>
        <Button size="sm" variant="secondary" icon={<ChevronDown size={14} />} title={withHotkey(t("table.findNext"), km, "findNext")} disabled={!total} onClick={() => step(1)}>
          {t("table.findNext")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          icon={<Highlighter size={13} />}
          aria-pressed={highlightAll}
          className={cx(highlightAll && "bg-accent/10 text-accent hover:bg-accent/15")}
          onClick={() => onHighlightAll(!highlightAll)}
        >
          {t("table.findHighlightAll")}
        </Button>
        <label className="flex shrink-0 cursor-pointer items-center gap-1.5 text-muted select-none">
          <input type="checkbox" className="size-3.5 accent-accent" checked={matchCase} onChange={(e) => onMatchCase(e.target.checked)} />
          {t("table.findMatchCase")}
        </label>
        <span className="min-w-0 flex-1" />
        {replace && (
          <label className="flex shrink-0 cursor-pointer items-center gap-1.5 text-muted select-none">
            <input type="checkbox" className="size-3.5 accent-accent" checked={replace.open} onChange={(e) => replace.onOpen(e.target.checked)} />
            {t("table.replace")}
          </label>
        )}
      </div>
      {replace?.open && (
        <div className="flex h-9 min-w-0 items-center gap-1.5 border-t border-line/60 pr-3 pl-1.5">
          <span className="size-7 shrink-0" />
          <label htmlFor={`${id}-replace`} className={label}>
            <span className="size-[13px] shrink-0" />
            <span className="truncate">{t("table.replaceLabel")}</span>
          </label>
          <div className={box}>
            <input
              id={`${id}-replace`}
              value={replace.text}
              onChange={(e) => replace.onText(e.target.value)}
              onKeyDown={(e) => {
                if (escape(e)) return;
                if (e.key === "Enter") {
                  e.preventDefault();
                  remember();
                  replace.onReplace();
                }
              }}
              spellCheck={false}
              autoComplete="off"
              className={input}
            />
          </div>
          <span className="w-16 shrink-0" />
          <Button
            size="sm"
            variant="secondary"
            disabled={!total}
            onClick={() => {
              remember();
              replace.onReplace();
            }}
          >
            {t("table.replaceOne")}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={!total}
            onClick={() => {
              remember();
              replace.onReplaceAll();
            }}
          >
            {t("table.replaceAll")}
          </Button>
        </div>
      )}
    </div>
  );
}
