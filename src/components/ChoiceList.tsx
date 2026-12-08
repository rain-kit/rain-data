import { Check } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from "react";
import { createPortal } from "react-dom";
import { useI18n } from "../lib/i18n";
import { Button, cx, Input, useDismiss } from "./ui";

export interface ChoiceItem {
  key: string;
  label: string;
  /** 右侧的说明（例如布尔值的 true、false）。 */
  hint?: string;
  /** NULL、默认值这类特殊项，灰色斜体显示。 */
  special?: boolean;
}

interface PopupProps {
  anchor: RefObject<HTMLElement | null>;
  items: ChoiceItem[];
  /** 单选时当前的项，多选时勾选的项。 */
  selected: string[];
  multi?: boolean;
  /** 打开时搜索框里的文字（例如开始编辑时按下的字符）。 */
  initialQuery?: string;
  /** false 时不显示搜索框，焦点留在原来的输入框里，上下键、回车、Tab 在窗口上接管。 */
  search?: boolean;
  /** 单选：选中一项；按 Tab 选中时 viaTab 为 true。 */
  onPick?: (key: string, viaTab: boolean) => void;
  /** 多选：确定勾选的项，按 items 的顺序。 */
  onConfirm?: (keys: string[]) => void;
  onClose: () => void;
}

