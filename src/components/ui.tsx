import { Check, ChevronDown, ChevronRight, Eye, EyeOff, X } from "lucide-react";
import {
  forwardRef,
  Fragment,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type CSSProperties,
  type InputHTMLAttributes,
  type ReactNode,
  type RefObject,
  type TextareaHTMLAttributes,
} from "react";
import { createPortal } from "react-dom";
import { useI18n } from "../lib/i18n";

export const cx = (...c: (string | false | null | undefined)[]) => c.filter(Boolean).join(" ");

// ---------- 按钮 ----------

type Variant = "primary" | "success" | "secondary" | "ghost" | "danger";

const variants: Record<Variant, string> = {
  primary: "bg-accent text-white hover:bg-accent-hover shadow-sm",
  success: "bg-emerald-600 text-white hover:bg-emerald-700 shadow-sm",
  secondary: "bg-surface border border-line hover:bg-subtle text-ink",
  ghost: "hover:bg-subtle text-ink",
  danger: "bg-red-600 text-white hover:bg-red-700 shadow-sm",
};

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: Variant;
  size?: "sm" | "md";
  icon?: ReactNode;
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "secondary", size = "md", icon, className, children, ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      className={cx(
        "inline-flex items-center justify-center gap-1.5 rounded-lg font-medium whitespace-nowrap transition-colors",
        "disabled:opacity-50 disabled:pointer-events-none focus-visible:outline-2 focus-visible:outline-accent/60",
        size === "sm" ? "h-7 px-2.5 text-xs" : "h-8.5 px-3.5 text-sm",
        variants[variant],
        className,
      )}
      {...rest}
    >
      {icon}
      {children}
    </button>
  );
});

interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
  size?: "sm" | "md";
  tone?: "default" | "danger";
}

export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { label, size = "md", tone = "default", className, children, ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      title={label}
      aria-label={label}
      className={cx(
        "inline-flex items-center justify-center rounded-lg text-muted transition-colors disabled:opacity-40 disabled:pointer-events-none",
        size === "sm" ? "size-7" : "size-8",
        tone === "danger" ? "hover:bg-red-500/10 hover:text-red-600" : "hover:bg-subtle hover:text-ink",
        className,
      )}
      {...rest}
    >
      {children}
    </button>
  );
});

// ---------- 表单 ----------

export function Field({
  label,
  extra,
  hint,
  error,
  className,
  children,
}: {
  label?: ReactNode;
  extra?: ReactNode;
  hint?: ReactNode;
  error?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={cx("flex flex-col gap-1 min-w-0", className)}>
      {(label || extra) && (
        <div className="flex items-center justify-between gap-2">
          {label && <span className="text-xs font-medium text-muted">{label}</span>}
          {extra}
        </div>
      )}
      {children}
      {error ? (
        <span className="text-xs text-red-600 dark:text-red-400">{error}</span>
      ) : hint ? (
        <span className="text-xs text-muted">{hint}</span>
      ) : null}
    </div>
  );
}

interface InputProps extends InputHTMLAttributes<HTMLInputElement> {
  invalid?: boolean;
  mono?: boolean;
  suffix?: ReactNode;
}

const fieldBase =
  "w-full rounded-lg border bg-surface text-ink outline-none transition-colors placeholder:text-muted/60 disabled:opacity-60";

const inputBase = cx(
  "h-8.5 px-2.5 text-sm focus:border-accent focus:ring-3 focus:ring-accent/15",
  fieldBase,
);

export const Input = forwardRef<HTMLInputElement, InputProps>(function Input(
  { invalid, mono, suffix, className, ...rest },
  ref,
) {
  const input = (
    <input
      ref={ref}
      spellCheck={false}
      autoComplete="off"
      className={cx(
        inputBase,
        invalid ? "border-red-500 focus:border-red-500 focus:ring-red-500/15" : "border-line",
        mono && "font-mono text-[13px]",
        suffix ? "pr-9" : "",
        className,
      )}
      {...rest}
    />
  );
  if (!suffix) return input;
  return (
    <div className="relative">
      {input}
      <div className="absolute inset-y-0 right-1 flex items-center">{suffix}</div>
    </div>
  );
});

