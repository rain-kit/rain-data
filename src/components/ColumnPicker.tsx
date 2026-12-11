import { ListChecks } from "lucide-react";
import { useState } from "react";
import { useI18n } from "../lib/i18n";
import { Button, cx, Input, Menu } from "./ui";

/** 勾选要显示的列，点“应用”后生效；value 为空表示全部列，全部勾选时也回传空数组。 */
function ColumnList({ columns, value, onApply }: { columns: string[]; value: string[]; onApply: (v: string[]) => void }) {
  const { t } = useI18n();
  const [picked, setPicked] = useState(() => new Set(value.length ? value : columns));
  const [q, setQ] = useState("");
  const needle = q.trim().toLowerCase();
  const shown = columns.filter((c) => c.toLowerCase().includes(needle));
  const shownOn = shown.filter((c) => picked.has(c)).length;
  const count = columns.filter((c) => picked.has(c)).length;
  const toggle = (cs: string[], on: boolean) =>
    setPicked((s) => {
      const n = new Set(s);
      for (const c of cs) {
        if (on) n.add(c);
        else n.delete(c);
      }
      return n;
    });
  return (
    <div className="flex flex-col gap-1.5 p-1.5 text-xs">
      <Input value={q} placeholder={t("grid.columnsSearch")} onChange={(e) => setQ(e.target.value)} />
      <label className="flex cursor-pointer items-center gap-2 rounded border-b border-line px-1.5 pt-1 pb-1.5 hover:bg-subtle">
        <input
          type="checkbox"
          className="size-3.5 accent-accent"
          disabled={!shown.length}
          checked={shown.length > 0 && shownOn === shown.length}
          ref={(el) => {
            if (el) el.indeterminate = shownOn > 0 && shownOn < shown.length;
          }}
          onChange={(e) => toggle(shown, e.target.checked)}
        />
        <span className="font-medium">{t("grid.selectAll")}</span>
      </label>
      <div className="max-h-64 overflow-y-auto">
        {shown.map((c) => (
          <label key={c} className="flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 hover:bg-subtle">
            <input type="checkbox" className="size-3.5 accent-accent" checked={picked.has(c)} onChange={(e) => toggle([c], e.target.checked)} />
            <span className="truncate font-mono">{c}</span>
          </label>
        ))}
        {!shown.length && <div className="px-1.5 py-3 text-center text-muted">{t("grid.columnsNone")}</div>}
      </div>
      <div className="flex items-center gap-1.5 border-t border-line pt-1.5">
        <span className="flex-1 text-muted tabular-nums">{t("grid.columnsPicked", { n: count, total: columns.length })}</span>
        <Button size="sm" variant="primary" disabled={!count} onClick={() => onApply(count === columns.length ? [] : columns.filter((c) => picked.has(c)))}>
          {t("table.applyFilter")}
        </Button>
      </div>
    </div>
  );
}

/** 工具栏上的“列”按钮：只显示部分列时高亮，并显示勾选的列数。 */
export default function ColumnPicker({
  columns,
  value,
  onApply,
  disabled,
}: {
  columns: string[];
  value: string[];
  onApply: (v: string[]) => void;
  disabled?: boolean;
}) {
  const { t } = useI18n();
  return (
    <Menu
      panelClassName="w-64"
      align="start"
      trigger={(open) => (
        <Button
          size="sm"
          variant="ghost"
          icon={<ListChecks size={14} />}
          className={cx(value.length > 0 && "bg-accent/10 text-accent hover:bg-accent/16")}
          disabled={disabled || !columns.length}
          onClick={open}
        >
          {t("grid.columns")}
          {value.length > 0 && (
            <span className="ml-0.5 inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 text-[10px] font-semibold text-white tabular-nums">
              {value.length}
            </span>
          )}
        </Button>
      )}
      footer={(close) => (
        <ColumnList
          columns={columns}
          value={value}
          onApply={(v) => {
            close();
            onApply(v);
          }}
        />
      )}
    />
  );
}
