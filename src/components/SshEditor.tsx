import { FileUp, Loader2, Pencil, PlugZap, Plus, Trash2 } from "lucide-react";
import { useEffect, useState, type KeyboardEvent } from "react";
import { sshApi } from "../lib/api";
import { keyTypeLabel, sshAddress } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useConns, useKeys, useSshProfiles, useToast } from "../lib/store";
import type { SshAuth, SshHost, SshKey, SshProfile, SshView } from "../lib/types";
import { isPort, SecretInput, Section, type NetErrors, type PanelProps } from "./ConnNetwork";
import KeyImportDialog from "./KeyImportDialog";
import { Button, Dialog, Field, IconButton, Input, Segmented, Select, SwitchRow } from "./ui";

/** 跳板机最多几级，与 src-tauri/src/core/ssh/mod.rs 一致。 */
const MAX_JUMPS = 5;
/** 与 src-tauri/src/model.rs 的 MAX_SSH_NAME_CHARS 一致。 */
const MAX_NAME_CHARS = 100;

interface HostForm {
  id: string;
  host: string;
  port: string;
  user: string;
  auth: SshAuth;
  keyId: string;
  password: string;
}

interface Form {
  name: string;
  server: HostForm;
  jumps: HostForm[];
}

const hostForm = (h?: SshHost): HostForm => ({
  id: h?.id ?? "",
  host: h?.host ?? "",
  port: h?.port ? String(h.port) : "",
  user: h?.user ?? "",
  auth: h?.auth ?? "password",
  keyId: h?.keyId ?? "",
  password: "",
});

const toHost = (h: HostForm): SshHost => ({
  id: h.id || undefined,
  host: h.host.trim(),
  port: h.port.trim() ? Number(h.port) : 0,
  user: h.user.trim(),
  auth: h.auth,
  keyId: h.auth === "key" ? h.keyId : "",
  password: h.password,
});

const formOf = (p: SshView | null): Form => ({ name: p?.name ?? "", server: hostForm(p?.server), jumps: (p?.jumps ?? []).map(hostForm) });

const toProfile = (f: Form, id: string): SshProfile => ({
  id,
  name: f.name.trim(),
  server: { ...toHost(f.server), id: undefined },
  jumps: f.jumps.map(toHost),
});

/** 错误的键：name、ssh.*、jump.<序号>.*。 */
function validate(f: Form, keys: SshKey[], t: ReturnType<typeof useI18n>["t"]): NetErrors {
  const e: NetErrors = {};
  if ([...f.name.trim()].length > MAX_NAME_CHARS) e.name = t("err.ssh.nameTooLong", { max: MAX_NAME_CHARS });
  const host = (h: HostForm, p: string) => {
    if (!h.host.trim()) e[`${p}.host`] = t("err.conn.sshHostRequired");
    if (h.port.trim() && !isPort(h.port)) e[`${p}.port`] = t("editor.portInvalid");
    if (!h.user.trim()) e[`${p}.user`] = t("err.conn.sshUserRequired");
    if (h.auth === "key" && !keys.some((k) => k.id === h.keyId)) e[`${p}.keyId`] = t(h.keyId ? "err.keyNotFound" : "err.conn.sshKeyRequired");
  };
  host(f.server, "ssh");
  f.jumps.forEach((j, i) => host(j, `jump.${i}`));
  return e;
}

