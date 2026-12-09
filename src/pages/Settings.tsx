import { ArrowLeft, ArrowUpCircle, Database, Globe, Keyboard, Monitor, Moon, Network, Pencil, Plus, RefreshCw, Settings2, Sun, Trash2 } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import FontSelect from "../components/FontSelect";
import KeymapSettings from "../components/KeymapSettings";
import PageHeader from "../components/PageHeader";
import SshEditor, { sshRoute } from "../components/SshEditor";
import UpdateRouteMenu from "../components/UpdateRouteMenu";
import { Button, Card, Confirm, cx, Field, IconButton, Input, PasswordInput, Segmented, Select, Switch } from "../components/ui";
import { errorMessage, settingsApi, sshApi } from "../lib/api";
import { formatNumber } from "../lib/format";
import { useI18n, type Language } from "../lib/i18n";
import { useConns, useSettings, useSshProfiles, useToast, useUpdate } from "../lib/store";
import type { DataSettings, EditorSettings, LintMode, ProxyInput, ProxyKind, ProxySettings, SettingsInput, SshView, ThemeMode } from "../lib/types";

/** 与后端 config.rs 的范围一致。 */
const FONT_SIZES = Array.from({ length: 25 }, (_, i) => i + 8);
const PAGE_SIZE = { min: 10, max: 100_000 };
const MAX_ROWS = { min: 100, max: 1_000_000 };
const NULL_TEXT_MAX = 20;

/** 输入完成（失焦或回车）后才保存。 */
function TextInput({ value, placeholder, maxLength, mono, onCommit }: { value: string; placeholder?: string; maxLength?: number; mono?: boolean; onCommit: (v: string) => void }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  const commit = (raw: string) => raw.trim() !== value && onCommit(raw.trim());
  return (
    <div className="w-56 shrink-0">
      <Input
        mono={mono}
        placeholder={placeholder}
        maxLength={maxLength}
        value={v}
        onChange={(e) => setV(e.target.value)}
        onBlur={(e) => commit(e.currentTarget.value)}
        onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
      />
    </div>
  );
}

/** 整数输入框：失焦或回车后保存；超出范围或不是整数时标红，不保存，失焦后恢复原值。Esc 放弃这次输入。 */
function NumberInput({ value, min, max, onCommit }: { value: number; min: number; max: number; onCommit: (v: number) => void }) {
  const { t } = useI18n();
  const [v, setV] = useState(String(value));
  const cancelled = useRef(false);
  useEffect(() => setV(String(value)), [value]);
  const n = Number(v.trim());
  const valid = /^\d+$/.test(v.trim()) && n >= min && n <= max;
  return (
    <div className="w-32 shrink-0">
      <Input
        mono
        inputMode="numeric"
        className="text-right tabular-nums"
        value={v}
        invalid={!valid}
        title={valid ? undefined : t("settings.rangeHint", { min: formatNumber(min), max: formatNumber(max) })}
        onChange={(e) => setV(e.target.value)}
        onBlur={() => {
          if (cancelled.current || !valid) setV(String(value));
          else if (n !== value) onCommit(n);
          cancelled.current = false;
        }}
        onKeyDown={(e) => {
          if (e.key !== "Enter" && e.key !== "Escape") return;
          e.preventDefault();
          cancelled.current = e.key === "Escape";
          e.currentTarget.blur();
        }}
      />
    </div>
  );
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section>
      <h2 className="mb-2 px-1 text-xs font-semibold tracking-wide text-muted">{title}</h2>
      <Card className="divide-y divide-line [&>*]:px-4 [&>*]:py-3.5">{children}</Card>
    </section>
  );
}

function Row({ title, desc, children }: { title: string; desc?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <div className="text-sm">{title}</div>
        {desc && <div className="mt-0.5 truncate text-xs text-muted">{desc}</div>}
      </div>
      {children}
    </div>
  );
}

