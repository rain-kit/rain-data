import { Plus, X } from "lucide-react";
import { FILTER_OPS, NO_VALUE_OPS, type Condition, type FilterOp } from "../lib/filter";
import { useI18n } from "../lib/i18n";
import type { Column } from "../lib/types";
import { Button, IconButton, Input, Segmented, Select } from "./ui";

export const newCondition = (column = ""): Condition => ({ column, op: "eq", value: "", value2: "" });

interface Props {
  columns: Column[];
  conds: Condition[];
  any: boolean;
  onChange: (conds: Condition[], any: boolean) => void;
  /** 在值里按回车时应用。 */
  onApply: () => void;
}

/** 按列筛选：每行一个“列 运算符 值”，多个条件时选择全部满足或任一满足。 */
export default function FilterBuilder({ columns, conds, any, onChange, onApply }: Props) {
  const { t } = useI18n();
  const colOptions = columns.map((c) => ({ value: c.name, label: c.name, sub: c.typeName || undefined }));
  const opOptions = FILTER_OPS.map((op) => ({ value: op, label: t(`filter.op.${op}`) }));
  const update = (i: number, patch: Partial<Condition>) => onChange(conds.map((c, j) => (j === i ? { ...c, ...patch } : c)), any);
  const add = () => onChange([...conds, newCondition(columns[0]?.name)], any);
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onApply();
    }
  };

  if (!conds.length)
    return (
      <div className="flex h-8.5 items-center">
        <Button size="sm" variant="ghost" icon={<Plus size={14} />} disabled={!columns.length} onClick={add}>
          {t("filter.add")}
        </Button>
      </div>
    );

  return (
    <div className="flex flex-col gap-1.5">
      {conds.length > 1 && (
        <div className="flex h-8.5 items-center gap-2 text-xs text-muted">
          <span>{t("filter.match")}</span>
          <Segmented
            className="h-7.5"
            value={any ? "any" : "all"}
            options={[
              { value: "all", label: t("filter.all") },
              { value: "any", label: t("filter.any") },
            ]}
            onChange={(v) => onChange(conds, v === "any")}
          />
        </div>
      )}
      {conds.map((c, i) => {
        const noValue = NO_VALUE_OPS.includes(c.op);
        return (
          <div key={i} className="flex items-center gap-2">
            <Select className="w-52 shrink-0" value={c.column} options={colOptions} onChange={(column) => update(i, { column })} />
            <Select<FilterOp> className="w-36 shrink-0" value={c.op} options={opOptions} onChange={(op) => update(i, { op })} />
            {!noValue && (
              <div className="min-w-0 flex-1">
                <Input
                  mono
                  value={c.value}
                  placeholder={c.op === "in" || c.op === "notIn" ? t("filter.listPlaceholder") : t("filter.value")}
                  onChange={(e) => update(i, { value: e.target.value })}
                  onKeyDown={onKey}
                />
              </div>
            )}
            {c.op === "between" && (
              <>
                <span className="text-xs text-muted">{t("filter.and")}</span>
                <div className="min-w-0 flex-1">
                  <Input mono value={c.value2} placeholder={t("filter.value")} onChange={(e) => update(i, { value2: e.target.value })} onKeyDown={onKey} />
                </div>
              </>
            )}
            {noValue && <span className="flex-1" />}
            <IconButton label={t("filter.remove")} size="sm" onClick={() => onChange(conds.filter((_, j) => j !== i), any)}>
              <X size={14} />
            </IconButton>
            <IconButton label={t("filter.add")} size="sm" className={i === conds.length - 1 ? undefined : "invisible"} onClick={add}>
              <Plus size={14} />
            </IconButton>
          </div>
        );
      })}
    </div>
  );
}