/** 一台 SSH 主机的地址和认证方式；prefix 是错误键的前缀，secretPrefix 是密码种类的前缀。 */
function HostFields({
  h,
  prefix,
  secretPrefix,
  errors,
  saved,
  onEnter,
  onChange,
}: {
  h: HostForm;
  prefix: string;
  secretPrefix: string;
  errors: NetErrors;
  saved: string[];
  onEnter: PanelProps["onEnter"];
  onChange: (h: HostForm, key: string) => void;
}) {
  const { t } = useI18n();
  const { keys } = useKeys();
  const [importing, setImporting] = useState(false);
  const set = <K extends keyof HostForm>(k: K, v: HostForm[K]) => onChange({ ...h, [k]: v }, `${prefix}.${k}`);
  return (
    <>
      <div className="flex items-start gap-3">
        <Field label={t("editor.host")} error={errors[`${prefix}.host`]} className="min-w-0 flex-1">
          <Input mono value={h.host} invalid={!!errors[`${prefix}.host`]} onChange={(e) => set("host", e.target.value)} onKeyDown={onEnter} />
        </Field>
        <Field label={t("editor.port")} error={errors[`${prefix}.port`]} className="w-28">
          <Input mono placeholder="22" value={h.port} invalid={!!errors[`${prefix}.port`]} onChange={(e) => set("port", e.target.value)} onKeyDown={onEnter} />
        </Field>
      </div>
      <div className="flex items-start gap-3">
        <Field label={t("editor.user")} error={errors[`${prefix}.user`]} className="min-w-0 flex-1">
          <Input mono value={h.user} invalid={!!errors[`${prefix}.user`]} onChange={(e) => set("user", e.target.value)} onKeyDown={onEnter} />
        </Field>
        <Field label={t("ssh.auth")} className="min-w-0 flex-1">
          <Segmented<SshAuth>
            value={h.auth}
            onChange={(v) => set("auth", v)}
            className="flex w-full [&>button]:flex-1 [&>button]:justify-center"
            options={[
              { value: "password", label: t("ssh.auth.password") },
              { value: "key", label: t("ssh.auth.key") },
              { value: "agent", label: t("ssh.auth.agent") },
            ]}
          />
        </Field>
      </div>
      {h.auth === "password" && (
        <SecretInput
          label={t("conn.password")}
          value={h.password}
          saved={saved.includes(`${secretPrefix}.password`)}
          onChange={(v) => set("password", v)}
          onEnter={onEnter}
        />
      )}
      {h.auth === "key" && (
        <Field label={t("ssh.key")} error={errors[`${prefix}.keyId`]} hint={keys.length === 0 ? t("ssh.keyEmpty") : undefined}>
          <div className="flex gap-2">
            <Select
              className="min-w-0 flex-1"
              value={h.keyId}
              invalid={!!errors[`${prefix}.keyId`]}
              placeholder={t("ssh.keyPlaceholder")}
              searchPlaceholder={keys.length > 8 ? t("sshKey.search") : undefined}
              options={keys.map((k) => ({ value: k.id, label: k.name, sub: keyTypeLabel(k) }))}
              onChange={(v) => set("keyId", v)}
            />
            <Button icon={<FileUp size={14} />} onClick={() => setImporting(true)}>
              {t("sshKey.importTitle")}
            </Button>
          </div>
        </Field>
      )}
      <KeyImportDialog open={importing} onClose={() => setImporting(false)} onDone={(k) => set("keyId", k.id)} />
      {h.auth === "agent" && <p className="text-xs text-muted">{t("ssh.agentHint")}</p>}
    </>
  );
}