/** 贴在 anchor 下方的选项列表，带搜索框；单选时点一项就选中，多选时勾选后按确定。 */
export function ChoicePopup({ anchor, items, selected, multi, initialQuery = "", search: withSearch = true, onPick, onConfirm, onClose }: PopupProps) {
  const { t } = useI18n();
  const menu = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState(initialQuery);
  const [checked, setChecked] = useState(() => new Set(selected));
  const q = query.trim().toLowerCase();
  const shown = q ? items.filter((it) => it.label.toLowerCase().includes(q)) : items;
  const [active, setActive] = useState(() => Math.max(0, q ? 0 : items.findIndex((it) => selected.includes(it.key))));
  // 量好尺寸之前先透明放在左上角。不能用 visibility: hidden，那样搜索框拿不到焦点，键盘选不了值。
  const [style, setStyle] = useState<CSSProperties>({ top: 0, left: 0, opacity: 0, pointerEvents: "none" });
  const search = useRef<HTMLInputElement>(null);

  useLayoutEffect(() => {
    search.current?.focus({ preventScroll: true });
    const a = anchor.current?.getBoundingClientRect();
    const m = menu.current?.getBoundingClientRect();
    if (!a || !m) return;
    let top = a.bottom + 2;
    if (top + m.height > window.innerHeight - 8 && a.top - m.height - 2 >= 8) top = a.top - m.height - 2;
    const left = Math.max(8, Math.min(a.left, window.innerWidth - m.width - 8));
    setStyle({ top, left, minWidth: Math.max(a.width, 160) });
  }, []);
  useLayoutEffect(() => {
    menu.current?.querySelector(`[data-idx="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  useDismiss(true, menu, onClose, anchor);

  const toggle = (key: string) =>
    setChecked((cur) => {
      const next = new Set(cur);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  const confirm = () => onConfirm?.(items.filter((it) => checked.has(it.key)).map((it) => it.key));
  const choose = (i: number, viaTab = false) => {
    const it = shown[i];
    if (!it) return;
    if (multi) toggle(it.key);
    else onPick?.(it.key, viaTab);
  };

  /** 处理了这个键时返回 true。 */
  const handleKey = (e: KeyboardEvent | React.KeyboardEvent) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (shown.length) setActive((a) => (a + (e.key === "ArrowDown" ? 1 : -1) + shown.length) % shown.length);
    } else if (e.key === "Enter") {
      if (multi && (e.ctrlKey || e.metaKey)) confirm();
      else choose(active);
    } else if (e.key === "Tab" && !multi) {
      choose(active, true);
    } else return false;
    e.preventDefault();
    return true;
  };
  const onKey = (e: React.KeyboardEvent) => {
    e.stopPropagation();
    handleKey(e);
  };
  const keyRef = useRef(handleKey);
  keyRef.current = handleKey;
  useEffect(() => {
    if (withSearch) return;
    const onWindowKey = (e: KeyboardEvent) => {
      if (keyRef.current(e)) e.stopPropagation();
    };
    window.addEventListener("keydown", onWindowKey, true);
    return () => window.removeEventListener("keydown", onWindowKey, true);
  }, [withSearch]);

  return createPortal(
    <div
      ref={menu}
      style={style}
      // 没有搜索框时不让列表抢走焦点，原来的输入框失焦会结束编辑。
      onMouseDown={withSearch ? undefined : (e) => e.preventDefault()}
      className="fixed z-50 flex max-h-80 w-max max-w-[min(24rem,calc(100vw-16px))] animate-pop flex-col rounded-xl border border-line bg-surface p-1 shadow-xl"
    >
      {withSearch && (
        <div className="p-1 pb-1.5">
          <Input
            ref={search}
            className="h-7.5 text-[13px]"
            value={query}
            placeholder={t("choice.search")}
            onChange={(e) => {
              setQuery(e.target.value);
              setActive(0);
            }}
            onKeyDown={onKey}
          />
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto">
        {shown.map((it, i) => {
          const on = multi ? checked.has(it.key) : selected.includes(it.key);
          return (
            <button
              key={it.key}
              type="button"
              data-idx={i}
              onMouseMove={() => i !== active && setActive(i)}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => choose(i)}
              className={cx(
                "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] text-ink",
                i === active && "bg-subtle",
                on && !multi && "font-medium",
              )}
            >
              {multi && (
                <span
                  className={cx(
                    "flex size-3.5 shrink-0 items-center justify-center rounded-[3px] border",
                    on ? "border-accent bg-accent text-white" : "border-muted/50",
                  )}
                >
                  {on && <Check size={10} strokeWidth={3} />}
                </span>
              )}
              <span className={cx("min-w-0 flex-1 truncate whitespace-pre", it.special && "text-muted italic")}>{it.label}</span>
              {it.hint && <span className="shrink-0 font-mono text-[11px] text-muted">{it.hint}</span>}
              {!multi && <span className="flex w-4 shrink-0 justify-center text-accent">{on && <Check size={14} />}</span>}
            </button>
          );
        })}
        {!shown.length && <div className="px-2.5 py-4 text-center text-xs text-muted">{t("choice.none")}</div>}
      </div>
      {multi && (
        <div className="mt-1 flex items-center justify-end gap-1.5 border-t border-line px-1 pt-1.5 pb-0.5">
          <Button size="sm" variant="ghost" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button size="sm" variant="primary" onClick={confirm}>
            {t("common.confirm")}
          </Button>
        </div>
      )}
    </div>,
    document.body,
  );
}

/** 多选下拉框：显示勾选的值，点开后在列表里勾选。 */
export function MultiSelect({
  options,
  value,
  placeholder,
  onChange,
  className,
}: {
  options: string[];
  value: string[];
  placeholder?: string;
  onChange: (v: string[]) => void;
  className?: string;
}) {
  const anchor = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  // 不在选项里的旧值也列出来，不会被悄悄去掉。
  const all = [...options, ...value.filter((v) => !options.includes(v))];
  return (
    <>
      <button
        ref={anchor}
        type="button"
        title={value.join(", ")}
        onClick={() => setOpen((v) => !v)}
        className={cx(
          "flex h-7.5 w-full items-center rounded-md border bg-surface px-2.5 text-left font-mono text-[13px] outline-none",
          open ? "border-accent ring-2 ring-accent/15" : "border-line",
          className,
        )}
      >
        <span className={cx("min-w-0 flex-1 truncate", !value.length && "font-sans text-muted/60")}>{value.length ? value.join(", ") : placeholder}</span>
      </button>
      {open && (
        <ChoicePopup
          anchor={anchor}
          multi
          items={all.map((v) => ({ key: v, label: v }))}
          selected={value}
          onConfirm={(keys) => {
            onChange(keys);
            setOpen(false);
          }}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}