interface TextAreaProps extends TextareaHTMLAttributes<HTMLTextAreaElement> {
  invalid?: boolean;
}

export const TextArea = forwardRef<HTMLTextAreaElement, TextAreaProps>(function TextArea({ invalid, className, ...rest }, ref) {
  return (
    <textarea
      ref={ref}
      spellCheck={false}
      autoComplete="off"
      className={cx(
        fieldBase,
        "min-h-0 resize-none px-2.5 py-2 font-mono text-[13px] leading-relaxed focus:border-accent focus:ring-3 focus:ring-accent/15",
        invalid ? "border-red-500 focus:border-red-500 focus:ring-red-500/15" : "border-line",
        className,
      )}
      {...rest}
    />
  );
});

export function PasswordInput(props: Omit<InputProps, "type" | "suffix">) {
  const { t } = useI18n();
  const [show, setShow] = useState(false);
  return (
    <Input
      {...props}
      type={show ? "text" : "password"}
      suffix={
        <IconButton label={t(show ? "common.hide" : "common.show")} size="sm" type="button" onClick={() => setShow((v) => !v)}>
          {show ? <EyeOff size={15} /> : <Eye size={15} />}
        </IconButton>
      }
    />
  );
}

export interface SelectOption<T extends string = string> {
  value: T;
  label: string;
  /** 右侧辅助文字（如算法、地址、认证方式）。 */
  sub?: string;
  /** 下拉列表右侧用这个 CSS font-family 显示一段示例文字，用于选字体。 */
  preview?: string;
  icon?: ReactNode;
  /** 下拉列表里名称后面的标记（如只读、系统）。 */
  badges?: ReactNode;
  /** 名称标红，如生产环境的连接。 */
  danger?: boolean;
  /** 分组标题，和上一项不同时显示在这一项上方。 */
  group?: string;
}

const PREVIEW_TEXT = "Abc 012";

