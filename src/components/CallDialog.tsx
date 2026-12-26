import { Loader2, Play, ShieldAlert } from "lucide-react";
import { useEffect, useState } from "react";
import { errorMessage, routineApi } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { objLabel } from "../lib/objects";
import type { ObjRef, RoutineDef } from "../lib/types";
import type { ObjTarget } from "./ObjectActions";
import { Button, Dialog, Field, Tag } from "./ui";

/** 没有输入值的参数：OUT 参数和 PostgreSQL 的 RETURNS TABLE 列。 */
const outOnly = (mode: string) => mode === "OUT" || mode === "TABLE";

/** 执行函数或存储过程：填写参数（SQL 表达式），预览调用语句，确认后在新的查询标签里执行。 */
export default function CallDialog({ target, obj, onClose, onRun }: { target: ObjTarget; obj: ObjRef; onClose: () => void; onRun: (sql: string) => void }) {
  const { t } = useI18n();
  const { conn, database, schema } = target;
  const [def, setDef] = useState<RoutineDef | { error: string } | null>(null);
  const [values, setValues] = useState<string[]>([]);
  /** key 是生成它的参数，和当前的参数一致时才能执行。 */
  const [sql, setSql] = useState<({ sql: string } | { error: string }) & { key: string } | null>(null);

  useEffect(() => {
    routineApi.load(conn.id, database, schema, obj).then(
      (d) => {
        setDef(d);
        setValues(d.params.map(() => ""));
      },
      (e) => setDef({ error: errorMessage(e) }),
    );
  }, []);

  const params = def && "params" in def ? def.params : null;
  const key = JSON.stringify(values);
  useEffect(() => {
    if (!params) return;
    let stale = false;
    const timer = setTimeout(() => {
      routineApi.call(conn.id, { database, schema, kind: obj.kind, name: obj.name, params, values }).then(
        (s) => !stale && setSql({ sql: s, key }),
        (e) => !stale && setSql({ error: errorMessage(e), key }),
      );
    }, 150);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [params, key]);

  const ready = !!sql && "sql" in sql && sql.key === key;
  const run = () => ready && onRun(sql.sql);

  return (
    <Dialog
      open
      onClose={onClose}
      title={t("routine.callTitle", { name: objLabel(obj) })}
      width="max-w-2xl"
      divided
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant={conn.production ? "danger" : "primary"} icon={<Play size={14} />} disabled={!ready} onClick={run}>
            {t("obj.execute")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4 text-sm">
        {!def ? (
          <div className="flex h-24 items-center justify-center gap-2 text-muted">
            <Loader2 size={14} className="animate-spin" />
            {t("common.loading")}
          </div>
        ) : "error" in def ? (
          <div className="text-red-600 dark:text-red-400">{def.error}</div>
        ) : (
          <>
            {def.params.length === 0 ? (
              <p className="text-xs text-muted">{t("routine.noParams")}</p>
            ) : (
              <div className="max-h-72 overflow-auto rounded-lg border border-line">
                <table className="w-full text-[13px]">
                  <thead className="sticky top-0 bg-subtle text-xs text-muted">
                    <tr>
                      <th className="px-2.5 py-1.5 text-left font-medium">{t("routine.param")}</th>
                      <th className="px-2.5 py-1.5 text-left font-medium">{t("routine.type")}</th>
                      <th className="w-1/2 px-2.5 py-1.5 text-left font-medium">{t("routine.value")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {def.params.map((p, i) => (
                      <tr key={i} className="border-t border-line">
                        <td className="px-2.5 py-1">
                          <span className="mr-1.5 font-mono">{p.name || `$${i + 1}`}</span>
                          {p.mode !== "IN" && <Tag>{p.mode}</Tag>}
                        </td>
                        <td className="px-2.5 py-1 font-mono text-xs text-muted">{p.dataType}</td>
                        <td className="px-1.5 py-1">
                          <input
                            spellCheck={false}
                            autoComplete="off"
                            autoFocus={i === def.params.findIndex((x) => !outOnly(x.mode))}
                            disabled={outOnly(p.mode)}
                            placeholder={outOnly(p.mode) ? "" : "NULL"}
                            className="h-7 w-full rounded border border-line bg-surface px-2 font-mono text-xs outline-none placeholder:text-muted/50 focus:border-accent disabled:opacity-40"
                            value={values[i] ?? ""}
                            onChange={(e) => setValues((v) => v.map((x, j) => (j === i ? e.target.value : x)))}
                            onKeyDown={(e) => e.key === "Enter" && run()}
                          />
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            {def.params.length > 0 && <p className="text-xs text-muted">{t("routine.valueHint")}</p>}
            {conn.production && (
              <div className="flex items-start gap-2 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-600 dark:text-red-400">
                <ShieldAlert size={14} className="mt-px shrink-0" />
                {t("obj.productionWarning", { name: conn.name })}
              </div>
            )}
            <Field label={t("obj.sqlPreview")}>
              {sql && "error" in sql ? (
                <div className="text-xs text-red-600 dark:text-red-400">{sql.error}</div>
              ) : (
                <pre className="max-h-40 min-h-10 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-ink select-text">
                  {sql?.sql}
                </pre>
              )}
            </Field>
          </>
        )}
      </div>
    </Dialog>
  );
}