const proxyForm = (p: ProxySettings) => ({ kind: p.kind, host: p.host, port: String(p.port), user: p.user });

/** 默认代理：表单改完后点保存才生效，可以先测试。 */
function ProxySection({ proxy }: { proxy: ProxySettings }) {
  const { t } = useI18n();
  const toast = useToast();
  const { saveProxy } = useSettings();
  const { conns } = useConns();
  const [form, setForm] = useState(() => proxyForm(proxy));
  const [password, setPassword] = useState("");
  const [clearPassword, setClearPassword] = useState(false);
  const [busy, setBusy] = useState<"test" | "save" | null>(null);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [confirmOff, setConfirmOff] = useState(false);

  // 保存后或导入设置后，表单换成新的设置。
  const saved = JSON.stringify(proxy);
  useEffect(() => {
    setForm(proxyForm(proxy));
    setPassword("");
    setClearPassword(false);
  }, [saved]);

  const set = (patch: Partial<typeof form>) => {
    setForm((f) => ({ ...f, ...patch }));
    setResult(null);
  };
  const port = Number(form.port);
  const portOk = /^\d+$/.test(form.port.trim()) && port >= 1 && port <= 65535;
  const enabled = form.kind !== "none";
  const dirty = JSON.stringify(form) !== JSON.stringify(proxyForm(proxy)) || !!password || clearPassword;
  const input = (): ProxyInput => ({ ...form, host: form.host.trim(), user: form.user.trim(), port, password, clearPassword });
  const using = conns.filter((c) => c.proxyMode === "default").length;

  const test = async () => {
    setBusy("test");
    setResult(null);
    try {
      const ms = await settingsApi.testProxy(input());
      setResult({ ok: true, text: t("settings.proxy.testOk", { ms }) });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(null);
    }
  };
  const save = async () => {
    setBusy("save");
    try {
      await saveProxy(input());
      toast.success(t("settings.proxy.saved"));
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <Group title={t("settings.proxy")}>
        <Row title={t("settings.proxy.kind")}>
          <Segmented<ProxyKind>
            value={form.kind}
            onChange={(kind) => set({ kind })}
            options={[
              { value: "none", label: t("settings.proxy.kind.none") },
              { value: "socks5", label: "SOCKS5" },
              { value: "http", label: "HTTP" },
            ]}
          />
        </Row>
        {enabled && (
          <div className="flex flex-col gap-3">
            <div className="grid grid-cols-[1fr_7rem] gap-3">
              <Field label={t("editor.host")}>
                <Input mono value={form.host} placeholder="127.0.0.1" onChange={(e) => set({ host: e.target.value })} />
              </Field>
              <Field label={t("editor.port")}>
                <Input mono value={form.port} invalid={!portOk} inputMode="numeric" onChange={(e) => set({ port: e.target.value })} />
              </Field>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("proxy.user")}>
                <Input mono value={form.user} placeholder={t("proxy.userPlaceholder")} onChange={(e) => set({ user: e.target.value })} />
              </Field>
              <Field
                label={t("conn.password")}
                extra={
                  proxy.hasPassword && (
                    <button
                      type="button"
                      className="text-xs text-accent hover:underline"
                      onClick={() => {
                        setClearPassword((v) => !v);
                        setPassword("");
                        setResult(null);
                      }}
                    >
                      {t(clearPassword ? "settings.proxy.keepPassword" : "settings.proxy.clearPassword")}
                    </button>
                  )
                }
              >
                <PasswordInput
                  value={password}
                  disabled={clearPassword}
                  placeholder={clearPassword ? t("settings.proxy.passwordCleared") : proxy.hasPassword ? t("settings.proxy.passwordSaved") : undefined}
                  onChange={(e) => {
                    setPassword(e.target.value);
                    setResult(null);
                  }}
                />
              </Field>
            </div>
          </div>
        )}
        <div className="flex items-center gap-2">
          <div
            className={cx(
              "min-w-0 flex-1 text-xs break-words",
              result ? (result.ok ? "text-emerald-600 dark:text-emerald-400" : "text-red-600 dark:text-red-400") : "text-muted",
            )}
          >
            {result?.text ?? (busy === "test" ? t("settings.proxy.testing") : null)}
          </div>
          <Button size="sm" disabled={!enabled || !portOk || !!busy} onClick={test}>
            {t("settings.proxy.test")}
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={!dirty || (enabled && !portOk) || !!busy}
            onClick={() => (!enabled && proxy.kind !== "none" && using > 0 ? setConfirmOff(true) : save())}
          >
            {t("common.save")}
          </Button>
        </div>
      </Group>
      <p className="-mt-3 px-1 text-xs leading-relaxed text-muted">{t("settings.proxyDesc")}</p>
      <Confirm
        open={confirmOff}
        title={t("settings.proxy.disableTitle")}
        message={t("settings.proxy.disableMessage", { count: using })}
        confirmText={t("settings.proxy.disable")}
        danger
        onConfirm={save}
        onClose={() => setConfirmOff(false)}
      />
    </>
  );
}