export function Select<T extends string>({
  value,
  options,
  onChange,
  size = "md",
  invalid,
  disabled,
  className,
  searchPlaceholder,
  emptyText,
  placeholder,
}: {
  value: T;
  options: SelectOption<T>[];
  onChange: (v: T) => void;
  /** xs 和对象树的行一样高。 */
  size?: "xs" | "sm" | "md";
  invalid?: boolean;
  disabled?: boolean;
  className?: string;
  /** 设置后下拉顶部显示搜索框，按选项的文字和值筛选。 */
  searchPlaceholder?: string;
  /** 搜索没有结果时显示的文字。 */
  emptyText?: string;
  /** value 不在选项里时显示的灰色文字；不设置时显示第一项。 */
  placeholder?: string;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const [query, setQuery] = useState("");
  const anchor = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ top: number; left: number; width: number }>({ top: 0, left: 0, width: 0 });
  const searchable = searchPlaceholder !== undefined;

  const found = options.findIndex((o) => o.value === value);
  const currentIdx = Math.max(0, found);
  const current = found < 0 && placeholder !== undefined ? undefined : (options[currentIdx] ?? options[0]);
  const q = query.trim().toLowerCase();
  const shown = q ? options.filter((o) => [o.label, o.sub, o.value].some((s) => s?.toLowerCase().includes(q))) : options;

  useLayoutEffect(() => {
    if (!open || !anchor.current || !menu.current) return;
    const a = anchor.current.getBoundingClientRect();
    const m = menu.current.getBoundingClientRect();
    const width = Math.max(a.width, Math.min(m.width, window.innerWidth - 16));
    let top = a.bottom + 4;
    if (top + m.height > window.innerHeight - 8 && a.top - m.height - 4 >= 8) {
      top = a.top - m.height - 4;
    }
    const left = Math.max(8, Math.min(a.left, window.innerWidth - width - 8));
    setPos({ top, left, width });
  }, [open, options.length]);

  useEffect(() => {
    if (!open) return;
    setActive(currentIdx);
    requestAnimationFrame(() => {
      menu.current?.querySelector(`[data-idx="${currentIdx}"]`)?.scrollIntoView({ block: "nearest" });
    });
  }, [open, currentIdx]);

  useEffect(() => {
    if (!open) setQuery("");
  }, [open]);

  // 焦点在搜索框里时，关闭后交还给下拉框，不然会落到页面上。
  useDismiss(
    open,
    menu,
    () => {
      if (menu.current?.contains(document.activeElement)) anchor.current?.focus();
      setOpen(false);
    },
    anchor,
  );

  useEffect(() => {
    if (!open || !shown.length) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        e.stopPropagation();
        const next = (active + (e.key === "ArrowDown" ? 1 : -1) + shown.length) % shown.length;
        setActive(next);
        menu.current?.querySelector(`[data-idx="${next}"]`)?.scrollIntoView({ block: "nearest" });
      } else if (e.key === "Enter") {
        e.preventDefault();
        e.stopPropagation();
        const picked = shown[active];
        if (picked) onChange(picked.value);
        setOpen(false);
        anchor.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open, active, shown, onChange]);

  return (
    <div className={cx("relative", className)}>
      <button
        ref={anchor}
        type="button"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={(e) => {
          if (!open && (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === " ")) {
            e.preventDefault();
            setOpen(true);
          }
        }}
        className={cx(
          fieldBase,
          // 高度只写一处：和 h-8.5 写在一起时，样式表里更靠后的那条会赢，小尺寸就缩不下去。
          size === "xs"
            ? "h-6 rounded-md px-2 text-xs focus:border-accent focus:ring-2 focus:ring-accent/15"
            : size === "sm"
              ? "h-7.5 rounded-md px-2 text-xs focus:border-accent focus:ring-2 focus:ring-accent/15"
              : "h-8.5 rounded-lg px-2.5 text-sm focus:border-accent focus:ring-3 focus:ring-accent/15",
          "flex items-center gap-2 pr-7 text-left",
          invalid
            ? "border-red-500 focus:border-red-500 focus:ring-red-500/15"
            : open
              ? size !== "md"
                ? "border-accent ring-2 ring-accent/15"
                : "border-accent ring-3 ring-accent/15"
              : "border-line",
        )}
      >
        {current?.icon && <span className="shrink-0 text-muted">{current.icon}</span>}
        <span
          className={cx(
            "min-w-0 flex-1 truncate",
            ((!current?.value && options[0]?.value === "") || (!current && placeholder)) && "text-muted",
            current?.danger && "text-red-600 dark:text-red-400",
          )}
        >
          {current?.label ?? placeholder ?? ""}
        </span>
        {current?.sub && <span className="shrink-0 truncate max-w-36 font-mono text-xs text-muted">{current.sub}</span>}
      </button>
      <ChevronDown
        size={size === "md" ? 15 : 14}
        className={cx(
          "pointer-events-none absolute top-1/2 -translate-y-1/2 text-muted transition-transform",
          size === "md" ? "right-2.5" : "right-2",
          open && "rotate-180",
        )}
      />
      {open &&
        createPortal(
          <div
            ref={menu}
            style={{ top: pos.top, left: pos.left, minWidth: pos.width, maxWidth: "min(28rem, calc(100vw - 16px))" }}
            className={cx(
              "fixed z-50 animate-pop rounded-xl border border-line bg-surface p-1 shadow-xl",
              searchable ? "flex flex-col" : "max-h-60 overflow-y-auto",
            )}
          >
            {searchable && (
              <div className="p-1 pb-1.5">
                <Input
                  autoFocus
                  placeholder={searchPlaceholder}
                  value={query}
                  onChange={(e) => {
                    setQuery(e.target.value);
                    setActive(0);
                    list.current?.scrollTo({ top: 0 });
                  }}
                />
              </div>
            )}
            {/* 带搜索时列表高度固定，筛选时下拉框不会跳动。 */}
            <div ref={list} className={searchable ? "h-64 overflow-y-auto" : "contents"}>
              {shown.map((o, i) => {
                const selected = o.value === value;
                return (
                  <Fragment key={`${i}:${o.value}`}>
                    {o.group && o.group !== shown[i - 1]?.group && (
                      <div className="px-2.5 pt-2 pb-1 text-[11px] font-semibold tracking-wide text-muted">{o.group}</div>
                    )}
                    <button
                      type="button"
                      data-idx={i}
                      onMouseMove={() => i !== active && setActive(i)}
                      onClick={() => {
                        onChange(o.value);
                        setOpen(false);
                        if (searchable) anchor.current?.focus();
                      }}
                      className={cx(
                        "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] transition-colors",
                        i === active ? "bg-subtle text-ink" : "text-ink",
                        selected && "font-medium",
                      )}
                    >
                      {o.icon && <span className="shrink-0 text-muted">{o.icon}</span>}
                      <span className={cx("min-w-0 flex-1 truncate", !o.value && i === 0 && "text-muted", o.danger && "text-red-600 dark:text-red-400")}>
                        {o.label}
                      </span>
                      {o.badges}
                      {o.sub && <span className="shrink-0 truncate max-w-44 font-mono text-[11px] text-muted">{o.sub}</span>}
                      {o.preview && (
                        <span className="shrink-0 whitespace-nowrap text-[13px] text-muted" style={{ fontFamily: o.preview }}>
                          {PREVIEW_TEXT}
                        </span>
                      )}
                      <span className="flex w-4 shrink-0 justify-center text-accent">{selected && <Check size={14} />}</span>
                    </button>
                  </Fragment>
                );
              })}
              {!shown.length && <div className="px-2.5 py-6 text-center text-xs text-muted">{emptyText}</div>}
            </div>
          </div>,
          document.body,
        )}
    </div>
  );
}

