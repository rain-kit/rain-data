import { Lock, ShieldAlert } from "lucide-react";
import { useI18n } from "../lib/i18n";
import type { ConnView } from "../lib/types";

/** 标签工具栏右侧的连接标记：生产环境、只读。 */
export default function ConnFlags({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  return (
    <>
      {conn.production && (
        <span
          title={t("editor.productionDesc")}
          className="flex shrink-0 items-center gap-1 rounded-md bg-red-500/12 px-1.5 py-0.5 text-[11px] font-medium text-red-600 dark:text-red-400"
        >
          <ShieldAlert size={12} />
          {t("conn.production")}
        </span>
      )}
      {conn.readOnly && (
        <span title={t("editor.readOnlyDesc")} className="flex shrink-0 items-center gap-1 rounded-md bg-subtle px-1.5 py-0.5 text-[11px] text-muted">
          <Lock size={12} />
          {t("conn.readOnly")}
        </span>
      )}
    </>
  );
}
