import { KeyRound } from "lucide-react";
import { useEffect, useState } from "react";
import { connAddress } from "../lib/format";
import { useDb } from "../lib/db";
import { useI18n } from "../lib/i18n";
import { Button, Dialog, Field, PasswordInput } from "./ui";

/** 不保存密码的连接打开时输入密码，本次运行中记住。 */
export default function PasswordDialog() {
  const { t } = useI18n();
  const { prompt } = useDb();
  const [password, setPassword] = useState("");
  useEffect(() => setPassword(""), [prompt]);
  if (!prompt) return null;
  const submit = () => prompt.answer(password);
  return (
    <Dialog
      open
      onClose={() => prompt.answer(null)}
      title={t("password.title")}
      width="max-w-sm"
      footer={
        <>
          <Button onClick={() => prompt.answer(null)}>{t("common.cancel")}</Button>
          <Button variant="primary" icon={<KeyRound size={14} />} onClick={submit}>
            {t("conn.connect")}
          </Button>
        </>
      }
    >
      <div className="mb-3 text-sm">
        <div className="font-medium">{prompt.conn.name}</div>
        <div className="truncate text-xs text-muted">{connAddress(prompt.conn)}</div>
      </div>
      <Field label={t("conn.password")} error={prompt.error} hint={t("password.hint")}>
        <PasswordInput autoFocus value={password} onChange={(e) => setPassword(e.target.value)} onKeyDown={(e) => e.key === "Enter" && submit()} />
      </Field>
    </Dialog>
  );
}
