import { Braces, Plus, SquareTerminal, X } from "lucide-react";
import { useI18n } from "../lib/i18n";
import { opHasValue, opsFor, type DocFilter, type FilterOp, type FilterRule, type SearchField } from "../lib/search";
import { Button, cx, IconButton, Input, Segmented, Select, TextArea } from "./ui";

export type FilterMode = "filter" | "dsl";

/** 文档筛选：按字段添加条件（AND / OR），可以切换成手写 Query DSL。 */
export default function SearchFilter({
  fields,
  filter,
  onChange,
  mode,
  onMode,
  dsl,
  onDsl,
  dslError,
  onApply,
  onOpenConsole,
}: {
  /** 可以作为条件的字段，见 filterFields。 */
  fields: SearchField[];
  filter: DocFilter;
  onChange: (f: DocFilter) => void;
  mode: FilterMode;
  onMode: (m: FilterMode) => void;
  /** DSL 模式下 query 部分的 JSON 文本。 */
  dsl: string;
  onDsl: (text: string) => void;
  dslError?: string;
  onApply: () => void;
  onOpenConsole: () => void;
}) {
  const { t } = useI18n();
  const setRule = (i: number, r: Partial<FilterRule>) => onChange({ ...filter, rules: filter.rules.map((x, j) => (j === i ? { ...x, ...r } : x)) });
  const addRule = () => {
    const f = fields[0];
    if (!f) return;
    onChange({ ...filter, rules: [...filter.rules, { field: f.path, type: f.type, op: opsFor(f.type)[0], value: "", nested: f.nested }] });
  };
  const pickField = (i: number, path: string) => {
    const f = fields.find((x) => x.path === path);
    if (!f) return;
    const ops = opsFor(f.type);
    const cur = filter.rules[i];
    setRule(i, { field: f.path, type: f.type, nested: f.nested, op: ops.includes(cur.op) ? cur.op : ops[0] });
  };
  const enter = (e: React.KeyboardEvent) => e.key === "Enter" && onApply();

  return (
    <div className="flex shrink-0 flex-col gap-2 border-b border-line bg-subtle/30 px-3 py-2">
      <div className="flex items-center gap-2">
        <Segmented
          value={mode}
          onChange={onMode}
          options={[
            { value: "filter" as const, label: t("search.filter.conditions") },
            { value: "dsl" as const, label: <span className="flex items-center gap-1"><Braces size={13} />DSL</span> },
          ]}
        />
        {mode === "filter" && (
          <>
            <Input
              className="h-8 min-w-0 flex-1 text-[13px]"
              placeholder={t("search.filter.quickPlaceholder")}
              value={filter.text ?? ""}
              onChange={(e) => onChange({ ...filter, text: e.target.value })}
              onKeyDown={enter}
            />
            {filter.rules.length > 1 && (
              <Segmented
                value={filter.logic}
                onChange={(logic) => onChange({ ...filter, logic })}
                options={[
                  { value: "and" as const, label: "AND" },
                  { value: "or" as const, label: "OR" },
                ]}
              />
            )}
            <Button size="sm" icon={<Plus size={14} />} disabled={!fields.length} onClick={addRule}>
              {t("search.filter.add")}
            </Button>
          </>
        )}
        {mode === "dsl" && <span className="flex-1 text-xs text-muted">{t("search.filter.dslHint")}</span>}
        <Button size="sm" icon={<SquareTerminal size={14} />} onClick={onOpenConsole}>
          {t("search.filter.openInConsole")}
        </Button>
        <Button size="sm" variant="primary" onClick={onApply}>
          {t("search.filter.apply")}
        </Button>
      </div>
      {mode === "dsl" ? (
        <div className="flex flex-col gap-1">
          <TextArea
            rows={6}
            className="font-mono text-[13px]"
            value={dsl}
            invalid={!!dslError}
            placeholder={'{\n  "match_all": {}\n}'}
            onChange={(e) => onDsl(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                onApply();
              }
            }}
          />
          {dslError && <span className="text-xs text-red-600 dark:text-red-400">{dslError}</span>}
        </div>
      ) : (
        filter.rules.map((r, i) => {
          const ops = opsFor(r.type);
          return (
            <div key={i} className={cx("flex items-center gap-2", r.disabled && "opacity-50")}>
              <input type="checkbox" checked={!r.disabled} title={t("search.filter.enabled")} onChange={(e) => setRule(i, { disabled: !e.target.checked })} />
              <Select
                size="sm"
                className="w-56"
                value={r.field}
                searchPlaceholder={t("search.filter.fieldSearch")}
                options={fields.map((f) => ({ value: f.path, label: f.path, sub: f.type }))}
                onChange={(v) => pickField(i, v)}
              />
              <Select<FilterOp> size="sm" className="w-36" value={r.op} options={ops.map((op) => ({ value: op, label: t(`search.op.${op}`) }))} onChange={(op) => setRule(i, { op })} />
              {opHasValue(r.op) && (
                <Input
                  mono
                  className="h-8 min-w-0 flex-1 text-[13px]"
                  placeholder={r.op === "in" ? t("search.filter.inPlaceholder") : r.op === "between" ? t("search.filter.from") : ""}
                  value={r.value}
                  onChange={(e) => setRule(i, { value: e.target.value })}
                  onKeyDown={enter}
                />
              )}
              {r.op === "between" && (
                <Input
                  mono
                  className="h-8 min-w-0 flex-1 text-[13px]"
                  placeholder={t("search.filter.to")}
                  value={r.value2 ?? ""}
                  onChange={(e) => setRule(i, { value2: e.target.value })}
                  onKeyDown={enter}
                />
              )}
              {!opHasValue(r.op) && <span className="flex-1" />}
              <IconButton label={t("common.delete")} size="sm" onClick={() => onChange({ ...filter, rules: filter.rules.filter((_, j) => j !== i) })}>
                <X size={14} />
              </IconButton>
            </div>
          );
        })
      )}
    </div>
  );
}
