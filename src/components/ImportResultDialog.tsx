import { CircleAlert, CircleCheck, CircleX } from "lucide-react";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import type { ImportConnFailure } from "../lib/types";
import { Button, cx, Dialog } from "./ui";

/** 导入连接的结果：error 表示整个文件没有导入；settings 表示文件里的设置已经替换。 */
export type ImportOutcome = { imported: number; settings?: boolean; failed: ImportConnFailure[] } | { error: unknown };

/** 导入连接后弹出：成功时给出导入了几个连接，失败或有连接跳过时列出原因。 */
export default function ImportResultDialog({ result, onClose }: { result: ImportOutcome | null; onClose: () => void }) {
  const { t } = useI18n();
  if (!result) return null;

  const failed = "error" in result ? [] : result.failed;
  const imported = "error" in result ? 0 : result.imported;
  const settings = "error" in result ? false : !!result.settings;
  const nothing = !("error" in result) && !imported && !settings && !failed.length;
  const tone = "error" in result || (!imported && !settings) ? "error" : failed.length ? "partial" : "success";

  const message =
    "error" in result
      ? errorMessage(result.error)
      : nothing
        ? t("err.import.empty")
        : failed.length
          ? imported
            ? t("backup.resultPartial", { count: imported, failed: failed.length })
            : t("backup.resultNone", { count: failed.length })
          : imported
            ? t(settings ? "backup.importedWithSettings" : "backup.imported", { count: imported })
            : t("backup.importedSettingsOnly");

  const icon = {
    success: <CircleCheck size={14} />,
    partial: <CircleAlert size={14} />,
    error: <CircleX size={14} />,
  }[tone];
  const color = {
    success: "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
    partial: "bg-amber-500/12 text-amber-600 dark:text-amber-400",
    error: "bg-red-500/12 text-red-600 dark:text-red-400",
  }[tone];
  const title = { success: "backup.resultSuccess", partial: "backup.resultPartialTitle", error: "backup.resultFailed" } as const;

  return (
    <Dialog
      open
      onClose={onClose}
      title={
        <span className="flex items-center gap-2">
          <span className={cx("flex size-6 items-center justify-center rounded-md", color)}>{icon}</span>
          {t(title[tone])}
        </span>
      }
      width="max-w-md"
      footer={
        <Button variant="primary" autoFocus onClick={onClose}>
          {t("common.confirm")}
        </Button>
      }
    >
      <p className="text-sm whitespace-pre-wrap break-words">{message}</p>
      {failed.length > 0 && (
        <ul className="mt-3 flex max-h-64 flex-col gap-2 overflow-y-auto rounded-lg border border-line bg-subtle/40 p-3 text-xs">
          {failed.map((f, i) => (
            <li key={i} className="min-w-0">
              <div className="truncate font-medium">{f.name || t("backup.unnamed")}</div>
              <div className="mt-0.5 whitespace-pre-wrap break-words text-muted">{errorMessage(f.error)}</div>
            </li>
          ))}
        </ul>
      )}
    </Dialog>
  );
}
