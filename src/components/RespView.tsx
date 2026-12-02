import { ChevronRight } from "lucide-react";
import { useState } from "react";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { blobBytes, blobLabel, blobLen, blobTruncated, quoteArg, type KvBlob, type Resp } from "../lib/kv";
import { cx } from "./ui";

const quoted = (v: KvBlob) => {
  const q = quoteArg(blobBytes(v));
  return q.startsWith('"') ? q : `"${q}"`;
};

/** 和 redis-cli 一样的文本格式。 */
export function respText(r: Resp, more: (n: number) => string): string {
  const list = (items: string[], total: number, mark: string, empty: string) => {
    if (!total) return empty;
    const w = String(total).length;
    const lines = items.map((s, i) => {
      const label = `${String(i + 1).padStart(w)}${mark} `;
      return label + s.split("\n").join("\n" + " ".repeat(label.length));
    });
    if (items.length < total) lines.push(more(total - items.length));
    return lines.join("\n");
  };
  switch (r.type) {
    case "nil":
      return "(nil)";
    case "int":
      return `(integer) ${r.value}`;
    case "bulk":
      return quoted(r.value) + (blobTruncated(r.value) ? ` … (${formatBytes(blobLen(r.value))})` : "");
    case "status":
      return r.value;
    case "error":
      return `(error) ${r.value}`;
    case "double":
      return `(double) ${r.value}`;
    case "bool":
      return `(${r.value})`;
    case "bigNumber":
      return `(big number) ${r.value}`;
    case "verbatim":
      return r.value;
    case "array":
    case "push":
      return list(r.items.map((x) => respText(x, more)), r.total, ")", "(empty array)");
    case "set":
      return list(r.items.map((x) => respText(x, more)), r.total, ")", "(empty set)");
    case "map":
      return list(
        r.entries.map(([k, v]) => `${respText(k, more)} => ${respText(v, more)}`),
        r.total,
        "#",
        "(empty hash)",
      );
  }
}

/** 树形显示：集合可以折叠，元素多时默认折叠。 */
export function RespTree({ value, depth = 0 }: { value: Resp; depth?: number }) {
  const { t } = useI18n();
  switch (value.type) {
    case "nil":
      return <span className="text-muted italic">nil</span>;
    case "int":
    case "double":
    case "bigNumber":
      return <span className="text-sky-700 dark:text-sky-300">{value.value}</span>;
    case "bool":
      return <span className="text-sky-700 dark:text-sky-300">{String(value.value)}</span>;
    case "status":
      return <span>{value.value}</span>;
    case "error":
      return <span className="text-red-600 dark:text-red-400">{value.value}</span>;
    case "verbatim":
      return <span className="whitespace-pre-wrap">{value.value}</span>;
    case "bulk": {
      const v = value.value;
      return (
        <span className="whitespace-pre-wrap break-all text-emerald-700 dark:text-emerald-300">
          {blobLabel(v)}
          {blobTruncated(v) && <span className="ml-1 text-muted">… {t("kv.truncated", { size: formatBytes(blobLen(v)) })}</span>}
        </span>
      );
    }
    case "array":
    case "set":
    case "push":
      return (
        <Collection
          depth={depth}
          title={`${value.type === "set" ? "set" : value.type === "push" ? `push ${value.kind}` : "array"} (${value.total})`}
          total={value.total}
          shown={value.items.length}
          items={value.items.map((x, i) => ({ label: String(i + 1), node: <RespTree value={x} depth={depth + 1} /> }))}
        />
      );
    case "map":
      return (
        <Collection
          depth={depth}
          title={`map (${value.total})`}
          total={value.total}
          shown={value.entries.length}
          items={value.entries.map(([k, v], i) => ({
            label: k.type === "bulk" ? blobLabel(k.value) : k.type === "status" ? k.value : String(i + 1),
            node: <RespTree value={v} depth={depth + 1} />,
          }))}
        />
      );
  }
}

function Collection({ depth, title, total, shown, items }: { depth: number; title: string; total: number; shown: number; items: { label: string; node: React.ReactNode }[] }) {
  const { t } = useI18n();
  const [open, setOpen] = useState(depth === 0 || total <= 20);
  if (!total) return <span className="text-muted">{title}</span>;
  return (
    <span className="inline-flex flex-col">
      <button type="button" className="inline-flex items-center gap-0.5 self-start text-muted hover:text-ink" onClick={() => setOpen((v) => !v)}>
        <ChevronRight size={12} className={cx("transition-transform", open && "rotate-90")} />
        {title}
      </button>
      {open && (
        <span className="ml-1.5 flex flex-col border-l border-line pl-3">
          {items.map((x, i) => (
            <span key={i} className="flex gap-2">
              <span className="max-w-60 shrink-0 truncate text-muted tabular-nums">{x.label}</span>
              <span className="min-w-0">{x.node}</span>
            </span>
          ))}
          {shown < total && <span className="text-muted">{t("kv.more", { count: total - shown })}</span>}
        </span>
      )}
    </span>
  );
}