/** 既可自由输入，又可从下拉列表选择已有项（如连接分组）。 */
export function ComboInput({
  value,
  options,
  placeholder,
  emptyLabel,
  badge,
  icon,
  group,
  onChange,
  className,
}: {
  value: string;
  options: string[];
  placeholder?: string;
  /** 下拉顶部用于清空的选项文案（如“不分组”）。 */
  emptyLabel?: string;
  /** 下拉项右侧的标记。 */
  badge?: (option: string) => ReactNode;
  /** 下拉项左侧的图标。 */
  icon?: (option: string) => ReactNode;
  /** 下拉项的分组标题，和上一项不同时显示在这一项上方。 */
  group?: (option: string) => string | undefined;
  onChange: (v: string) => void;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ top: number; left: number; width: number }>({ top: 0, left: 0, width: 0 });

  useLayoutEffect(() => {
    if (!open || !wrap.current || !menu.current) return;
    const a = wrap.current.getBoundingClientRect();
    const m = menu.current.getBoundingClientRect();
    let top = a.bottom + 4;
    if (top + m.height > window.innerHeight - 8 && a.top - m.height - 4 >= 8) {
      top = a.top - m.height - 4;
    }
    setPos({ top, left: Math.max(8, Math.min(a.left, window.innerWidth - a.width - 8)), width: a.width });
  }, [open, options.length]);

  useDismiss(open, menu, () => setOpen(false), wrap);

  const hasMenu = options.length > 0;
  return (
    <div ref={wrap} className={cx("relative", className)}>
      <Input
        placeholder={placeholder}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        suffix={
          hasMenu ? (
            <IconButton label={placeholder ?? ""} size="sm" type="button" tabIndex={-1} onClick={() => setOpen((v) => !v)}>
              <ChevronDown size={15} className={cx("transition-transform", open && "rotate-180")} />
            </IconButton>
          ) : undefined
        }
      />
      {open &&
        hasMenu &&
        createPortal(
          <div
            ref={menu}
            style={{ top: pos.top, left: pos.left, width: pos.width }}
            className="fixed z-50 max-h-52 overflow-y-auto animate-pop rounded-xl border border-line bg-surface p-1 shadow-xl"
          >
            {emptyLabel && (
              <button
                type="button"
                onClick={() => {
                  onChange("");
                  setOpen(false);
                }}
                className={cx(
                  "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] text-muted hover:bg-subtle hover:text-ink",
                  !value.trim() && "font-medium text-ink",
                )}
              >
                <span className="min-w-0 flex-1 truncate">{emptyLabel}</span>
                <span className="flex w-4 shrink-0 justify-center text-accent">{!value.trim() && <Check size={14} />}</span>
              </button>
            )}
            {options.map((g, i) => {
              const selected = value.trim() === g;
              const title = group?.(g);
              const mark = icon?.(g);
              return (
                <Fragment key={g}>
                  {title && (i === 0 || title !== group?.(options[i - 1])) && (
                    <div className="px-2.5 pt-2 pb-1 text-[11px] font-semibold tracking-wide text-muted">{title}</div>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      onChange(g);
                      setOpen(false);
                    }}
                    className={cx(
                      "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] hover:bg-subtle",
                      selected && "font-medium",
                    )}
                  >
                    {mark && <span className="shrink-0 text-muted">{mark}</span>}
                    <span className="min-w-0 flex-1 truncate">{g}</span>
                    {badge?.(g)}
                    <span className="flex w-4 shrink-0 justify-center text-accent">{selected && <Check size={14} />}</span>
                  </button>
                </Fragment>
              );
            })}
          </div>,
          document.body,
        )}
    </div>
  );
}

