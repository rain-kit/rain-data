import { useEffect, useState } from "react";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { Button, Dialog, Field, Input } from "./ui";

/** 填写查询名称：新建时 where 是保存到的位置（连接 · 数据库）。submit 失败时把错误显示在名称下方。 */
export interface SavedQueryTask {
  title: string;
  name: string;
  where?: string;
  submit: (name: string) => Promise<unknown>;
}

export default function SavedQueryDialog({ task, onClose }: { task: SavedQueryTask | null; onClose: () => void }) {
  const { t } = useI18n();
  const [name, setName] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!task) return;
    setName(task.name);
    setError("");
    setBusy(false);
  }, [task]);

  const submit = async () => {
    if (!task || busy) return;
    const v = name.trim();
    if (!v) return setError(t("err.objectNameEmpty"));
    setBusy(true);
    try {
      await task.submit(v);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={!!task}
      onClose={onClose}
      title={task?.title ?? ""}
      width="max-w-sm"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={busy} onClick={submit}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <Field label={t("savedQuery.name")} error={error} hint={task?.where ? t("savedQuery.location", { where: task.where }) : undefined}>
        <Input
          autoFocus
          value={name}
          invalid={!!error}
          onFocus={(e) => e.currentTarget.select()}
          onChange={(e) => {
            setName(e.target.value);
            if (error) setError("");
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") submit();
          }}
        />
      </Field>
    </Dialog>
  );
}
