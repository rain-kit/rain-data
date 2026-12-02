import { ChevronDown, ChevronRight } from "lucide-react";
import { useState } from "react";
import { useI18n } from "../lib/i18n";
import type { Plan, PlanNode } from "../lib/types";
import ResultGrid from "./ResultGrid";

/** 执行计划：有列时是表格（MySQL），否则是树（PostgreSQL、SQLite）。 */
export default function PlanView({ plan }: { plan: Plan }) {
  if (plan.columns.length) return <ResultGrid columns={plan.columns} rows={plan.rows} />;
  return (
    <div className="min-h-0 flex-1 overflow-auto px-2 py-1.5 text-[12.5px] selectable">
      {plan.nodes.map((n, i) => (
        <Node key={i} node={n} />
      ))}
    </div>
  );
}

function Node({ node }: { node: PlanNode }) {
  const { t } = useI18n();
  const [open, setOpen] = useState(true);
  const leaf = node.children.length === 0;
  return (
    <div>
      <div className="flex gap-1 rounded px-1 py-1 hover:bg-subtle/60">
        <button
          className="mt-0.5 flex size-4 shrink-0 items-center justify-center rounded text-muted hover:text-ink disabled:invisible"
          disabled={leaf}
          onClick={() => setOpen(!open)}
        >
          {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        </button>
        <div className="min-w-0 flex-1">
          <div className="flex items-baseline gap-3">
            <span className="font-medium">{node.title}</span>
            {node.cost && (
              <span className="shrink-0 text-xs text-muted">
                {t("plan.cost")} <span className="font-mono text-ink">{node.cost}</span>
              </span>
            )}
            {node.rows && (
              <span className="shrink-0 text-xs text-muted">
                {t("plan.rows")} <span className="font-mono text-ink">{node.rows}</span>
              </span>
            )}
          </div>
          {node.details.length > 0 && (
            <div className="mt-0.5 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-muted">
              {node.details.map(([k, v], i) => (
                <span key={i} className="break-all">
                  {k}: <span className="font-mono text-ink/80">{v}</span>
                </span>
              ))}
            </div>
          )}
        </div>
      </div>
      {open && !leaf && (
        <div className="ml-[11px] border-l border-line pl-2">
          {node.children.map((c, i) => (
            <Node key={i} node={c} />
          ))}
        </div>
      )}
    </div>
  );
}
