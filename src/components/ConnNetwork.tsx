import { FolderOpen, Plus, Trash2 } from "lucide-react";
import type { KeyboardEvent, ReactNode } from "react";
import { connApi } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useSettings, useToast } from "../lib/store";
import type { ConnView, DbKind, ProxyKind, ProxyMode, SaveConnReq, SshAuth, SshHost, SslMode } from "../lib/types";
import { Button, Field, IconButton, Input, PasswordInput, Segmented, Select, SwitchRow } from "./ui";

/** 跳板机最多几级，与 src-tauri/src/core/ssh/mod.rs 一致。 */
const MAX_JUMPS = 5;

export interface HostForm {
  id: string;
  host: string;
  port: string;
  user: string;
  auth: SshAuth;
  keyFile: string;
  password: string;
  passphrase: string;
}

export interface NetForm {
  ssh: { enabled: boolean; server: HostForm; jumps: HostForm[] };
  ssl: { mode: SslMode; caFile: string; certFile: string; keyFile: string; password: string };
  /** kind 是自定义代理的类型，只在 mode 为 custom 时用到。 */
  proxy: { mode: ProxyMode; kind: Exclude<ProxyKind, "none">; host: string; port: string; user: string; password: string };
}

export type NetErrors = Record<string, string | undefined>;

const hostForm = (h?: SshHost): HostForm => ({
  id: h?.id ?? "",
  host: h?.host ?? "",
  port: h?.port ? String(h.port) : "",
  user: h?.user ?? "",
  auth: h?.auth ?? "password",
  keyFile: h?.keyFile ?? "",
  password: "",
  passphrase: "",
});

const toHost = (h: HostForm): SshHost => ({
  id: h.id || undefined,
  host: h.host.trim(),
  port: h.port.trim() ? Number(h.port) : 0,
  user: h.user.trim(),
  auth: h.auth,
  keyFile: h.keyFile.trim(),
  password: h.password,
  passphrase: h.passphrase,
});

export function netFromConn(c: ConnView | null): NetForm {
  return {
    ssh: { enabled: c?.ssh?.enabled ?? false, server: hostForm(c?.ssh), jumps: (c?.ssh?.jumps ?? []).map(hostForm) },
    ssl: {
      mode: c?.ssl?.mode ?? "prefer",
      caFile: c?.ssl?.caFile ?? "",
      certFile: c?.ssl?.certFile ?? "",
      keyFile: c?.ssl?.keyFile ?? "",
      password: "",
    },
    proxy: {
      mode: c?.proxyMode ?? "none",
      kind: c?.proxy?.kind === "http" ? "http" : "socks5",
      host: c?.proxy?.host ?? "",
      port: c?.proxy?.port ? String(c.proxy.port) : "",
      user: c?.proxy?.user ?? "",
      password: "",
    },
  };
}

export function netToReq(n: NetForm): Pick<SaveConnReq, "ssh" | "ssl" | "proxyMode" | "proxy"> {
  const { mode, ...p } = n.proxy;
  return {
    ssh: { enabled: n.ssh.enabled, ...toHost(n.ssh.server), id: undefined, jumps: n.ssh.jumps.map(toHost) },
    ssl: { ...n.ssl, caFile: n.ssl.caFile.trim(), certFile: n.ssl.certFile.trim(), keyFile: n.ssl.keyFile.trim() },
    proxyMode: mode,
    proxy:
      mode === "custom"
        ? { ...p, host: p.host.trim(), user: p.user.trim(), port: p.port.trim() ? Number(p.port) : 0 }
        : { kind: "none", port: 0 },
  };
}

const isPkcs12 = (f: string) => /\.(p12|pfx)$/i.test(f.trim());
const isPort = (v: string) => /^\d+$/.test(v.trim()) && Number(v) >= 1 && Number(v) <= 65535;

