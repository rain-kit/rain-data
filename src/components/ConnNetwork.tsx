import { FolderOpen } from "lucide-react";
import type { KeyboardEvent, ReactNode } from "react";
import { connApi } from "../lib/api";
import { proxyLabel } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useSettings, useToast } from "../lib/store";
import type { ConnView, DbKind, ProxyKind, ProxyMode, SaveConnReq, SslMode } from "../lib/types";
import { Button, Field, Input, PasswordInput, Segmented, Select } from "./ui";

export interface NetForm {
  /** id 是设置里的 SSH 配置。 */
  ssh: { enabled: boolean; id: string };
  ssl: { mode: SslMode; caFile: string; certFile: string; keyFile: string; password: string };
  /** kind 是自定义代理的类型，只在 mode 为 custom 时用到。 */
  proxy: { mode: ProxyMode; kind: Exclude<ProxyKind, "none">; host: string; port: string; user: string; password: string };
}

export type NetErrors = Record<string, string | undefined>;

export function netFromConn(c: ConnView | null): NetForm {
  return {
    ssh: { enabled: !!c?.sshId, id: c?.sshId ?? "" },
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

export function netToReq(n: NetForm, kind: DbKind): Pick<SaveConnReq, "sshId" | "ssl" | "proxyMode" | "proxy"> {
  const { mode, ...p } = n.proxy;
  return {
    sshId: n.ssh.enabled ? n.ssh.id : "",
    // SQL Server 不能指定 CA，也不用客户端证书。
    ssl: {
      ...n.ssl,
      caFile: kind === "mssql" ? "" : n.ssl.caFile.trim(),
      certFile: kind === "mssql" ? "" : n.ssl.certFile.trim(),
      keyFile: kind === "mysql" || kind === "mssql" ? "" : n.ssl.keyFile.trim(),
    },
    proxyMode: mode,
    proxy:
      mode === "custom"
        ? { ...p, host: p.host.trim(), user: p.user.trim(), port: p.port.trim() ? Number(p.port) : 0 }
        : { kind: "none", port: 0 },
  };
}

const isPkcs12 = (f: string) => /\.(p12|pfx)$/i.test(f.trim());
export const isPort = (v: string) => /^\d+$/.test(v.trim()) && Number(v) >= 1 && Number(v) <= 65535;

/** 错误的键：ssh.id、ssl.*、proxy.*。 */
export function validateNet(n: NetForm, t: ReturnType<typeof useI18n>["t"], kind: DbKind): NetErrors {
  const e: NetErrors = {};
  if (n.ssh.enabled && !n.ssh.id) e["ssh.id"] = t("ssh.profileRequired");
  if (n.proxy.mode === "custom") {
    if (!n.proxy.host.trim()) e["proxy.host"] = t("err.conn.proxyRequired");
    if (!isPort(n.proxy.port)) e["proxy.port"] = t("editor.portInvalid");
  }
  // MySQL 没有单独的私钥一栏，只能用 PKCS#12 证书；SQL Server 没有客户端证书。
  if (kind === "mssql") return e;
  if (kind === "mysql") {
    if (n.ssl.mode !== "disable" && n.ssl.certFile.trim() && !isPkcs12(n.ssl.certFile)) e["ssl.certFile"] = t("ssl.mysqlPkcs12Required");
  } else if (n.ssl.mode !== "disable" && !isPkcs12(n.ssl.certFile) && !n.ssl.certFile.trim() !== !n.ssl.keyFile.trim()) {
    e[n.ssl.certFile.trim() ? "ssl.keyFile" : "ssl.certFile"] = t("err.conn.sslPairRequired");
  }
  return e;
}

export interface PanelProps {
  net: NetForm;
  /** key 是改动的字段对应的错误键，改动后清掉这个错误。 */
  onChange: (n: NetForm, key?: string) => void;
  errors: NetErrors;
  /** 已保存的密码种类，见 ConnView.savedSecrets。 */
  saved: string[];
  onEnter: (e: KeyboardEvent<HTMLInputElement>) => void;
}

export function FileInput({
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
  pick: "cert" | "key";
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

export function Section({ title, extra, children }: { title?: ReactNode; extra?: ReactNode; children: ReactNode }) {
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

/** prefer 为假时没有“服务器支持时加密”这一项，保存时后端把它改成不加密；verify 为真时只能选校验证书的方式。 */
export function SslPanel({ kind, prefer = true, verify, net, onChange, errors, saved, onEnter }: PanelProps & { kind: DbKind; prefer?: boolean; verify?: boolean }) {
  const { t } = useI18n();
  const ssl = net.ssl;
  const set = <K extends keyof NetForm["ssl"]>(k: K, v: NetForm["ssl"][K]) => onChange({ ...net, ssl: { ...ssl, [k]: v } }, `ssl.${k}`);
  const pkcs12 = isPkcs12(ssl.certFile);
  const verified = ssl.mode === "verifyCa" || ssl.mode === "verifyFull";
  // SQL Server 只能用系统信任的 CA 校验，并且一定核对主机名：没有“校验 CA”和各个证书文件，保存时后端把“校验 CA”改成“完全校验”。
  const mssql = kind === "mssql";
  const all: SslMode[] = verify ? ["verifyCa", "verifyFull"] : prefer ? ["disable", "prefer", "require", "verifyCa", "verifyFull"] : ["disable", "require", "verifyCa", "verifyFull"];
  const modes = mssql ? all.filter((m) => m !== "verifyCa") : all;
  const mode = (verify && !verified) || (mssql && verified) ? "verifyFull" : !prefer && ssl.mode === "prefer" ? "disable" : ssl.mode;
  return (
    <Section>
      <Field label={t("ssl.mode")} hint={t(mssql && mode === "verifyFull" ? "ssl.mode.verifyFullDescMssql" : `ssl.mode.${mode}Desc`)}>
        <Select<SslMode> value={mode} onChange={(v) => set("mode", v)} options={modes.map((m) => ({ value: m, label: t(`ssl.mode.${m}`) }))} />
      </Field>
      {mode !== "disable" && !mssql && (
        <>
          <Field label={t("ssl.caFile")} hint={t(kind === "dameng" ? "ssl.caFileHintDameng" : "ssl.caFileHint")}>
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
            (kind === "postgres" || kind === "dameng" || kind === "redis" || kind === "elasticsearch" || kind === "opensearch" || kind === "clickhouse") && (
              <Field label={t("ssl.keyFile")} error={errors["ssl.keyFile"]} hint={t(kind === "dameng" ? "ssl.keyFileHintDameng" : "ssl.keyFileHint")}>
                <FileInput pick="key" value={ssl.keyFile} invalid={!!errors["ssl.keyFile"]} onChange={(v) => set("keyFile", v)} onEnter={onEnter} />
              </Field>
            )
          )}
          {kind === "dameng" && !pkcs12 && ssl.keyFile.trim() && (
            <SecretInput
              label={t("ssl.keyPassword")}
              value={ssl.password}
              saved={saved.includes("ssl.password")}
              onChange={(v) => set("password", v)}
              onEnter={onEnter}
            />
          )}
        </>
      )}
    </Section>
  );
}

/** Oracle 的加密（TCPS）：证书在钱包里，按连接描述连接时是否加密由描述决定。 */
export function OracleSslPanel({
  net,
  onChange,
  saved,
  onEnter,
  mode,
  fixed,
  walletDir,
  certDn,
  onWalletDir,
  onCertDn,
}: PanelProps & {
  mode: SslMode;
  /** 是否加密由连接描述决定，这里只能选怎样校验。 */
  fixed: boolean;
  walletDir: string;
  certDn: string;
  onWalletDir: (v: string) => void;
  onCertDn: (v: string) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const ssl = net.ssl;
  const modes: SslMode[] = fixed ? ["verifyCa", "verifyFull"] : ["disable", "verifyCa", "verifyFull"];
  const browse = async () => {
    try {
      const p = await connApi.pickOracleWallet();
      if (p) onWalletDir(p);
    } catch (e) {
      toast.error(e);
    }
  };
  if (fixed && mode === "disable")
    return (
      <Section>
        <p className="text-xs text-muted">{t("ssl.oracle.descriptorPlain")}</p>
      </Section>
    );
  return (
    <Section>
      <Field label={t("ssl.mode")} hint={mode === "disable" ? t("ssl.mode.disableDesc") : `${t(`ssl.mode.${mode}Desc`)}${fixed ? "" : ` ${t("ssl.oracle.portHint")}`}`}>
        <Select<SslMode>
          value={mode}
          onChange={(v) => onChange({ ...net, ssl: { ...ssl, mode: v } }, "ssl.mode")}
          options={modes.map((m) => ({ value: m, label: t(`ssl.mode.${m}`) }))}
        />
      </Field>
      {mode !== "disable" && (
        <>
          <Field label={t("ssl.oracle.wallet")} hint={t("ssl.oracle.walletHint")}>
            <div className="flex gap-2">
              <Input mono className="min-w-0 flex-1" value={walletDir} onChange={(e) => onWalletDir(e.target.value)} onKeyDown={onEnter} />
              <Button type="button" icon={<FolderOpen size={14} />} onClick={browse}>
                {t("editor.browse")}
              </Button>
            </div>
          </Field>
          {walletDir.trim() && (
            <>
              <SecretInput
                label={t("ssl.oracle.walletPassword")}
                value={ssl.password}
                saved={saved.includes("ssl.password")}
                onChange={(v) => onChange({ ...net, ssl: { ...ssl, password: v } }, "ssl.password")}
                onEnter={onEnter}
              />
              <p className="-mt-1.5 text-xs text-muted">{t("ssl.oracle.walletPasswordHint")}</p>
            </>
          )}
          {mode === "verifyFull" && (
            <Field label={t("ssl.oracle.certDn")} hint={t("ssl.oracle.certDnHint")}>
              <Input mono placeholder="CN=db.example.com,O=Example" value={certDn} onChange={(e) => onCertDn(e.target.value)} onKeyDown={onEnter} />
            </Field>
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
  const def = proxyLabel(settings?.proxy);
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
        (def ? (
          <p className="text-xs text-muted">{t("proxy.defaultUses", { proxy: def })}</p>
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