/** SSH 配置：连接在 SSH 页选择，多个连接可以共用一个。 */
function SshSection() {
  const { t } = useI18n();
  const toast = useToast();
  const { profiles, loaded, refresh } = useSshProfiles();
  const { conns } = useConns();
  // undefined 表示没有打开编辑窗口，null 表示新建。
  const [editing, setEditing] = useState<SshView | null | undefined>(undefined);
  const [removing, setRemoving] = useState<SshView | null>(null);
  const usersOf = (id: string) => conns.filter((c) => c.sshId === id);

  const askRemove = (p: SshView) => {
    const users = usersOf(p.id);
    if (users.length) toast.error(t("err.ssh.inUse", { count: users.length, names: users.map((c) => c.name).join(", ") }));
    else setRemoving(p);
  };
  const remove = async (p: SshView) => {
    try {
      await sshApi.remove(p.id);
      await refresh();
      toast.success(t("settings.ssh.deleted"));
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <>
      <Group title={t("settings.ssh")}>
        {profiles.map((p) => {
          const users = usersOf(p.id).length;
          return (
            <Row key={p.id} title={p.name} desc={`${sshRoute(p, t)} · ${t(users ? "settings.ssh.used" : "settings.ssh.unused", { count: users })}`}>
              <div className="flex items-center gap-1">
                <IconButton label={t("common.edit")} onClick={() => setEditing(p)}>
                  <Pencil size={14} />
                </IconButton>
                <IconButton label={t("common.delete")} tone="danger" onClick={() => askRemove(p)}>
                  <Trash2 size={14} />
                </IconButton>
              </div>
            </Row>
          );
        })}
        <div className="flex items-center gap-2">
          <div className="min-w-0 flex-1 text-xs text-muted">{loaded && profiles.length === 0 ? t("settings.ssh.empty") : null}</div>
          <Button size="sm" icon={<Plus size={13} />} onClick={() => setEditing(null)}>
            {t("ssh.new")}
          </Button>
        </div>
      </Group>
      <p className="-mt-3 px-1 text-xs leading-relaxed text-muted">{t("settings.sshDesc")}</p>
      <SshEditor open={editing !== undefined} profile={editing ?? null} onClose={() => setEditing(undefined)} />
      <Confirm
        open={!!removing}
        title={t("settings.ssh.deleteTitle")}
        message={t("settings.ssh.deleteMessage", { name: removing?.name ?? "" })}
        confirmText={t("common.delete")}
        danger
        onConfirm={() => removing && remove(removing)}
        onClose={() => setRemoving(null)}
      />
    </>
  );
}

type Section = "system" | "data" | "proxy" | "ssh" | "keys";

/** 离开设置页再回来时停在上次看的分类。 */
let lastSection: Section = "system";

/** 打开设置时可以直接进入的分类。 */
export type SettingsSection = Section;

export default function Settings({ section, onBack }: { section?: SettingsSection | null; onBack: () => void }) {
  const { t } = useI18n();
  const { settings: s, save } = useSettings();
  const toast = useToast();
  const { info: updateInfo, checking, check, setDialogOpen } = useUpdate();
  const [currentId, setCurrentId] = useState<Section>(section ?? lastSection);
  const scrollRef = useRef<HTMLDivElement>(null);
  const newVersion = updateInfo?.hasUpdate ? updateInfo.latest : undefined;
  // 从欢迎页等入口指定分类时，进来就停在那一页，离开后再回来也还在。
  useEffect(() => {
    if (!section) return;
    lastSection = section;
    setCurrentId(section);
  }, [section]);
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [currentId]);
  const header = (
    <PageHeader
      title={t("nav.settings")}
      actions={
        <Button variant="ghost" icon={<ArrowLeft size={15} />} onClick={onBack}>
          {t("nav.main")}
        </Button>
      }
    />
  );
  if (!s) return header;

  const update = (patch: Partial<SettingsInput>) => save(patch).catch(toast.error);
  const updateEditor = (patch: Partial<EditorSettings>) => update({ editor: { ...s.editor, ...patch } });
  const updateData = (patch: Partial<DataSettings>) => update({ data: { ...s.data, ...patch } });

  const system = (
    <>
      <Group title={t("settings.appearance")}>
        <Row title={t("settings.theme")}>
          <Segmented<ThemeMode>
            value={s.theme}
            onChange={(theme) => update({ theme })}
            options={[
              { value: "system", label: <><Monitor size={14} />{t("settings.theme.system")}</> },
              { value: "light", label: <><Sun size={14} />{t("settings.theme.light")}</> },
              { value: "dark", label: <><Moon size={14} />{t("settings.theme.dark")}</> },
            ]}
          />
        </Row>
        <Row title={t("settings.language")}>
          <Select<Language>
            className="w-36"
            value={s.language}
            onChange={(language) => update({ language })}
            options={[
              { value: "system", label: t("settings.language.system") },
              { value: "zh-CN", label: "简体中文" },
              { value: "zh-TW", label: "繁體中文" },
              { value: "en", label: "English" },
            ]}
          />
        </Row>
      </Group>

      <Group title={t("settings.editor")}>
        <Row title={t("settings.fontFamily")} desc={t("settings.fontFamilyDesc")}>
          <FontSelect value={s.editor.fontFamily} onChange={(fontFamily) => updateEditor({ fontFamily })} />
        </Row>
        <Row title={t("settings.fontSize")} desc={t("settings.fontSizeDesc")}>
          <Select
            className="w-24"
            value={String(s.editor.fontSize)}
            onChange={(v) => updateEditor({ fontSize: Number(v) })}
            options={FONT_SIZES.map((n) => ({ value: String(n), label: String(n) }))}
          />
        </Row>
        <Row title={t("settings.restoreTabs")} desc={t("settings.restoreTabsDesc")}>
          <Switch checked={s.editor.restoreTabs} label={t("settings.restoreTabs")} onChange={(restoreTabs) => updateEditor({ restoreTabs })} />
        </Row>
        <Row title={t("settings.lint")} desc={t("settings.lintDesc")}>
          <Select<LintMode>
            className="w-44"
            value={s.editor.lint}
            onChange={(lint) => updateEditor({ lint })}
            options={[
              { value: "full", label: t("settings.lint.full") },
              { value: "syntax", label: t("settings.lint.syntax") },
              { value: "off", label: t("settings.lint.off") },
            ]}
          />
        </Row>
      </Group>

      <Group title={t("settings.about")}>
        <Row title="Rain Data" desc={newVersion ? t("update.found", { version: newVersion }) : t("settings.aboutDesc")}>
          <div className="flex items-center gap-3">
            <span className="relative font-mono text-xs text-muted">
              v{s.version}
              {newVersion && <span className="absolute -top-1 -right-2 size-2 rounded-full bg-red-500" />}
            </span>
            <UpdateRouteMenu onPick={check}>
              {(open) => (
                <Button
                  size="sm"
                  icon={<RefreshCw size={13} className={checking ? "animate-spin" : undefined} />}
                  disabled={checking}
                  onClick={open}
                  title={updateInfo?.checkedAt && t("update.lastChecked", { time: new Date(updateInfo.checkedAt).toLocaleString() })}
                >
                  {t(checking ? "update.checking" : "update.check")}
                </Button>
              )}
            </UpdateRouteMenu>
            {newVersion && (
              <Button size="sm" variant="primary" icon={<ArrowUpCircle size={13} />} onClick={() => setDialogOpen(true)}>
                {t("update.update")}
              </Button>
            )}
          </div>
        </Row>
      </Group>
    </>
  );

  const data = (
    <Group title={t("settings.data")}>
      <Row title={t("settings.pageSize")} desc={t("settings.pageSizeDesc", { min: formatNumber(PAGE_SIZE.min), max: formatNumber(PAGE_SIZE.max) })}>
        <NumberInput value={s.data.pageSize} {...PAGE_SIZE} onCommit={(pageSize) => updateData({ pageSize })} />
      </Row>
      <Row title={t("settings.maxRows")} desc={t("settings.maxRowsDesc", { min: formatNumber(MAX_ROWS.min), max: formatNumber(MAX_ROWS.max) })}>
        <NumberInput value={s.data.maxRows} {...MAX_ROWS} onCommit={(maxRows) => updateData({ maxRows })} />
      </Row>
      <Row title={t("settings.nullText")} desc={t("settings.nullTextDesc")}>
        <TextInput mono value={s.data.nullText} maxLength={NULL_TEXT_MAX} onCommit={(nullText) => updateData({ nullText })} />
      </Row>
    </Group>
  );

  const sections: { id: Section; icon: ReactNode; label: string; badge?: boolean; content: ReactNode }[] = [
    { id: "system", icon: <Settings2 size={15} />, label: t("settings.system"), badge: !!newVersion, content: system },
    { id: "data", icon: <Database size={15} />, label: t("settings.data"), content: data },
    { id: "proxy", icon: <Globe size={15} />, label: t("settings.proxy"), content: <ProxySection proxy={s.proxy} /> },
    { id: "ssh", icon: <Network size={15} />, label: t("settings.ssh"), content: <SshSection /> },
    { id: "keys", icon: <Keyboard size={15} />, label: t("keys.title"), content: <KeymapSettings /> },
  ];
  const current = sections.find((x) => x.id === currentId) ?? sections[0];

  return (
    <>
      {header}
      <div ref={scrollRef} className="min-h-0 flex-1 overflow-y-auto px-6 pb-8 [scrollbar-gutter:stable_both-edges]">
        <div className="mx-auto flex max-w-4xl gap-6">
          <nav className="sticky top-0 flex w-48 shrink-0 flex-col gap-0.5 self-start">
            {sections.map((x) => (
              <button
                key={x.id}
                onClick={() => {
                  lastSection = x.id;
                  setCurrentId(x.id);
                }}
                className={cx(
                  "flex h-8 items-center gap-2 rounded-lg px-2.5 text-left text-sm transition-colors",
                  x.id === current.id ? "bg-subtle font-medium text-ink" : "text-muted hover:bg-subtle hover:text-ink",
                )}
              >
                {x.icon}
                <span className="min-w-0 flex-1 truncate">{x.label}</span>
                {x.badge && <span className="size-2 shrink-0 rounded-full bg-red-500" />}
              </button>
            ))}
          </nav>
          <div className="flex min-w-0 flex-1 flex-col gap-6">{current.content}</div>
        </div>
      </div>
    </>
  );
}