/** 错误的键：ssh.*、jump.<序号>.*、ssl.*、proxy.*。 */
export function validateNet(n: NetForm, t: ReturnType<typeof useI18n>["t"]): NetErrors {
  const e: NetErrors = {};
  const host = (h: HostForm, p: string) => {
    if (!h.host.trim()) e[`${p}.host`] = t("err.conn.sshHostRequired");
    if (h.port.trim() && !isPort(h.port)) e[`${p}.port`] = t("editor.portInvalid");
    if (!h.user.trim()) e[`${p}.user`] = t("err.conn.sshUserRequired");
    if (h.auth === "key" && !h.keyFile.trim()) e[`${p}.keyFile`] = t("err.conn.sshKeyRequired");
  };
  if (n.ssh.enabled) {
    host(n.ssh.server, "ssh");
    n.ssh.jumps.forEach((j, i) => host(j, `jump.${i}`));
  }
  if (n.proxy.mode === "custom") {
    if (!n.proxy.host.trim()) e["proxy.host"] = t("err.conn.proxyRequired");
    if (!isPort(n.proxy.port)) e["proxy.port"] = t("editor.portInvalid");
  }
  if (n.ssl.mode !== "disable" && !isPkcs12(n.ssl.certFile) && !n.ssl.certFile.trim() !== !n.ssl.keyFile.trim()) {
    e[n.ssl.certFile.trim() ? "ssl.keyFile" : "ssl.certFile"] = t("err.conn.sslPairRequired");
  }
  return e;
}

interface PanelProps {
  net: NetForm;
  /** key 是改动的字段对应的错误键，改动后清掉这个错误。 */
  onChange: (n: NetForm, key?: string) => void;
  errors: NetErrors;
  /** 已保存的密码种类，见 ConnView.savedSecrets。 */
  saved: string[];
  onEnter: (e: KeyboardEvent<HTMLInputElement>) => void;
}

function FileInput({
  value,
  invalid,
  placeholder,
  pick,
  onChange,
  onEnter,
}: {
  value: string;
  invalid?: boolean;
  placeholder?: string;
  pick: "sshKey" | "cert" | "key";
  onChange: (v: string) => void;
  onEnter: PanelProps["onEnter"];
}) {
  const { t } = useI18n();
  const toast = useToast();
  const browse = async () => {
    try {
      const p = await connApi.pickKeyFile(pick);
      if (p) onChange(p);
    } catch (e) {
      toast.error(e);
    }
  };
  return (
    <div className="flex gap-2">
      <Input mono className="flex-1" value={value} invalid={invalid} placeholder={placeholder} onChange={(e) => onChange(e.target.value)} onKeyDown={onEnter} />
      <Button type="button" icon={<FolderOpen size={14} />} onClick={browse}>
        {t("editor.browse")}
      </Button>
    </div>
  );
}

export function SecretInput({
  value,
  saved,
  onChange,
  onEnter,
  label,
}: {
  value: string;
  saved: boolean;
  onChange: (v: string) => void;
  onEnter: PanelProps["onEnter"];
  label: string;
}) {
  const { t } = useI18n();
  return (
    <Field label={label} className="min-w-0 flex-1" hint={saved ? t("editor.passwordKeep") : undefined}>
      <PasswordInput value={value} placeholder={saved ? "••••••" : ""} onChange={(e) => onChange(e.target.value)} onKeyDown={onEnter} />
    </Field>
  );
}

/** 一台 SSH 主机的地址和认证方式；prefix 是错误键和密码种类的前缀。 */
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
        <div className="flex items-start gap-3">
          <Field label={t("ssh.keyFile")} error={errors[`${prefix}.keyFile`]} className="min-w-0 flex-[3]">
            <FileInput
              pick="sshKey"
              value={h.keyFile}
              invalid={!!errors[`${prefix}.keyFile`]}
              placeholder="~/.ssh/id_ed25519"
              onChange={(v) => set("keyFile", v)}
              onEnter={onEnter}
            />
          </Field>
          <div className="flex min-w-0 flex-[2]">
            <SecretInput
              label={t("ssh.passphrase")}
              value={h.passphrase}
              saved={saved.includes(`${secretPrefix}.passphrase`)}
              onChange={(v) => set("passphrase", v)}
              onEnter={onEnter}
            />
          </div>
        </div>
      )}
      {h.auth === "agent" && <p className="text-xs text-muted">{t("ssh.agentHint")}</p>}
    </>
  );
}

