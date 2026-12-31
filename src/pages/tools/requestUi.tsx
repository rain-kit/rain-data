import type { ReactNode } from "react";
import { cx } from "../../components/ui";

export interface Kv {
  enabled: boolean;
  name: string;
  value: string;
}

export const emptyKv = (): Kv => ({ enabled: true, name: "", value: "" });

export function filledCount(rows: Kv[]) {
  return rows.filter((r) => r.enabled && r.name.trim()).length;
}

export function TabBar<T extends string>({
  value,
  onChange,
  items,
  className,
}: {
  value: T;
  onChange: (v: T) => void;
  items: { value: T; label: ReactNode }[];
  className?: string;
}) {
  return (
    <div className={cx("flex shrink-0 items-center gap-0.5 border-b border-line", className)}>
      {items.map((item) => (
        <button
          key={item.value}
          type="button"
          onClick={() => onChange(item.value)}
          className={cx(
            "-mb-px border-b-2 px-2.5 py-1.5 text-[13px] transition-colors",
            value === item.value ? "border-accent font-medium text-ink" : "border-transparent text-muted hover:text-ink",
          )}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}

export function HeaderList({ headers, empty }: { headers: { name: string; value: string }[]; empty: string }) {
  if (headers.length === 0) {
    return <div className="px-3 py-6 text-center text-xs text-muted">{empty}</div>;
  }
  return headers.map((h, i) => (
    <div key={`${h.name}-${i}`} className="flex gap-3 border-b border-line px-3 py-1.5 last:border-0">
      <span className="w-40 shrink-0 truncate font-mono text-[12px] text-muted" title={h.name}>
        {h.name}
      </span>
      <span className="selectable min-w-0 flex-1 font-mono text-[12px] break-all">{h.value}</span>
    </div>
  ));
}

export function KvTable({
  rows,
  onChange,
  keyPlaceholder,
  valuePlaceholder,
}: {
  rows: Kv[];
  onChange: (rows: Kv[]) => void;
  keyPlaceholder: string;
  valuePlaceholder: string;
}) {
  const set = (i: number, patch: Partial<Kv>) => {
    const next = rows.map((r, j) => (j === i ? { ...r, ...patch } : r));
    const last = next[next.length - 1];
    onChange(last && (last.name || last.value) ? [...next, emptyKv()] : next);
  };
  return (
    <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-line">
      <table className="w-full border-collapse text-[13px]">
        <thead className="sticky top-0 bg-subtle text-left text-xs text-muted">
          <tr>
            <th className="w-8 border-b border-line px-2 py-1.5" />
            <th className="w-[38%] border-b border-line px-2 py-1.5 font-medium">{keyPlaceholder}</th>
            <th className="border-b border-line px-2 py-1.5 font-medium">{valuePlaceholder}</th>
            <th className="w-8 border-b border-line" />
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => (
            <tr key={i} className="border-b border-line last:border-0">
              <td className="px-2 py-1">
                <input
                  type="checkbox"
                  checked={r.enabled}
                  disabled={!r.name && !r.value}
                  onChange={(e) => set(i, { enabled: e.target.checked })}
                  className="accent-accent"
                />
              </td>
              <td className="px-1 py-1">
                <input
                  value={r.name}
                  placeholder={keyPlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => set(i, { name: e.target.value })}
                  className="h-7 w-full bg-transparent px-1.5 font-mono text-[12px] text-ink outline-none placeholder:text-muted/60"
                />
              </td>
              <td className="px-1 py-1">
                <input
                  value={r.value}
                  placeholder={valuePlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => set(i, { value: e.target.value })}
                  className="h-7 w-full bg-transparent px-1.5 font-mono text-[12px] text-ink outline-none placeholder:text-muted/60"
                />
              </td>
              <td className="px-1 py-1">
                {(r.name || r.value) && (
                  <button
                    type="button"
                    className="flex size-6 items-center justify-center rounded text-muted hover:bg-subtle hover:text-ink"
                    onClick={() => {
                      const next = rows.filter((_, j) => j !== i);
                      onChange(next.length ? next : [emptyKv()]);
                    }}
                  >
                    ×
                  </button>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
