import { Loader2, Play, ShieldAlert } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { errorMessage, routineApi } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { objLabel } from "../lib/objects";
import type { ObjRef, RoutineDef, RoutineMember } from "../lib/types";
import type { ObjTarget } from "./ObjectActions";
import { Button, Dialog, Field, Select, Tag } from "./ui";

/** 没有输入值的参数：OUT 参数和 PostgreSQL 的 RETURNS TABLE 列。 */
const outOnly = (mode: string) => mode === "OUT" || mode === "TABLE";

/** 包里的过程和函数，带上参数类型，区分同名的重载。 */
const memberLabel = (m: RoutineMember) =>
  `${m.name}(${m.params
    .filter((p) => p.mode !== "RETURN")
    .map((p) => `${p.name} ${p.dataType}`)
    .join(", ")})${m.returns ? ` → ${m.returns}` : ""}`;

/** 执行函数或存储过程：填写参数（SQL 表达式），预览调用语句，确认后在新的查询标签里执行。包先选择里面的过程或函数。 */
export default function CallDialog({ target, obj, onClose, onRun }: { target: ObjTarget; obj: ObjRef; onClose: () => void; onRun: (sql: string) => void }) {
  const { t } = useI18n();
  const { conn, database, schema } = target;
  const [def, setDef] = useState<RoutineDef | { error: string } | null>(null);
  const [values, setValues] = useState<string[]>([]);
  /** 选中的过程或函数在包里的序号。 */
  const [member, setMember] = useState(0);
  /** key 是生成它的参数，和当前的参数一致时才能执行。 */
  const [sql, setSql] = useState<({ sql: string } | { error: string }) & { key: string } | null>(null);

  useEffect(() => {
    routineApi.load(conn.id, database, schema, obj).then(
      (d) => {
        setDef(d);
        setValues((obj.kind === "package" ? (d.members?.[0]?.params ?? []) : d.params).map(() => ""));
      },
      (e) => setDef({ error: errorMessage(e) }),
    );
  }, []);

  const loaded = def && "params" in def ? def : null;
  const members = (obj.kind === "package" && loaded?.members) || [];
  /** 要执行的例程，包里没有公开的过程和函数时为 null。 */
  const callee = useMemo(() => {
    if (!loaded) return null;
    if (obj.kind !== "package") return { kind: obj.kind, package: "", name: obj.name, pipelined: !!loaded.pipelined, params: loaded.params };
    const m = loaded.members?.[member];
    return m ? { kind: m.returns ? ("function" as const) : ("procedure" as const), package: obj.name, name: m.name, pipelined: m.pipelined, params: m.params } : null;
  }, [loaded, member]);
  const params = callee?.params ?? [];
  const shown = params.map((p, i) => ({ p, i })).filter(({ p }) => p.mode !== "RETURN");
  const focus = shown.find(({ p }) => !outOnly(p.mode))?.i;
  const opaque = params.filter((p) => p.shape === "opaque");
  const key = JSON.stringify([member, values]);
  useEffect(() => {
    if (!callee) return;
    let stale = false;
    const timer = setTimeout(() => {
      routineApi.call(conn.id, { database, schema, ...callee, values }).then(
        (s) => !stale && setSql({ sql: s, key }),
        (e) => !stale && setSql({ error: errorMessage(e), key }),
      );
    }, 150);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [callee, key]);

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
            {obj.kind === "package" && members.length > 0 && (
              <Field label={t("routine.member")}>
                <Select
                  value={String(member)}
                  options={members.map((m, i) => ({ value: String(i), label: memberLabel(m) }))}
                  searchPlaceholder={members.length > 8 ? t("choice.search") : undefined}
                  emptyText={t("choice.none")}
                  onChange={(v) => {
                    setMember(Number(v));
                    setValues(members[Number(v)].params.map(() => ""));
                  }}
                />
              </Field>
            )}
            {!callee ? (
              <p className="text-xs text-muted">{t("routine.noMembers")}</p>
            ) : shown.length === 0 ? (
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
                    {shown.map(({ p, i }) => (
                      <tr key={i} className="border-t border-line">
                        <td className="px-2.5 py-1">
                          <div className="flex items-center gap-1.5">
                            <span className="min-w-0 font-mono break-all">{p.name || `$${i + 1}`}</span>
                            {p.mode !== "IN" && <Tag>{p.mode}</Tag>}
                          </div>
                        </td>
                        <td className="px-2.5 py-1 font-mono text-xs text-muted">{p.dataType}</td>
                        <td className="px-1.5 py-1">
                          <input
                            spellCheck={false}
                            autoComplete="off"
                            autoFocus={i === focus}
                            disabled={outOnly(p.mode)}
                            placeholder={outOnly(p.mode) ? "" : p.hasDefault ? t("routine.default") : "NULL"}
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
            {shown.length > 0 && <p className="text-xs text-muted">{t("routine.valueHint")}</p>}
            {opaque.length > 0 && (
              <p className="text-xs text-muted">{t("routine.opaqueHint", { names: opaque.map((p) => p.name || t("routine.returnValue")).join(", ") })}</p>
            )}
            {conn.production && (
              <div className="flex items-start gap-2 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-600 dark:text-red-400">
                <ShieldAlert size={14} className="mt-px shrink-0" />
                {t("obj.productionWarning", { name: conn.name })}
              </div>
            )}
            {callee && (
              <Field label={t("obj.sqlPreview")}>
                {sql && "error" in sql ? (
                  <div className="text-xs text-red-600 dark:text-red-400">{sql.error}</div>
                ) : (
                  <pre className="max-h-40 min-h-10 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-ink select-text">
                    {sql?.sql}
                  </pre>
                )}
              </Field>
            )}
          </>
        )}
      </div>
    </Dialog>
  );
}