function Section({ title, extra, children }: { title?: ReactNode; extra?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-3 rounded-xl border border-line bg-subtle/30 p-3.5">
      {(title || extra) && (
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs font-medium text-muted">{title}</span>
          {extra}
        </div>
      )}
      {children}
    </div>
  );
}

export function SshPanel({ net, onChange, errors, saved, onEnter }: PanelProps) {
  const { t } = useI18n();
  const ssh = net.ssh;
  const setSsh = (s: NetForm["ssh"], key?: string) => onChange({ ...net, ssh: s }, key);
  const setJump = (i: number, h: HostForm, key: string) => setSsh({ ...ssh, jumps: ssh.jumps.map((j, k) => (k === i ? h : j)) }, key);
  const addJump = () => setSsh({ ...ssh, jumps: [...ssh.jumps, hostForm({ host: "", port: 0, user: ssh.server.user, auth: "password" })] });
  const removeJump = (i: number) => setSsh({ ...ssh, jumps: ssh.jumps.filter((_, k) => k !== i) });

  return (
    <>
      <Section>
        <SwitchRow title={t("ssh.enable")} desc={t("ssh.enableDesc")} checked={ssh.enabled} onChange={(v) => setSsh({ ...ssh, enabled: v })} />
        {ssh.enabled && (
          <HostFields
            h={ssh.server}
            prefix="ssh"
            secretPrefix="ssh"
            errors={errors}
            saved={saved}
            onEnter={onEnter}
            onChange={(h, key) => setSsh({ ...ssh, server: h }, key)}
          />
        )}
      </Section>
      {ssh.enabled && (
        <Section
          title={t("ssh.jumps")}
          extra={
            ssh.jumps.length < MAX_JUMPS && (
              <Button size="sm" icon={<Plus size={13} />} onClick={addJump}>
                {t("ssh.addJump")}
              </Button>
            )
          }
        >
          {ssh.jumps.length === 0 ? (
            <p className="text-xs text-muted">{t("ssh.jumpsHint")}</p>
          ) : (
            ssh.jumps.map((j, i) => (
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
      )}
    </>
  );
}

/** prefer 为假时没有“服务器支持时加密”这一项，保存时后端把它改成不加密。 */
export function SslPanel({ kind, prefer = true, net, onChange, errors, saved, onEnter }: PanelProps & { kind: DbKind; prefer?: boolean }) {
  const { t } = useI18n();
  const ssl = net.ssl;
  const set = <K extends keyof NetForm["ssl"]>(k: K, v: NetForm["ssl"][K]) => onChange({ ...net, ssl: { ...ssl, [k]: v } }, `ssl.${k}`);
  const pkcs12 = isPkcs12(ssl.certFile);
  const modes: SslMode[] = prefer ? ["disable", "prefer", "require", "verifyCa", "verifyFull"] : ["disable", "require", "verifyCa", "verifyFull"];
  const mode = !prefer && ssl.mode === "prefer" ? "disable" : ssl.mode;
  return (
    <Section>
      <Field label={t("ssl.mode")} hint={t(`ssl.mode.${mode}Desc`)}>
        <Select<SslMode> value={mode} onChange={(v) => set("mode", v)} options={modes.map((m) => ({ value: m, label: t(`ssl.mode.${m}`) }))} />
      </Field>
      {mode !== "disable" && (
        <>
          <Field label={t("ssl.caFile")} hint={t("ssl.caFileHint")}>
            <FileInput pick="cert" value={ssl.caFile} onChange={(v) => set("caFile", v)} onEnter={onEnter} />
          </Field>
          <Field label={t("ssl.certFile")} error={errors["ssl.certFile"]} hint={t(kind === "mysql" ? "ssl.certFileHintMysql" : "ssl.certFileHint")}>
            <FileInput pick="cert" value={ssl.certFile} invalid={!!errors["ssl.certFile"]} onChange={(v) => set("certFile", v)} onEnter={onEnter} />
          </Field>
          {pkcs12 ? (
            <SecretInput
              label={t("ssl.pkcs12Password")}
              value={ssl.password}
              saved={saved.includes("ssl.password")}
              onChange={(v) => set("password", v)}
              onEnter={onEnter}
            />
          ) : (
            (kind === "postgres" || kind === "redis") && (
              <Field label={t("ssl.keyFile")} error={errors["ssl.keyFile"]} hint={t("ssl.keyFileHint")}>
                <FileInput pick="key" value={ssl.keyFile} invalid={!!errors["ssl.keyFile"]} onChange={(v) => set("keyFile", v)} onEnter={onEnter} />
              </Field>
            )
          )}
        </>
      )}
    </Section>
  );
}

export function ProxyFields({ net, onChange, errors, saved, onEnter }: PanelProps) {
  const { t } = useI18n();
  const { settings } = useSettings();
  const p = net.proxy;
  const set = <K extends keyof NetForm["proxy"]>(k: K, v: NetForm["proxy"][K]) => onChange({ ...net, proxy: { ...p, [k]: v } }, `proxy.${k}`);
  const def = settings?.proxy;
  const hint = p.mode === "none" ? undefined : t(net.ssh.enabled ? "proxy.hintSsh" : "proxy.hint");
  return (
    <>
      <Field label={t("proxy.kind")} hint={hint}>
        <Segmented<ProxyMode>
          value={p.mode}
          onChange={(v) => set("mode", v)}
          className="flex w-full [&>button]:flex-1 [&>button]:justify-center"
          options={[
            { value: "none", label: t("proxy.mode.none") },
            { value: "default", label: t("proxy.mode.default") },
            { value: "custom", label: t("proxy.mode.custom") },
          ]}
        />
      </Field>
      {p.mode === "default" &&
        (def && def.kind !== "none" ? (
          <p className="text-xs text-muted">
            {t("proxy.defaultUses", { proxy: `${def.kind === "http" ? "HTTP" : "SOCKS5"} ${def.host}:${def.port}` })}
          </p>
        ) : (
          <p className="text-xs text-amber-600 dark:text-amber-400">{t("proxy.defaultMissing")}</p>
        ))}
      {p.mode === "custom" && (
        <>
          <Field label={t("proxy.type")}>
            <Segmented<NetForm["proxy"]["kind"]>
              value={p.kind}
              onChange={(v) => set("kind", v)}
              className="self-start"
              options={[
                { value: "socks5", label: "SOCKS5" },
                { value: "http", label: "HTTP" },
              ]}
            />
          </Field>
          <div className="flex items-start gap-3">
            <Field label={t("editor.host")} error={errors["proxy.host"]} className="min-w-0 flex-1">
              <Input mono value={p.host} invalid={!!errors["proxy.host"]} onChange={(e) => set("host", e.target.value)} onKeyDown={onEnter} />
            </Field>
            <Field label={t("editor.port")} error={errors["proxy.port"]} className="w-28">
              <Input mono placeholder={p.kind === "http" ? "8080" : "1080"} value={p.port} invalid={!!errors["proxy.port"]} onChange={(e) => set("port", e.target.value)} onKeyDown={onEnter} />
            </Field>
          </div>
          <div className="flex items-start gap-3">
            <Field label={t("proxy.user")} className="min-w-0 flex-1">
              <Input mono value={p.user} placeholder={t("proxy.userPlaceholder")} onChange={(e) => set("user", e.target.value)} onKeyDown={onEnter} />
            </Field>
            <SecretInput label={t("conn.password")} value={p.password} saved={saved.includes("proxy.password")} onChange={(v) => set("password", v)} onEnter={onEnter} />
          </div>
        </>
      )}
    </>
  );
}