/** 新建（profile 为 null）或修改一个 SSH 配置。 */
export default function SshEditor({
  open,
  profile,
  onClose,
  onSaved,
}: {
  open: boolean;
  profile: SshView | null;
  onClose: () => void;
  onSaved?: (p: SshView) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const { conns } = useConns();
  const { refresh } = useSshProfiles();
  const { keys } = useKeys();
  const [f, setF] = useState<Form>(() => formOf(profile));
  const [errors, setErrors] = useState<NetErrors>({});
  const [busy, setBusy] = useState<"save" | "test" | null>(null);

  useEffect(() => {
    if (!open) return;
    setF(formOf(profile));
    setErrors({});
  }, [open, profile?.id]);

  const users = profile ? conns.filter((c) => c.sshId === profile.id).length : 0;
  const saved = profile?.savedSecrets ?? [];
  const server = toHost(f.server);

  const change = (next: Form, key?: string) => {
    setF(next);
    if (key) setErrors((cur) => (cur[key] ? { ...cur, [key]: undefined } : cur));
  };
  const setJump = (i: number, h: HostForm, key: string) => change({ ...f, jumps: f.jumps.map((j, k) => (k === i ? h : j)) }, key);
  const addJump = () => change({ ...f, jumps: [...f.jumps, hostForm({ host: "", port: 0, user: f.server.user, auth: "password" })] });
  const removeJump = (i: number) => change({ ...f, jumps: f.jumps.filter((_, k) => k !== i) });

  const check = () => {
    const errs = validate(f, keys, t);
    setErrors(errs);
    return !Object.values(errs).some(Boolean);
  };

  const submit = async () => {
    if (busy || !check()) return;
    setBusy("save");
    try {
      const v = await sshApi.save(toProfile(f, profile?.id ?? ""));
      await refresh();
      toast.success(t(profile ? "sshEdit.saved" : "sshEdit.created"));
      onSaved?.(v);
      onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const test = async () => {
    if (busy || !check()) return;
    setBusy("test");
    try {
      const ms = await sshApi.test(toProfile(f, profile?.id ?? ""));
      toast.success(t("sshEdit.testOk", { ms }));
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const onEnter = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") submit();
  };

  return (
    <Dialog
      open={open}
      onClose={busy ? undefined : onClose}
      divided
      bodyClassName="px-5 py-3.5"
      width="max-w-xl"
      title={
        <span className="flex items-center gap-2">
          <span className="truncate">{t(profile ? "sshEdit.titleEdit" : "sshEdit.titleNew")}</span>
          {profile?.name && <span className="truncate text-xs font-normal text-muted">· {profile.name}</span>}
        </span>
      }
      footer={
        <>
          <Button icon={busy === "test" ? <Loader2 size={14} className="animate-spin" /> : <PlugZap size={14} />} onClick={test} disabled={!!busy}>
            {t(busy === "test" ? "editor.testing" : "editor.test")}
          </Button>
          <span className="flex-1" />
          <Button onClick={onClose} disabled={!!busy}>
            {t("common.cancel")}
          </Button>
          <Button variant="primary" icon={busy === "save" ? <Loader2 size={14} className="animate-spin" /> : undefined} onClick={submit} disabled={!!busy}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        {users > 0 && <p className="text-xs text-amber-600 dark:text-amber-400">{t("sshEdit.shared", { count: users })}</p>}
        <Section>
          <Field label={t("sshEdit.name")} error={errors.name}>
            <Input
              autoFocus={!profile}
              value={f.name}
              invalid={!!errors.name}
              placeholder={server.host && server.user ? sshAddress(server) : t("sshEdit.namePlaceholder")}
              onChange={(e) => change({ ...f, name: e.target.value }, "name")}
              onKeyDown={onEnter}
            />
          </Field>
          <HostFields
            h={f.server}
            prefix="ssh"
            secretPrefix="ssh"
            errors={errors}
            saved={saved}
            onEnter={onEnter}
            onChange={(h, key) => change({ ...f, server: h }, key)}
          />
        </Section>
        <Section
          title={t("ssh.jumps")}
          extra={
            f.jumps.length < MAX_JUMPS && (
              <Button size="sm" icon={<Plus size={13} />} onClick={addJump}>
                {t("ssh.addJump")}
              </Button>
            )
          }
        >
          {f.jumps.length === 0 ? (
            <p className="text-xs text-muted">{t("ssh.jumpsHint")}</p>
          ) : (
            f.jumps.map((j, i) => (
              <div key={j.id || `new-${i}`} className="flex flex-col gap-3 rounded-lg border border-line bg-surface p-3">
                <div className="flex items-center justify-between">
                  <span className="text-xs font-medium">{t("ssh.jumpN", { n: i + 1 })}</span>
                  <IconButton label={t("common.delete")} size="sm" onClick={() => removeJump(i)}>
                    <Trash2 size={14} />
                  </IconButton>
                </div>
                <HostFields
                  h={j}
                  prefix={`jump.${i}`}
                  secretPrefix={`jump.${j.id}`}
                  errors={errors}
                  saved={j.id ? saved : []}
                  onEnter={onEnter}
                  onChange={(h, key) => setJump(i, h, key)}
                />
              </div>
            ))
          )}
        </Section>
      </div>
    </Dialog>
  );
}

/** 经过跳板机时的路线：经 a → b 登录 c。 */
export function sshRoute(p: SshProfile, t: ReturnType<typeof useI18n>["t"]) {
  const server = sshAddress(p.server);
  return p.jumps?.length ? t("ssh.route", { jumps: p.jumps.map(sshAddress).join(" → "), server }) : server;
}

/** 连接编辑窗口的 SSH 页：选择设置里的 SSH 配置，或者就地新建、修改。 */
export function SshPanel({ net, onChange, errors }: Pick<PanelProps, "net" | "onChange" | "errors">) {
  const { t } = useI18n();
  const { profiles } = useSshProfiles();
  // undefined 表示没有打开编辑窗口，null 表示新建。
  const [editing, setEditing] = useState<SshView | null | undefined>(undefined);
  const ssh = net.ssh;
  const selected = profiles.find((p) => p.id === ssh.id);
  const set = (s: typeof ssh) => onChange({ ...net, ssh: s }, "ssh.id");

  return (
    <>
      <Section>
        <SwitchRow
          title={t("ssh.enable")}
          desc={t("ssh.enableDesc")}
          checked={ssh.enabled}
          onChange={(v) => set({ enabled: v, id: ssh.id || (v && profiles.length === 1 ? profiles[0].id : "") })}
        />
        {ssh.enabled && (
          <Field
            label={t("ssh.profile")}
            error={errors["ssh.id"]}
            hint={selected ? sshRoute(selected, t) : profiles.length === 0 ? t("ssh.profileEmpty") : undefined}
          >
            <div className="flex gap-2">
              <Select
                className="min-w-0 flex-1"
                value={ssh.id}
                invalid={!!errors["ssh.id"]}
                placeholder={t("ssh.profilePlaceholder")}
                searchPlaceholder={profiles.length > 8 ? t("ssh.profileSearch") : undefined}
                options={profiles.map((p) => ({ value: p.id, label: p.name, sub: sshAddress(p.server) }))}
                onChange={(id) => set({ ...ssh, id })}
              />
              <Button icon={<Pencil size={14} />} disabled={!selected} onClick={() => setEditing(selected)}>
                {t("common.edit")}
              </Button>
              <Button icon={<Plus size={14} />} onClick={() => setEditing(null)}>
                {t("ssh.new")}
              </Button>
            </div>
          </Field>
        )}
      </Section>
      <SshEditor
        open={editing !== undefined}
        profile={editing ?? null}
        onClose={() => setEditing(undefined)}
        onSaved={(p) => set({ enabled: true, id: p.id })}
      />
    </>
  );
}
