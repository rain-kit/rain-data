import { CalendarDays, Clock } from "lucide-react";
import { useRef } from "react";
import type { DateKind } from "../lib/filter";
import { IconButton } from "./ui";

/** 系统选择器的值换成 SQL 里的写法：datetime-local 的 T 换成空格，没有秒时补上 :00。 */
function normalize(kind: DateKind, v: string): string {
  if (kind === "date") return v;
  const s = kind === "datetime" ? v.replace("T", " ") : v;
  return /\d{2}:\d{2}$/.test(s) && !/\d{2}:\d{2}:\d{2}$/.test(s) ? `${s}:00` : s;
}

/** 日历按钮：打开系统的日期、日期时间或时间选择器，选好后回传 YYYY-MM-DD、YYYY-MM-DD HH:MM:SS 或 HH:MM:SS。 */
export default function DatePick({ kind, label, onPick, className = "size-6" }: { kind: DateKind; label: string; onPick: (v: string) => void; className?: string }) {
  const ref = useRef<HTMLInputElement>(null);
  const open = () => {
    const el = ref.current;
    if (!el) return;
    try {
      el.showPicker();
    } catch {
      el.focus();
    }
  };
  return (
    <span className="relative flex">
      <IconButton label={label} size="sm" className={className} onMouseDown={(e) => e.preventDefault()} onClick={open}>
        {kind === "time" ? <Clock size={13} /> : <CalendarDays size={13} />}
      </IconButton>
      <input
        ref={ref}
        type={kind === "time" ? "time" : kind === "datetime" ? "datetime-local" : "date"}
        step={kind === "date" ? undefined : 1}
        tabIndex={-1}
        aria-hidden
        className="pointer-events-none absolute inset-0 opacity-0"
        onChange={(e) => {
          const v = e.target.value;
          // 清空后再选同一个值也会触发 change。
          e.target.value = "";
          if (v) onPick(normalize(kind, v));
        }}
      />
    </span>
  );
}
