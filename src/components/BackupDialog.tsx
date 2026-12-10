import { Download, Loader2, Upload } from "lucide-react";
import { useEffect, useState } from "react";
import { connFileApi, ErrorCode, errorCode } from "../lib/api";
import { fileName } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ImportOutcome } from "./ImportResultDialog";
import { Button, Dialog, Field, PasswordInput } from "./ui";

/** 导出时 ids 为空表示全部；导入时 path 是已经选好并检查过格式的文件。 */
export type BackupTask = { mode: "export"; ids: string[] } | { mode: "import"; path: string };

/** 导出时设置、导入时输入导出密码：连接里的密码用它加密后放在导出文件里。
 *  导入时密码错误留在对话框里重新输入，其他结果关闭对话框后交给 onImported。 */
export default function BackupDialog({
  task,
  onClose,
  onImported,
}: {
  task: BackupTask | null;
  onClose: () => void;
  onImported: (r: ImportOutcome) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState("");
  const [confirmError, setConfirmError] = useState("");
  const [busy, setBusy] = useState(false);
  const exporting = task?.mode === "export";

  useEffect(() => {
    setPassword("");
    setConfirm("");
    setError("");
    setConfirmError("");
  }, [task]);

  const submit = async () => {
    if (!task || busy) return;
    if (!password) {
      setError(t("backup.passwordRequired"));
      return;
    }
    if (task.mode === "export" && password !== confirm) {
      setConfirmError(t("backup.passwordMismatch"));
      return;
    }
    setBusy(true);
    try {
      if (task.mode === "export") {
        const r = await connFileApi.exportTo(task.ids, password);
        if (!r) return;
        toast.success(t("backup.exported", { count: r.connections, file: fileName(r.path) }));
      } else {
        const r = await connFileApi.importFrom(task.path, password);
        onImported({ imported: r.connections, settings: r.settings, failed: r.failed });
      }
      onClose();
    } catch (e) {
      if (errorCode(e) === ErrorCode.connFilePasswordWrong) setError(t("err.connFilePasswordWrong"));
      else if (task.mode === "import") {
        onClose();
        onImported({ error: e });
      } else toast.error(e);
    } finally {
      setBusy(false);
    }
  };

  const desc = !task
    ? ""
    : task.mode === "import"
      ? t("backup.importDesc", { file: fileName(task.path) })
      : task.ids.length > 0
        ? t("backup.exportSelectedDesc")
        : t("backup.exportAllDesc");

  return (
    <Dialog
      open={!!task}
      onClose={busy ? undefined : onClose}
      title={
        <span className="flex items-center gap-2">
          <span className="flex size-6 items-center justify-center rounded-md bg-accent/12 text-accent">
            {exporting ? <Upload size={14} /> : <Download size={14} />}
          </span>
          {t(exporting ? "backup.exportTitle" : "backup.importTitle")}
        </span>
      }
      width="max-w-md"
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </Button>
          <Button variant="primary" icon={busy ? <Loader2 size={14} className="animate-spin" /> : undefined} onClick={submit} disabled={busy}>
            {t(exporting ? "backup.export" : "backup.import")}
          </Button>
        </>
      }
    >
      <p className="mb-3 text-sm text-muted">{desc}</p>
      <div className="flex flex-col gap-3">
        <Field label={t("backup.password")} error={error || undefined} hint={!error && exporting ? t("backup.passwordHint") : undefined}>
          <PasswordInput
            autoFocus
            value={password}
            invalid={!!error}
            onChange={(e) => {
              setPassword(e.target.value);
              setError("");
            }}
            onKeyDown={(e) => e.key === "Enter" && submit()}
          />
        </Field>
        {exporting && (
          <Field label={t("backup.passwordConfirm")} error={confirmError || undefined}>
            <PasswordInput
              value={confirm}
              invalid={!!confirmError}
              onChange={(e) => {
                setConfirm(e.target.value);
                setConfirmError("");
              }}
              onKeyDown={(e) => e.key === "Enter" && submit()}
            />
          </Field>
        )}
        {exporting && <p className="text-xs text-muted">{t("backup.filesHint")}</p>}
      </div>
    </Dialog>
  );
}
