import { Check, Loader2, Lock, Plus, RefreshCw, Search, ShieldCheck, Trash2, User, UserPlus, Users, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import ConnFlags from "../components/ConnFlags";
import { SqlViewer } from "../components/SqlEditor";
import { Button, ComboInput, Confirm, cx, Dialog, Empty, Field, IconButton, Input, PasswordInput, Segmented, Select, SwitchRow, Tag } from "../components/ui";
import { errorMessage, userApi } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { isRelation } from "../lib/objects";
import { useToast } from "../lib/store";
import type { ConnView, Grant, UserDef, UserInfo, UserItem } from "../lib/types";

interface Props {
  conn: ConnView;
  onDirty: (dirty: boolean) => void;
}

type Page = "general" | "server" | "objects" | "sql";
/** 选中的账户，new 表示正在新建。 */
type Pick = { name: string; host: string } | "new";

const newUser = (info: UserInfo): UserDef => ({
  name: "",
  host: info.host ? "%" : "",
  plugin: "",
  password: "",
  expire: "",
  expireDays: 0,
  expired: false,
  locked: false,
  login: true,
  superuser: false,
  createDb: false,
  createRole: false,
  inherit: true,
  replication: false,
  bypassRls: false,
  connLimit: -1,
  validUntil: "",
  comment: "",
  global: [],
  globalGrant: false,
  grants: [],
});

const sameAccount = (a: Pick | null, b: { name: string; host: string }) => !!a && a !== "new" && a.name === b.name && a.host === b.host;

const toggle = (list: string[], name: string, on: boolean) => (on ? [...new Set([...list, name])] : list.filter((x) => x !== name)).sort();

/** 用户和权限：左侧是账户列表，右侧编辑选中账户的属性、服务器权限和库表授权，保存前可以预览语句。 */
export default function UsersTab({ conn, onDirty }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const db = useDb();
  const ro = !!conn.readOnly;
  const openInfo = db.states[conn.id]?.info;
  const [info, setInfo] = useState<UserInfo | null>(null);
  const [list, setList] = useState<UserItem[] | null>(null);
  const [listLoading, setListLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const [pick, setPick] = useState<Pick | null>(null);
  const [original, setOriginal] = useState<UserDef | null>(null);
  const [initial, setInitial] = useState<UserDef | null>(null);
  const [def, setDef] = useState<UserDef | null>(null);
  const [confirmPw, setConfirmPw] = useState("");
  const [userLoading, setUserLoading] = useState(false);
  /** PostgreSQL 读取和保存表授权所在的数据库。 */
  const [database, setDatabase] = useState("");
  const [page, setPage] = useState<Page>("general");
  const [sql, setSql] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirmSave, setConfirmSave] = useState(false);
  const [confirmDrop, setConfirmDrop] = useState(false);
  /** 有未保存的修改时，切换前先确认。 */
  const [pending, setPending] = useState<(() => void) | null>(null);
  const [adding, setAdding] = useState(false);
  const loadSeq = useRef(0);

  const loadList = async () => {
    setListLoading(true);
    try {
      if (!(await db.open(conn.id))) return;
      const [i, l] = await Promise.all([info ? Promise.resolve(info) : userApi.info(conn.id), userApi.list(conn.id)]);
      setInfo(i);
      setList(l);
      setLoadError(null);
    } catch (e) {
      setLoadError(errorMessage(e));
    } finally {
      setListLoading(false);
    }
  };

  useEffect(() => {
    loadList();
  }, [conn.id]);

  useEffect(() => {
    if (!database && openInfo?.database) setDatabase(openInfo.database);
  }, [openInfo?.database]);

  const loadUser = async (p: Pick, dbName = database) => {
    if (!info) return;
    const n = ++loadSeq.current;
    setPick(p);
    setConfirmPw("");
    setSql(null);
    if (p === "new") {
      const u = newUser(info);
      setOriginal(null);
      setInitial(u);
      setDef(u);
      setPage("general");
      return;
    }
    setUserLoading(true);
    try {
      const u = await userApi.load(conn.id, info.perDatabase ? dbName : "", p.name, p.host);
      if (n !== loadSeq.current) return;
      setOriginal(u);
      setInitial(u);
      setDef(u);
    } catch (e) {
      if (n !== loadSeq.current) return;
      toast.error(e);
      setDef(null);
      setOriginal(null);
      setInitial(null);
    } finally {
      if (n === loadSeq.current) setUserLoading(false);
    }
  };

  const defKey = JSON.stringify(def);
  const dirty = !!def && (defKey !== JSON.stringify(initial) || confirmPw !== "");
  useEffect(() => onDirty(dirty), [dirty]);

  const guard = (fn: () => void) => (dirty ? setPending(() => fn) : fn());

  const req = () => ({ database: info?.perDatabase ? database : "", original, user: def! });

  useEffect(() => {
    if (page !== "sql" || !def) return;
    let stale = false;
    const timer = setTimeout(() => {
      userApi.sql(conn.id, req()).then(
        (s) => !stale && setSql({ sql: s }),
        (e) => !stale && setSql({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [page, defKey, database]);

  const set = (patch: Partial<UserDef>) => setDef((d) => d && { ...d, ...patch });

  const requestSave = () => {
    if (!def || !dirty || ro || saving) return;
    if (def.password !== confirmPw) return toast.error(t("users.passwordMismatch"));
    if (conn.production) setConfirmSave(true);
    else save();
  };
  const save = async () => {
    if (!def) return;
    setSaving(true);
    try {
      const r = await userApi.save(conn.id, req());
      toast.success(t("users.saved", { time: formatDuration(r.elapsedMs) }));
      const next = { name: def.name.trim(), host: info?.host ? def.host.trim() || "%" : "" };
      await loadList();
      await loadUser(next);
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const drop = async () => {
    if (!original) return;
    try {
      await userApi.drop(conn.id, original);
      toast.success(t("users.dropped", { name: accountLabel(original) }));
      setPick(null);
      setDef(null);
      setOriginal(null);
      setInitial(null);
      await loadList();
    } catch (e) {
      toast.error(e);
    }
  };

  const onKey = (e: React.KeyboardEvent) => {
    if (isHotkey(e, km, "save")) {
      e.preventDefault();
      requestSave();
    }
  };

  const accountLabel = (u: { name: string; host: string }) => (info?.host ? `'${u.name}'@'${u.host}'` : u.name);
  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    return (list ?? []).filter((u) => !s || u.name.toLowerCase().includes(s) || u.host.toLowerCase().includes(s));
  }, [list, q]);
  const currentItem = list?.find((u) => sameAccount(pick, u));

  if (loadError && !info)
    return <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{loadError}</div>;
  if (!info || !list)
    return (
      <div className="flex flex-1 items-center justify-center text-xs text-muted">
        <Loader2 size={14} className="mr-1.5 animate-spin" />
        {t("common.loading")}
      </div>
    );

  const pages: Page[] = ["general", ...(info.global.length ? (["server"] as const) : []), "objects", "sql"];

  return (
    <div className="flex min-h-0 flex-1" onKeyDown={onKey}>
      <div className="flex w-64 shrink-0 flex-col border-r border-line">
        <div className="flex h-11 shrink-0 items-center gap-1 border-b border-line px-2">
          <Input
            className="h-7.5 min-w-0 flex-1 text-[13px]"
            placeholder={t("users.search")}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
          <IconButton label={t("users.new")} size="sm" disabled={ro} onClick={() => guard(() => loadUser("new"))}>
            <UserPlus size={15} />
          </IconButton>
          <IconButton label={t("common.refresh")} size="sm" disabled={listLoading} onClick={loadList}>
            {listLoading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}
          </IconButton>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto py-1">
          {pick === "new" && (
            <div className="mx-1 flex h-8 items-center gap-2 rounded-md bg-accent/10 px-2 text-[13px] text-accent">
              <UserPlus size={14} className="shrink-0" />
              <span className="truncate">{def?.name.trim() || t("users.newTitle")}</span>
            </div>
          )}
          {shown.map((u) => (
            <button
              key={`${u.name}\u0000${u.host}`}
              type="button"
              className={cx(
                "mx-1 flex h-8 w-[calc(100%-0.5rem)] items-center gap-2 rounded-md px-2 text-left text-[13px]",
                sameAccount(pick, u) ? "bg-accent/10 text-accent" : "hover:bg-subtle",
              )}
              onClick={() => !sameAccount(pick, u) && guard(() => loadUser({ name: u.name, host: u.host }))}
            >
              {u.role ? <Users size={14} className="shrink-0 text-muted" /> : <User size={14} className="shrink-0 text-muted" />}
              <span className="min-w-0 truncate">{u.name || t("users.anonymous")}</span>
              {u.host && <span className="min-w-0 shrink truncate text-xs text-muted">@{u.host}</span>}
              <span className="flex-1" />
              {u.current && <Tag>{t("users.current")}</Tag>}
              {u.role && <Tag>{t("users.role")}</Tag>}
            </button>
          ))}
          {!shown.length && <div className="px-3 py-6 text-center text-xs text-muted">{t("users.empty")}</div>}
        </div>
      </div>

      <div className="flex min-w-0 flex-1 flex-col">
        {!pick ? (
          <Empty icon={<ShieldCheck size={22} />} title={t("users.pick")} />
        ) : userLoading || !def ? (
          <div className="flex flex-1 items-center justify-center text-xs text-muted">
            {userLoading && <Loader2 size={14} className="mr-1.5 animate-spin" />}
            {userLoading ? t("common.loading") : null}
          </div>
        ) : (
          <>
            <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
              <Segmented className="h-7.5" value={page} onChange={setPage} options={pages.map((p) => ({ value: p, label: t(`users.page.${p}`) }))} />
              <Button size="sm" variant="primary" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || ro || saving} onClick={requestSave}>
                {t("design.save")}
              </Button>
              {original && (
                <Button size="sm" icon={<Trash2 size={13} />} disabled={ro} onClick={() => setConfirmDrop(true)}>
                  {t("users.drop")}
                </Button>
              )}
              {ro && (
                <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted">
                  <Lock size={13} className="shrink-0" />
                  <span className="truncate">{t("design.readOnly")}</span>
                </span>
              )}
              <span className="flex-1" />
              <ConnFlags conn={conn} />
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto">
              {page === "general" ? (
                <General info={info} def={def} isNew={!original} confirmPw={confirmPw} onConfirmPw={setConfirmPw} set={set} />
              ) : page === "server" ? (
                <ServerPrivileges info={info} def={def} set={set} />
              ) : page === "objects" ? (
                <ObjectPrivileges
                  conn={conn}
                  info={info}
                  def={def}
                  database={database}
                  databases={openInfo?.databases ?? []}
                  onDatabase={(d) => guard(() => {
                    setDatabase(d);
                    if (pick) loadUser(pick, d);
                  })}
                  onAdd={() => setAdding(true)}
                  set={set}
                />
              ) : !sql ? (
                <div className="flex h-full items-center justify-center text-xs text-muted">
                  <Loader2 size={14} className="mr-1.5 animate-spin" />
                  {t("common.loading")}
                </div>
              ) : "error" in sql ? (
                <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{sql.error}</div>
              ) : sql.sql.length === 0 ? (
                <div className="px-4 py-6 text-center text-xs text-muted">{t("design.noChanges")}</div>
              ) : (
                <SqlViewer kind={conn.kind} value={sql.sql.map((s) => `${s};`).join("\n")} className="h-full" />
              )}
            </div>
          </>
        )}
      </div>

      {adding && def && (
        <AddGrant
          conn={conn}
          info={info}
          database={database}
          databases={openInfo?.databases ?? []}
          grants={def.grants}
          onAdd={(g) => {
            set({ grants: [...def.grants, g] });
            setAdding(false);
          }}
          onClose={() => setAdding(false)}
        />
      )}
      <Confirm
        open={confirmSave}
        title={t("conn.productionConfirmTitle")}
        message={t("users.productionConfirm", { name: conn.name })}
        confirmText={t("design.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirmSave(false)}
      />
      <Confirm
        open={confirmDrop}
        title={t("users.drop")}
        message={
          <>
            {t("users.dropMessage", { name: original ? accountLabel(original) : "" })}
            {currentItem?.current && <div className="mt-2 text-red-600 dark:text-red-400">{t("users.dropCurrent")}</div>}
          </>
        }
        confirmText={t("common.delete")}
        danger
        onConfirm={drop}
        onClose={() => setConfirmDrop(false)}
      />
      <Confirm
        open={!!pending}
        title={t("users.discardTitle")}
        message={t("users.discardMessage")}
        confirmText={t("users.discard")}
        danger
        onConfirm={() => pending?.()}
        onClose={() => setPending(null)}
      />
    </div>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="border-b border-line px-4 py-3 last:border-b-0">
      <div className="mb-2.5 text-xs font-medium text-muted">{title}</div>
      {children}
    </div>
  );
}

function General({
  info,
  def,
  isNew,
  confirmPw,
  onConfirmPw,
  set,
}: {
  info: UserInfo;
  def: UserDef;
  isNew: boolean;
  confirmPw: string;
  onConfirmPw: (v: string) => void;
  set: (patch: Partial<UserDef>) => void;
}) {
  const { t } = useI18n();
  const plugins = def.plugin && !info.plugins.includes(def.plugin) ? [def.plugin, ...info.plugins] : info.plugins;
  const mismatch = confirmPw !== "" && confirmPw !== def.password;
  return (
    <>
      <Section title={t("users.account")}>
        <div className="grid max-w-3xl grid-cols-2 gap-3">
          <Field label={info.roleAttrs ? t("users.roleName") : t("users.name")}>
            <Input value={def.name} autoFocus={isNew} onChange={(e) => set({ name: e.target.value })} />
          </Field>
          {info.host && (
            <Field label={t("users.host")} hint={t("users.hostHint")}>
              <Input mono value={def.host} placeholder="%" onChange={(e) => set({ host: e.target.value })} />
            </Field>
          )}
          {info.plugins.length > 0 && (
            <Field label={t("users.plugin")}>
              <Select
                value={def.plugin}
                options={[{ value: "", label: t("users.pluginDefault") }, ...plugins.map((p) => ({ value: p, label: p }))]}
                onChange={(plugin) => set({ plugin })}
              />
            </Field>
          )}
          {info.comment && (
            <Field label={t("users.comment")}>
              <Input value={def.comment} onChange={(e) => set({ comment: e.target.value })} />
            </Field>
          )}
        </div>
      </Section>
      <Section title={t("users.password")}>
        <div className="grid max-w-3xl grid-cols-2 gap-3">
          <Field label={t("users.newPassword")} hint={isNew ? undefined : t("users.passwordKeep")}>
            <PasswordInput value={def.password} autoComplete="new-password" onChange={(e) => set({ password: e.target.value })} />
          </Field>
          <Field label={t("users.passwordConfirm")} error={mismatch ? t("users.passwordMismatch") : undefined}>
            <PasswordInput value={confirmPw} invalid={mismatch} autoComplete="new-password" onChange={(e) => onConfirmPw(e.target.value)} />
          </Field>
          {info.passwordExpire && (
            <Field label={t("users.expire")}>
              <Select
                value={def.expire}
                options={[
                  { value: "", label: t("users.expireDefault") },
                  { value: "never", label: t("users.expireNever") },
                  { value: "interval", label: t("users.expireInterval") },
                ]}
                onChange={(expire) => set({ expire, expireDays: expire === "interval" ? def.expireDays || 90 : 0 })}
              />
            </Field>
          )}
          {info.passwordExpire && def.expire === "interval" && (
            <Field label={t("users.expireDays")}>
              <Input type="number" min={1} value={def.expireDays} onChange={(e) => set({ expireDays: Math.max(1, Number(e.target.value) || 1) })} />
            </Field>
          )}
          {info.roleAttrs && (
            <Field label={t("users.validUntil")} hint={t("users.validUntilHint")}>
              <Input mono value={def.validUntil} placeholder="2030-01-01 00:00:00+08" onChange={(e) => set({ validUntil: e.target.value })} />
            </Field>
          )}
        </div>
        {(info.passwordExpire || info.lock) && (
          <div className="mt-3 grid max-w-3xl gap-1">
            {info.passwordExpire && <SwitchRow title={t("users.expired")} desc={t("users.expiredDesc")} checked={def.expired} onChange={(expired) => set({ expired })} />}
            {info.lock && <SwitchRow title={t("users.locked")} desc={t("users.lockedDesc")} checked={def.locked} onChange={(locked) => set({ locked })} />}
          </div>
        )}
      </Section>
      {info.roleAttrs && (
        <Section title={t("users.attributes")}>
          <div className="grid max-w-3xl gap-1">
            <SwitchRow title={t("users.login")} checked={def.login} onChange={(login) => set({ login })} />
            <SwitchRow title={t("users.superuser")} checked={def.superuser} onChange={(superuser) => set({ superuser })} />
            <SwitchRow title={t("users.createDb")} checked={def.createDb} onChange={(createDb) => set({ createDb })} />
            <SwitchRow title={t("users.createRole")} checked={def.createRole} onChange={(createRole) => set({ createRole })} />
            <SwitchRow title={t("users.inherit")} checked={def.inherit} onChange={(inherit) => set({ inherit })} />
            <SwitchRow title={t("users.replication")} checked={def.replication} onChange={(replication) => set({ replication })} />
            <SwitchRow title={t("users.bypassRls")} checked={def.bypassRls} onChange={(bypassRls) => set({ bypassRls })} />
          </div>
          <div className="mt-3 grid max-w-3xl grid-cols-2 gap-3">
            <Field label={t("users.connLimit")} hint={t("users.connLimitHint")}>
              <Input type="number" min={-1} value={def.connLimit} onChange={(e) => set({ connLimit: Math.max(-1, Math.trunc(Number(e.target.value) || 0)) })} />
            </Field>
          </div>
        </Section>
      )}
    </>
  );
}

function CheckItem({ checked, label, title, onChange }: { checked: boolean; label: ReactNode; title?: string; onChange: (v: boolean) => void }) {
  return (
    <label className="flex min-w-0 cursor-pointer items-center gap-2 rounded-md px-1.5 py-1 text-[13px] hover:bg-subtle" title={title}>
      <input type="checkbox" className="shrink-0 accent-[var(--color-accent)]" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span className="truncate">{label}</span>
    </label>
  );
}

function ServerPrivileges({ info, def, set }: { info: UserInfo; def: UserDef; set: (patch: Partial<UserDef>) => void }) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  const all = useMemo(() => {
    const known = new Set(info.global.map((p) => p.name));
    return [...info.global, ...def.global.filter((p) => !known.has(p)).map((name) => ({ name, comment: "" }))];
  }, [info.global, def.global]);
  const s = q.trim().toLowerCase();
  const shown = all.filter((p) => !s || p.name.toLowerCase().includes(s) || p.comment.toLowerCase().includes(s));
  return (
    <div className="px-4 py-3">
      <div className="mb-3 flex items-center gap-2">
        <Input
          className="h-7.5 w-60 text-[13px]"
          placeholder={t("users.searchPrivilege")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={13} className="mr-1.5 text-muted" />}
        />
        <Button size="sm" onClick={() => set({ global: [...new Set([...def.global, ...shown.map((p) => p.name)])].sort() })}>
          {t("users.selectAll")}
        </Button>
        <Button size="sm" onClick={() => set({ global: def.global.filter((p) => !shown.some((x) => x.name === p)) })}>
          {t("users.selectNone")}
        </Button>
        <span className="flex-1" />
        <CheckItem checked={def.globalGrant} label={t("users.grantOption")} onChange={(globalGrant) => set({ globalGrant })} />
      </div>
      <div className="grid grid-cols-[repeat(auto-fill,minmax(15rem,1fr))] gap-x-3">
        {shown.map((p) => (
          <CheckItem key={p.name} checked={def.global.includes(p.name)} label={p.name} title={p.comment || undefined} onChange={(on) => set({ global: toggle(def.global, p.name, on) })} />
        ))}
      </div>
    </div>
  );
}

const grantKey = (g: Grant) => `${g.database}\u0000${g.schema}\u0000${g.table}`;

function ObjectPrivileges({
  conn,
  info,
  def,
  database,
  databases,
  onDatabase,
  onAdd,
  set,
}: {
  conn: ConnView;
  info: UserInfo;
  def: UserDef;
  database: string;
  databases: string[];
  onDatabase: (d: string) => void;
  onAdd: () => void;
  set: (patch: Partial<UserDef>) => void;
}) {
  const { t } = useI18n();
  const update = (key: string, patch: Partial<Grant>) => set({ grants: def.grants.map((g) => (grantKey(g) === key ? { ...g, ...patch } : g)) });
  const label = (g: Grant) => {
    const q = (s: string) => (conn.kind === "mysql" ? `\`${s}\`` : `"${s}"`);
    if (!g.table) return t("users.onDatabase", { name: q(g.database) });
    return g.schema ? `${q(g.schema)}.${q(g.table)}` : `${q(g.database)}.${q(g.table)}`;
  };
  // PostgreSQL 只显示所选数据库里的表授权，库一级的授权都显示。
  const shown = def.grants.filter((g) => !info.perDatabase || !g.table || g.database === database);
  return (
    <div className="px-4 py-3">
      <div className="mb-3 flex items-center gap-2">
        <Button size="sm" icon={<Plus size={13} />} onClick={onAdd}>
          {t("users.addGrant")}
        </Button>
        {info.perDatabase && (
          <>
            <span className="ml-3 text-xs text-muted">{t("users.tablesIn")}</span>
            <div className="w-52">
              <Select size="sm" value={database} options={databases.map((d) => ({ value: d, label: d }))} onChange={onDatabase} />
            </div>
          </>
        )}
      </div>
      {!shown.length ? (
        <div className="px-4 py-8 text-center text-xs text-muted">{t("users.noGrants")}</div>
      ) : (
        <div className="grid gap-2">
          {shown.map((g) => {
            const key = grantKey(g);
            const base = g.table ? info.table : info.database;
            const names = [...base, ...g.privileges.filter((p) => !base.includes(p))];
            return (
              <div key={key} className="rounded-lg border border-line">
                <div className="flex h-9 items-center gap-2 border-b border-line bg-subtle/40 px-3">
                  <span className="min-w-0 truncate font-mono text-[13px]">{label(g)}</span>
                  <span className="flex-1" />
                  <CheckItem checked={g.grantOption} label={t("users.grantOption")} onChange={(grantOption) => update(key, { grantOption })} />
                  <IconButton label={t("users.selectAll")} size="sm" onClick={() => update(key, { privileges: [...names].sort() })}>
                    <Check size={14} />
                  </IconButton>
                  <IconButton label={t("users.removeGrant")} size="sm" tone="danger" onClick={() => set({ grants: def.grants.filter((x) => grantKey(x) !== key) })}>
                    <X size={14} />
                  </IconButton>
                </div>
                <div className="grid grid-cols-[repeat(auto-fill,minmax(12rem,1fr))] gap-x-3 px-2 py-1.5">
                  {names.map((p) => (
                    <CheckItem key={p} checked={g.privileges.includes(p)} label={p} onChange={(on) => update(key, { privileges: toggle(g.privileges, p, on) })} />
                  ))}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function AddGrant({
  conn,
  info,
  database,
  databases,
  grants,
  onAdd,
  onClose,
}: {
  conn: ConnView;
  info: UserInfo;
  database: string;
  databases: string[];
  grants: Grant[];
  onAdd: (g: Grant) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const db = useDb();
  const [level, setLevel] = useState<"database" | "table">("database");
  const [dbName, setDbName] = useState(info.perDatabase ? database : "");
  const [schema, setSchema] = useState("");
  const [table, setTable] = useState("");
  const tableDb = info.perDatabase ? database : dbName;
  const schemas = db.schemas[cacheKey(conn.id, tableDb)] ?? [];
  const objects = db.objects[cacheKey(conn.id, tableDb, schema)] ?? [];

  useEffect(() => {
    if (level === "table" && conn.caps.schemas && tableDb) db.loadSchemas(conn.id, tableDb);
  }, [level, tableDb]);
  useEffect(() => {
    if (level === "table" && tableDb && (!conn.caps.schemas || schema)) db.loadObjects(conn.id, tableDb, schema, false, true);
  }, [level, tableDb, schema]);

  const g: Grant =
    level === "database"
      ? { database: dbName.trim(), schema: "", table: "", privileges: [], grantOption: false }
      : { database: tableDb.trim(), schema: conn.caps.schemas ? schema.trim() : "", table: table.trim(), privileges: [], grantOption: false };
  const ready = !!g.database && (level === "database" || (!!g.table && (!conn.caps.schemas || !!g.schema)));
  const exists = grants.some((x) => grantKey(x) === grantKey(g));

  return (
    <Dialog
      open
      onClose={onClose}
      title={t("users.addGrant")}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={!ready || exists} onClick={() => onAdd(g)}>
            {t("users.add")}
          </Button>
        </>
      }
    >
      <div className="grid gap-3 pb-2">
        <Segmented
          value={level}
          onChange={setLevel}
          options={[
            { value: "database", label: t("users.level.database") },
            { value: "table", label: t("users.level.table") },
          ]}
        />
        {level === "database" || !info.perDatabase ? (
          <Field label={t("users.database")} hint={conn.kind === "mysql" && level === "database" ? t("users.databaseHint") : undefined}>
            <ComboInput value={dbName} options={databases} onChange={setDbName} />
          </Field>
        ) : (
          <Field label={t("users.database")}>
            <Input value={database} disabled />
          </Field>
        )}
        {level === "table" && conn.caps.schemas && (
          <Field label={t("users.schema")}>
            <ComboInput value={schema} options={schemas} onChange={setSchema} />
          </Field>
        )}
        {level === "table" && (
          <Field label={t("users.table")}>
            <ComboInput value={table} options={objects.filter((o) => isRelation(o.kind)).map((o) => o.name)} onChange={setTable} />
          </Field>
        )}
        {exists && <div className="text-xs text-amber-600 dark:text-amber-400">{t("users.grantExists")}</div>}
      </div>
    </Dialog>
  );
}
