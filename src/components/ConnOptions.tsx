import { Database, Loader2, Lock, Plug, ShieldAlert } from "lucide-react";
import { useMemo } from "react";
import { systemLast, useDb } from "../lib/db";
import { colorClass } from "../lib/format";
import { connsByGroup, dbsByGroup } from "../lib/groups";
import { useI18n } from "../lib/i18n";
import type { ConnView } from "../lib/types";
import KindIcon from "./KindIcon";
import { cx, Tag, type SelectOption } from "./ui";

/** 选择连接的下拉项，和对象树一样显示类型图标、颜色、生产和只读标记、是否已打开；按连接分组排好，有分组时未分组的归到“未分组”下。 */
export function useConnOptions(conns: ConnView[]): SelectOption[] {
  const { t } = useI18n();
  const { states } = useDb();
  return useMemo(() => {
    const list = connsByGroup(conns);
    const grouped = list.some((c) => c.group);
    return list.map((c) => {
      const color = colorClass(c.color);
      const status = states[c.id]?.status;
      return {
        value: c.id,
        label: c.name,
        danger: c.production,
        icon: (
          <span className="flex items-center gap-1.5">
            <KindIcon kind={c.kind} size={14} />
            {color && <span className={cx("size-2 shrink-0 rounded-full", color)} />}
          </span>
        ),
        badges: (
          <>
            {c.production && (
              <span title={t("conn.production")}>
                <ShieldAlert size={12} className="shrink-0 text-red-500" />
              </span>
            )}
            {c.readOnly && (
              <span title={t("conn.readOnly")}>
                <Lock size={11} className="shrink-0 text-muted" />
              </span>
            )}
            {status === "opening" && <Loader2 size={12} className="shrink-0 animate-spin text-muted" />}
            {status === "open" && (
              <span title={t("info.status.open")} className="flex size-4 shrink-0 items-center justify-center rounded-full bg-emerald-500 text-white">
                <Plug size={11} />
              </span>
            )}
          </>
        ),
        group: grouped ? c.group || t("conn.ungrouped") : undefined,
      };
    });
  }, [conns, states, t]);
}

/** 数据库按对象树的顺序排好：数据库分组在前，未分组的在后，系统库都排在最后。group 是所在的数据库分组，没有分组时为空。 */
export function sortDbs(conn: ConnView, databases: string[]): { name: string; group: string }[] {
  const list = systemLast(conn.caps, databases);
  if (conn.caps.model !== "sql") return list.map((name) => ({ name, group: "" }));
  return dbsByGroup(conn, list);
}

/** 选择数据库的下拉项，和对象树一样显示数据库图标和系统库标记；按数据库分组排好，有分组时未分组的归到“未分组”下。 */
export function useDbOptions(conn: ConnView | undefined, databases: string[]): SelectOption[] {
  const { t } = useI18n();
  if (!conn) return [];
  const list = sortDbs(conn, databases);
  const grouped = list.some((d) => d.group);
  return list.map((d) => ({
    value: d.name,
    label: d.name,
    icon: <DbIcon />,
    badges: conn.caps.systemDatabases.includes(d.name) ? <Tag outline>{t("common.system")}</Tag> : undefined,
    group: grouped ? d.group || t("conn.ungrouped") : undefined,
  }));
}

export function DbIcon() {
  return <Database size={14} className="shrink-0 text-amber-600 dark:text-amber-400" />;
}
