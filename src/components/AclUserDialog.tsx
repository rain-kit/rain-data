import { useEffect, useMemo, useState } from "react";
import { Button, Confirm, Dialog, Field, Input, PasswordInput, Segmented, SwitchRow, TextArea } from "./ui";
import { errorMessage } from "../lib/api";
import { kvApi, type AclEdit, type AclUser } from "../lib/kv";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ConnView, KvServerInfo } from "../lib/types";

interface Form {
  name: string;
  enabled: boolean;
  nopass: boolean;
  keepHashes: boolean;
  password: string;
  keys: string;
  channels: string;
  commands: string;
  selectors: string;
}

const words = (s: string) => s.split(/\s+/).filter(Boolean);

function toForm(u: AclUser | null): Form {
  if (!u) return { name: "", enabled: true, nopass: false, keepHashes: false, password: "", keys: "", channels: "", commands: "", selectors: "" };
  const commands = u.commands[0] === "-@all" ? u.commands.slice(1) : u.commands;
  return {
    name: u.name,
    enabled: u.enabled,
    nopass: u.nopass,
    keepHashes: true,
    password: "",
    keys: u.keys.filter((k) => k !== "resetkeys").join(" "),
    channels: u.channels.filter((c) => c !== "resetchannels").join(" "),
    commands: commands.join(" "),
    selectors: u.selectors.join("\n"),
  };
}

/** 和后端一致：6.2 起有频道，7.0 起有选择器；6.x 时从显示的版本（如 `Redis 6.2.14`）取次版本号。 */
function level(kv: KvServerInfo) {
  const minor = Number(kv.version.split(" ").at(-1)?.split(".")[1]) || 0;
  return { channels: kv.major > 6 || (kv.major === 6 && minor >= 2), selectors: kv.major >= 7 };
}

/** 新建或编辑 ACL 用户：按表单整个重建用户，保存前预览要执行的命令。 */
export default function AclUserDialog({
  conn,
  kv,
  user,
  onClose,
  onSaved,
}: {
  conn: ConnView;
  kv: KvServerInfo;
  /** 编辑的用户，新建时为空。 */
  user: AclUser | null;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const lv = level(kv);
  const [form, setForm] = useState<Form>(() => toForm(user));
  const [persist, setPersist] = useState(true);
  const [preview, setPreview] = useState<{ lines: string[] } | { error: string } | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [saving, setSaving] = useState(false);
  const set = (patch: Partial<Form>) => setForm((f) => ({ ...f, ...patch }));
  const original = user?.name ?? "";
  const hashes = user?.hashes ?? [];

  const edit = useMemo<AclEdit>(
    () => ({
      name: form.name.trim(),
      enabled: form.enabled,
      nopass: form.nopass,
      hashes: form.keepHashes ? hashes : [],
      passwords: form.password ? [form.password] : [],
      keys: words(form.keys),
      channels: lv.channels ? words(form.channels) : [],
      commands: words(form.commands),
      selectors: lv.selectors ? form.selectors.split("\n").map((s) => s.trim()).filter(Boolean) : [],
      flags: user?.flags ?? [],
    }),
    [form],
  );
  const noLogin = !edit.nopass && !edit.hashes.length && !edit.passwords.length;

  useEffect(() => {
    let stale = false;
    const timer = setTimeout(() => {
      kvApi.aclPreview(conn.id, original, edit).then(
        (lines) => !stale && setPreview({ lines }),
        (e) => !stale && setPreview({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [edit]);

  const save = async () => {
    setSaving(true);
    try {
      await kvApi.aclSave(conn.id, original, edit, persist);
      toast.success(t("server.acl.saved", { name: edit.name }));
      onSaved();
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };
  const submit = () => (conn.production ? setConfirming(true) : save());

  return (
    <Dialog
      open
      onClose={() => !saving && onClose()}
      title={user ? t("server.acl.editTitle", { name: user.name }) : t("server.acl.addTitle")}
      width="max-w-2xl"
      divided
      footer={
        <>
          <Button onClick={onClose} disabled={saving}>
            {t("common.cancel")}
          </Button>
          <Button variant="primary" disabled={saving || !edit.name || !preview || "error" in preview} onClick={submit}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <Field label={t("server.acl.name")}>
          <Input autoFocus={!user} className="font-mono" value={form.name} onChange={(e) => set({ name: e.target.value })} />
        </Field>
        <SwitchRow title={t("server.acl.on")} desc={t("server.acl.enabledHint")} checked={form.enabled} onChange={(enabled) => set({ enabled })} />
        <Field label={t("server.acl.password")} error={noLogin ? t("server.acl.noLogin") : undefined}>
          <Segmented
            className="self-start"
            value={form.nopass ? "nopass" : "password"}
            onChange={(v) => set({ nopass: v === "nopass" })}
            options={[
              { value: "password", label: t("server.acl.usePassword") },
              { value: "nopass", label: t("server.acl.nopass") },
            ]}
          />
          {!form.nopass && (
            <div className="mt-1 flex flex-col gap-2">
              {hashes.length > 0 && (
                <label className="flex cursor-pointer items-center gap-2 text-[13px]">
                  <input
                    type="checkbox"
                    className="accent-[var(--color-accent)]"
                    checked={form.keepHashes}
                    onChange={(e) => set({ keepHashes: e.target.checked })}
                  />
                  {t("server.acl.keepPasswords", { count: hashes.length })}
                </label>
              )}
              <PasswordInput
                value={form.password}
                autoComplete="new-password"
                placeholder={t(user ? "server.acl.newPasswordHint" : "server.acl.newPassword")}
                onChange={(e) => set({ password: e.target.value })}
              />
            </div>
          )}
        </Field>
        <Field label={t("server.acl.keys")} hint={t("server.acl.keysHint")}>
          <TextArea className="font-mono" rows={2} value={form.keys} onChange={(e) => set({ keys: e.target.value })} />
        </Field>
        {lv.channels && (
          <Field label={t("server.acl.channels")} hint={t("server.acl.channelsHint")}>
            <TextArea className="font-mono" rows={2} value={form.channels} onChange={(e) => set({ channels: e.target.value })} />
          </Field>
        )}
        <Field label={t("server.acl.commands")} hint={t("server.acl.commandsHint")}>
          <TextArea className="font-mono" rows={3} value={form.commands} onChange={(e) => set({ commands: e.target.value })} />
        </Field>
        {lv.selectors && (
          <Field label={t("server.acl.selectors")} hint={t("server.acl.selectorsHint")}>
            <TextArea className="font-mono" rows={2} value={form.selectors} onChange={(e) => set({ selectors: e.target.value })} />
          </Field>
        )}
        <SwitchRow title={t("server.acl.persist")} desc={t("server.acl.persistHint")} checked={persist} onChange={setPersist} />
        <Field label={t("server.acl.preview")} hint={kv.mode === "cluster" ? t("server.acl.clusterHint") : undefined}>
          <div className="max-h-32 overflow-auto rounded-lg border border-line bg-subtle/40 px-2.5 py-1.5 font-mono text-xs break-all whitespace-pre-wrap select-text">
            {!preview ? "…" : "error" in preview ? <span className="text-red-600 dark:text-red-400">{preview.error}</span> : preview.lines.join("\n")}
          </div>
        </Field>
      </div>
      <Confirm
        open={confirming}
        title={t("server.acl.productionTitle")}
        message={t("server.acl.productionMessage", { name: edit.name, conn: conn.name })}
        confirmText={t("common.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirming(false)}
      />
    </Dialog>
  );
}