export function Switch({
  checked,
  onChange,
  disabled,
  label,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cx(
        "relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors disabled:opacity-50",
        checked ? "bg-accent" : "bg-zinc-300 dark:bg-zinc-600",
      )}
    >
      <span
        className={cx(
          "inline-block size-4 rounded-full bg-white shadow transition-transform",
          checked ? "translate-x-4.5" : "translate-x-0.5",
        )}
      />
    </button>
  );
}

/** 带标题和说明的开关行。 */
export function SwitchRow({
  title,
  badge,
  desc,
  checked,
  onChange,
  disabled,
}: {
  title: string;
  badge?: ReactNode;
  desc?: ReactNode;
  checked: boolean;
  onChange: (v: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5 text-sm">
          <span>{title}</span>
          {badge}
        </div>
        {desc && <div className="mt-0.5 text-xs text-muted">{desc}</div>}
      </div>
      <Switch checked={checked} onChange={onChange} disabled={disabled} label={title} />
    </div>
  );
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
  className,
}: {
  value: T;
  /** title 是只有图标时的提示文字。 */
  options: { value: T; label: ReactNode; title?: string }[];
  onChange: (v: T) => void;
  className?: string;
}) {
  // 调用方用 h-* 指定高度时不再带上默认 h-8.5，否则更靠后的默认高度会盖掉它。
  const customHeight = /(^|\s)h-/.test(className ?? "");
  return (
    <div className={cx("inline-flex rounded-lg bg-subtle p-0.5", !customHeight && "h-8.5", className)}>
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          title={o.title}
          aria-label={o.title}
          onClick={() => onChange(o.value)}
          className={cx(
            "flex items-center gap-1.5 rounded-md px-3 text-[13px] whitespace-nowrap transition-colors",
            value === o.value ? "bg-surface text-ink shadow-sm font-medium" : "text-muted hover:text-ink",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

// ---------- 容器 ----------

export function Card({ className, children }: { className?: string; children: ReactNode }) {
  return <div className={cx("rounded-xl border border-line bg-surface", className)}>{children}</div>;
}

/** 把文本里出现的关键字（不区分大小写，`words` 为小写）标亮。 */
export function Highlight({ text, words }: { text: string; words: string[] }) {
  const lower = text.toLowerCase();
  // 转小写后长度变了的字符会让位置对不上，这时不标亮。
  if (!words.length || lower.length !== text.length) return <>{text}</>;
  const ranges: [number, number][] = [];
  for (const w of words) {
    if (!w) continue;
    for (let i = lower.indexOf(w); i >= 0; i = lower.indexOf(w, i + w.length)) ranges.push([i, i + w.length]);
  }
  if (!ranges.length) return <>{text}</>;
  ranges.sort((a, b) => a[0] - b[0]);
  const merged: [number, number][] = [];
  for (const r of ranges) {
    const last = merged[merged.length - 1];
    if (last && r[0] <= last[1]) last[1] = Math.max(last[1], r[1]);
    else merged.push([...r]);
  }
  const out: ReactNode[] = [];
  let at = 0;
  for (const [s, e] of merged) {
    if (s > at) out.push(text.slice(at, s));
    out.push(
      <mark key={s} className="rounded-sm bg-amber-300/80 text-inherit dark:bg-amber-300/45">
        {text.slice(s, e)}
      </mark>,
    );
    at = e;
  }
  if (at < text.length) out.push(text.slice(at));
  return <>{out}</>;
}

/** 名称旁边的灰色小标签。 */
/** outline 用边框代替底色，放在悬停时有底色的行里。 */
export function Tag({ children, outline, className }: { children: ReactNode; outline?: boolean; className?: string }) {
  return (
    <span className={cx("flex shrink-0 items-center gap-0.5 rounded px-1.5 text-[10px] leading-4 font-medium text-muted", outline ? "border border-line" : "bg-subtle", className)}>
      {children}
    </span>
  );
}

export function Empty({
  icon,
  title,
  desc,
  action,
  compact,
}: {
  icon: ReactNode;
  title: string;
  desc?: string;
  action?: ReactNode;
  compact?: boolean;
}) {
  return (
    <div className={cx("flex flex-col items-center justify-center text-center", compact ? "py-10" : "py-16")}>
      <div className="mb-3 flex size-12 items-center justify-center rounded-2xl bg-subtle text-muted">{icon}</div>
      <div className="font-medium">{title}</div>
      {desc && <div className="mt-1 max-w-sm text-xs text-muted">{desc}</div>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

// ---------- 对话框 ----------

/** 打开着的对话框，按打开顺序排列；对话框里还能再打开对话框，Esc 只关闭最上面的一个。 */
const openDialogs: symbol[] = [];

export function Dialog({
  open,
  onClose,
  title,
  width = "max-w-md",
  divided,
  bodyClassName,
  children,
  footer,
}: {
  open: boolean;
  onClose?: () => void;
  title: ReactNode;
  width?: string;
  /** 顶栏和底栏带分隔线，适合较复杂的表单和管理窗口。 */
  divided?: boolean;
  bodyClassName?: string;
  children: ReactNode;
  footer?: ReactNode;
}) {
  const { t } = useI18n();
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!open) return;
    const id = Symbol();
    openDialogs.push(id);
    const fn = (e: KeyboardEvent) => e.key === "Escape" && openDialogs.at(-1) === id && close.current?.();
    window.addEventListener("keydown", fn);
    return () => {
      openDialogs.splice(openDialogs.indexOf(id), 1);
      window.removeEventListener("keydown", fn);
    };
  }, [open]);
  if (!open) return null;
  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center p-6">
      <div className="absolute inset-0 animate-fade bg-black/40 dark:bg-black/60" onMouseDown={onClose} />
      <div
        role="dialog"
        aria-modal="true"
        className={cx(
          "relative flex max-h-full w-full animate-pop flex-col overflow-hidden rounded-2xl border border-line bg-surface shadow-2xl",
          width,
        )}
      >
        <div className={cx("flex shrink-0 items-center gap-2 px-5", divided ? "border-b border-line py-3.5" : "pt-4 pb-2")}>
          <div className="min-w-0 flex-1 text-base font-semibold">{title}</div>
          {onClose && (
            <IconButton label={t("common.close")} size="sm" onClick={onClose}>
              <X size={16} />
            </IconButton>
          )}
        </div>
        <div className={cx("min-h-0 flex-1 overflow-y-auto", bodyClassName ?? (divided ? "px-5 py-4" : "px-5 py-2"))}>{children}</div>
        {footer && (
          <div className={cx("flex shrink-0 items-center justify-end gap-2 px-5", divided ? "border-t border-line bg-subtle/30 py-3" : "pt-2 pb-4")}>
            {footer}
          </div>
        )}
      </div>
    </div>,
    document.body,
  );
}

export function Confirm({
  open,
  title,
  message,
  confirmText,
  danger,
  onConfirm,
  onClose,
}: {
  open: boolean;
  title: string;
  message: ReactNode;
  confirmText?: string;
  danger?: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={title}
      width="max-w-sm"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant={danger ? "danger" : "primary"}
            onClick={() => {
              onConfirm();
              onClose();
            }}
          >
            {confirmText ?? t("common.confirm")}
          </Button>
        </>
      }
    >
      <div className="text-sm text-muted">{message}</div>
    </Dialog>
  );
}

// ---------- 下拉菜单 ----------

export interface MenuItem {
  label: string;
  icon?: ReactNode;
  /** 右侧显示的快捷键。 */
  hint?: string;
  danger?: boolean;
  checked?: boolean;
  disabled?: boolean;
  /** 在这一项上方画分隔线。 */
  divider?: boolean;
  /** 子菜单，鼠标移到这一项上时在旁边展开。 */
  items?: MenuItem[];
  /** 标题下方的说明，菜单会加宽并允许换行。 */
  desc?: string;
  onClick?: () => void;
}

const menuCls = "z-50 min-w-40 animate-pop rounded-xl border border-line bg-surface p-1 shadow-xl";

function MenuButton({ it, onClick }: { it: MenuItem; onClick: () => void }) {
  return (
    <button
      disabled={it.disabled}
      onClick={onClick}
      className={cx(
        "flex w-full gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] disabled:opacity-40 disabled:hover:bg-transparent",
        it.desc ? "items-start py-2" : "items-center",
        it.danger ? "text-red-600 hover:bg-red-500/10 dark:text-red-400" : "hover:bg-subtle",
        !!(it.checked && it.icon) && "bg-accent/10",
      )}
    >
      <span className={cx("flex w-4 shrink-0 justify-center text-muted", it.desc && "mt-0.5")}>
        {it.icon ?? (it.checked ? <Check size={14} /> : null)}
      </span>
      {it.desc ? (
        <span className="min-w-0 flex-1">
          <span className="block font-medium">{it.label}</span>
          <span className="mt-0.5 block text-[11px] leading-snug font-normal whitespace-normal text-muted">{it.desc}</span>
        </span>
      ) : (
        it.label
      )}
      {it.hint && <span className="ml-auto pl-6 text-[11px] text-muted">{it.hint}</span>}
      {it.items && <ChevronRight size={14} className="ml-auto -mr-1 pl-2 text-muted" />}
      {it.checked && it.icon && !it.items && <Check size={14} className="ml-auto shrink-0 text-accent" />}
    </button>
  );
}

/** 子菜单：默认在右侧展开，超出窗口时改到左侧或向上移。 */
function SubMenu({ it, onPick }: { it: MenuItem; onPick: () => void }) {
  const [open, setOpen] = useState(false);
  const menu = useRef<HTMLDivElement>(null);
  const [style, setStyle] = useState<CSSProperties>({});

  useLayoutEffect(() => {
    if (!open) {
      setStyle({});
      return;
    }
    if (!menu.current) return;
    const m = menu.current.getBoundingClientRect();
    const next: CSSProperties = {};
    if (m.right > window.innerWidth - 8) Object.assign(next, { left: "auto", right: "100%" });
    const up = Math.min(m.bottom - (window.innerHeight - 8), m.top - 8);
    if (up > 0) next.top = -5 - up;
    setStyle(next);
  }, [open]);

  return (
    <div className="relative" onMouseEnter={() => !it.disabled && setOpen(true)} onMouseLeave={() => setOpen(false)}>
      <MenuButton it={it} onClick={() => setOpen((v) => !v)} />
      {open && (
        <div ref={menu} className={cx("absolute top-[-5px] left-full", menuCls)} style={style}>
          <MenuItems items={it.items!} onPick={onPick} />
        </div>
      )}
    </div>
  );
}

function MenuItems({ items, onPick }: { items: MenuItem[]; onPick: () => void }) {
  return items.map((it) => (
    <div key={it.label}>
      {it.divider && <div className="mx-1 my-1 border-t border-line" />}
      {it.items ? (
        <SubMenu it={it} onPick={onPick} />
      ) : (
        <MenuButton
          it={it}
          onClick={() => {
            onPick();
            it.onClick?.();
          }}
        />
      )}
    </div>
  ));
}

/** 浮层打开时，点击浮层外、按 Esc（拦在捕获阶段避免同时关掉所在对话框）、滚动外部容器、窗口失焦或改变大小都关闭浮层。 */
export function useDismiss(open: boolean, menu: RefObject<HTMLElement | null>, close: () => void, anchor?: RefObject<HTMLElement | null>) {
  const closeRef = useRef(close);
  closeRef.current = close;
  useEffect(() => {
    if (!open) return;
    const dismiss = () => closeRef.current();
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (menu.current?.contains(target) || anchor?.current?.contains(target)) return;
      dismiss();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      e.preventDefault();
      dismiss();
    };
    const onScroll = (e: Event) => {
      const target = e.target as Node;
      // 锚点里的输入框随光标横向滚动时不关闭。
      if (menu.current?.contains(target) || anchor?.current?.contains(target)) return;
      dismiss();
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("blur", dismiss);
    window.addEventListener("resize", dismiss);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("blur", dismiss);
      window.removeEventListener("resize", dismiss);
    };
  }, [open, menu, anchor]);
}

export function Menu({
  trigger,
  items = [],
  footer,
  panelClassName,
  anchorClassName,
  align = "end",
}: {
  trigger: (open: () => void, isOpen: boolean) => ReactNode;
  items?: MenuItem[];
  /** 菜单底部的额外内容，点击时不关闭菜单，用来放开关；传函数时可以拿到关闭菜单的方法。 */
  footer?: ReactNode | ((close: () => void) => ReactNode);
  /** 加在浮层上的样式，例如固定宽度。 */
  panelClassName?: string;
  /** 加在按钮外层的样式，例如让按钮占满表格单元格。 */
  anchorClassName?: string;
  /** 浮层与按钮的左边（start）还是右边（end）对齐。 */
  align?: "start" | "end";
}) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLSpanElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ top: 0, left: 0 });

  useLayoutEffect(() => {
    if (!open || !anchor.current || !menu.current) return;
    const a = anchor.current.getBoundingClientRect();
    const m = menu.current.getBoundingClientRect();
    let top = a.bottom + 4;
    if (top + m.height > window.innerHeight - 8) top = a.top - m.height - 4;
    const left = Math.max(8, Math.min(align === "start" ? a.left : a.right - m.width, window.innerWidth - m.width - 8));
    setPos({ top, left });
  }, [open, align]);

  useDismiss(open, menu, () => setOpen(false), anchor);

  return (
    <>
      <span ref={anchor} className={cx("inline-flex", anchorClassName)}>
        {trigger(() => setOpen((v) => !v), open)}
      </span>
      {open &&
        createPortal(
          <div ref={menu} style={pos} className={cx("fixed", menuCls, panelClassName)}>
            <MenuItems items={items} onPick={() => setOpen(false)} />
            {typeof footer === "function" ? footer(() => setOpen(false)) : footer}
          </div>,
          document.body,
        )}
    </>
  );
}

/** 右键菜单：at 为鼠标位置，为 null 时不显示。 */
export function ContextMenu({ at, items, onClose }: { at: { x: number; y: number } | null; items: MenuItem[]; onClose: () => void }) {
  const menu = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ top: 0, left: 0 });

  useLayoutEffect(() => {
    if (!at || !menu.current) return;
    const m = menu.current.getBoundingClientRect();
    setPos({
      top: Math.max(8, Math.min(at.y, window.innerHeight - m.height - 8)),
      left: Math.max(8, Math.min(at.x, window.innerWidth - m.width - 8)),
    });
  }, [at]);

  useDismiss(!!at, menu, onClose);

  if (!at) return null;
  return createPortal(
    <div ref={menu} style={pos} className={cx("fixed", menuCls)} onContextMenu={(e) => e.preventDefault()}>
      <MenuItems items={items} onPick={onClose} />
    </div>,
    document.body,
  );
}
