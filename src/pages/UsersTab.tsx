import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Ban, Check, Copy, FileCode, KeyRound, Loader2, Lock, Plus, RefreshCw, Save, Search, ShieldCheck, Trash2, User, UserPlus, Users, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import ConnFlags from "../components/ConnFlags";
import { DbIcon, sortDbs, useDbOptions } from "../components/ConnOptions";
import { SqlViewer } from "../components/SqlEditor";
import { useObjectActions } from "../components/ObjectActions";
import { Button, ComboInput, Confirm, cx, Dialog, Empty, Field, IconButton, Input, PasswordInput, Segmented, Select, SwitchRow, Tag } from "../components/ui";
import { dbApi, errorMessage, fileApi, userApi } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { formatBytes, formatDuration, quoteIdent } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { isRelation } from "../lib/objects";
import { useToast } from "../lib/store";
import type { ConnView, DbObject, DefaultGrant, DefaultObject, DropUserPlan, Grant, GrantLevel, Quota, RoleGrant, UserDef, UserInfo, UserItem } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";

interface Props {
  conn: ConnView;
  onDirty: (dirty: boolean) => void;
}

type Page = "general" | "server" | "objects" | "defaults" | "roles" | "sql";
/** 选中的账户；new、newRole 表示正在新建用户或角色。 */
type Pick = { name: string; host: string } | "new" | "newRole";
/** 连到 Oracle 的根容器时授权的范围。 */
type Scope = "all" | "current";

/** 存在密码文件里的权限，不能转授。 */
const NO_ADMIN_OPTION = ["SYSDBA", "SYSOPER", "SYSBACKUP", "SYSDG", "SYSKM"];
/** Oracle 里代表所有用户，没有密码，不能删除。 */
const PUBLIC = "PUBLIC";
/** 一次最多显示的授权，Oracle 的 PUBLIC 和自带的角色有几千项。 */
const MAX_GRANTS = 200;
const MAX_LINES = 500;
/** SQL Server 的验证方式。 */
const SQL_LOGIN = "SQL";
const NO_LOGIN = "WITHOUT LOGIN";
const AUTH_LABEL: Record<string, MessageKey> = {
  [SQL_LOGIN]: "users.auth.sql",
  WINDOWS: "users.auth.windows",
  "EXTERNAL PROVIDER": "users.auth.external",
  [NO_LOGIN]: "users.auth.none",
};

const newUser = (info: UserInfo, role: boolean, scope: Scope, database: string): UserDef => ({
  name: "",
  // SQL Server 先建服务器一级的，连不到服务器一级时建在当前库里。
  host: info.deny ? (info.logins ? "" : database) : info.host && !(role && !info.roleHost) ? "%" : "",
  // 有登录属性的数据库里角色和用户是一回事，其他的用 CREATE ROLE 建角色。
  role: role && !info.roleAttrs,
  plugin: info.deny && !role ? SQL_LOGIN : "",
  password: "",
  expire: "",
  expireDays: 0,
  expired: false,
  locked: false,
  login: !role,
  superuser: false,
  createDb: false,
  createRole: false,
  inherit: true,
  replication: false,
  bypassRls: false,
  connLimit: -1,
  validUntil: "",
  comment: "",
  global: role ? [] : [...info.autoPrivileges],
  globalGrant: false,
  grants: [],
  roles: role ? [] : info.autoRoles.map((name) => ({ name, host: "", admin: false, default: false, inherit: true, set: true })),
  members: [],
  defaultGrants: [],
  maxQueries: 0,
  maxUpdates: 0,
  maxConnections: 0,
  maxUserConnections: 0,
  passwordSet: false,
  defaultTablespace: "",
  tempTablespace: "",
  profile: "",
  quotas: [],
  globalAdmin: [],
  scope: info.scopes ? scope : "",
  inherited: { global: [], grants: [], roles: [] },
  others: [],
  database: info.deny ? database : "",
  defaultDatabase: "",
  dbUser: "",
  defaultSchema: "",
  globalDenied: [],
  checkPolicy: info.passwordPolicy && !role,
  checkExpiration: false,
  mustChange: false,
});

const sameAccount = (a: Pick | null, b: { name: string; host: string }) => !!a && typeof a === "object" && a.name === b.name && a.host === b.host;

const toggle = (list: string[], name: string, on: boolean) => (on ? [...new Set([...list, name])] : list.filter((x) => x !== name)).sort();

const roleKey = (r: { name: string; host: string }) => `${r.name}\u0000${r.host}`;
const roleLabel = (r: { name: string; host: string }) => (r.host ? `${r.name}@${r.host}` : r.name);
/** host 是所在的数据库时的写法。 */
const inDatabase = (r: { name: string; host: string }) => (r.host ? `${r.name} (${r.host})` : r.name);

/** 用户和权限：左侧是账户列表，右侧编辑选中账户的属性、服务器权限、对象授权和角色，保存前可以预览语句。 */
export default function UsersTab({ conn, onDirty }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const db = useDb();
  const actions = useObjectActions();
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
  /** PostgreSQL 读取和保存对象授权所在的数据库。 */
  const [database, setDatabase] = useState("");
  const [scope, setScope] = useState<Scope>("all");
  const [page, setPage] = useState<Page>("general");
  const [sql, setSql] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirmSave, setConfirmSave] = useState(false);
  const [dropping, setDropping] = useState(false);
  const [exporting, setExporting] = useState(false);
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

  const loadUser = async (p: Pick, dbName = database, grantScope = scope) => {
    if (!info) return;
    const n = ++loadSeq.current;
    setPick(p);
    setConfirmPw("");
    setSql(null);
    if (typeof p !== "object") {
      const u = newUser(info, p === "newRole", grantScope, dbName);
      setOriginal(null);
      setInitial(u);
      setDef(u);
      setPage("general");
      return;
    }
    setUserLoading(true);
    try {
      const u = await userApi.load(conn.id, info.perDatabase ? (info.deny && p.host) || dbName : info.scopes ? grantScope : "", p.name, p.host);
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

  const defKey = useMemo(() => JSON.stringify(def), [def]);
  const initialKey = useMemo(() => JSON.stringify(initial), [initial]);
  const dirty = !!def && (defKey !== initialKey || confirmPw !== "");
  useEffect(() => onDirty(dirty), [dirty]);

  const guard = (fn: () => void) => (dirty ? setPending(() => fn) : fn());

  const changeScope = (s: Scope) => {
    if (s === scope) return;
    // 新建的账户还没有授权，直接换范围，填好的内容保留。
    if (pick && typeof pick !== "object") {
      setScope(s);
      setDef((d) => d && { ...d, scope: s });
      setInitial((d) => d && { ...d, scope: s });
    } else
      guard(() => {
        setScope(s);
        if (pick) loadUser(pick, database, s);
      });
  };

  /** 对象授权和数据库角色所在的库：SQL Server 里属于某个库的账户就是那个库。 */
  const grantDb = (info?.deny && def?.host) || database;
  const changeDatabase = (d: string) => {
    if (d === database) return;
    // 新建的登录名在原来的库里还没有授权和角色，直接换，填好的内容保留。
    if (info?.deny && pick && typeof pick !== "object" && def && !def.grants.length && !def.roles.some((r) => r.host)) {
      setDatabase(d);
      setDef({ ...def, database: d });
      setInitial((i) => i && { ...i, database: d });
      return;
    }
    guard(() => {
      setDatabase(d);
      if (pick) loadUser(pick, d);
    });
  };

  const req = () => ({ database: info?.perDatabase ? grantDb : "", original, user: def! });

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
  }, [page, defKey, grantDb]);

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
      const host = info?.deny ? def.host : !info?.host || (def.role && !info.roleHost) ? "" : def.host.trim() || "%";
      // 用户就是模式时，对象树里要多出新建的这个。
      if (!original && !def.role && conn.caps.databasesAreSchemas) void db.refresh(conn.id);
      await loadList();
      await loadUser({ name: def.name.trim(), host });
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const dropped = async () => {
    if (!original) return;
    setDropping(false);
    toast.success(t("users.dropped", { name: accountLabel(original) }));
    setPick(null);
    setDef(null);
    setOriginal(null);
    setInitial(null);
    if (!original.role && conn.caps.databasesAreSchemas) actions.notify({ conn, database: original.name, schema: "" }, { type: "dropDatabase", name: original.name });
    await loadList();
  };

  const onKey = (e: React.KeyboardEvent) => {
    if (isHotkey(e, km, "save")) {
      e.preventDefault();
      requestSave();
    }
  };

  const accountLabel = (u: { name: string; host: string; role?: boolean }) =>
    info?.deny ? inDatabase(u) : info?.host && !(u.role && !info.roleHost) ? `'${u.name}'@'${u.host}'` : u.name;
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

  const pages: Page[] = [
    "general",
    // SQL Server 里属于某个库的账户没有服务器权限，服务器角色没有库里的权限。
    ...(info.global.length && !(info.deny && def?.host) ? (["server"] as const) : []),
    ...(info.deny && def?.role && !def.host ? [] : (["objects"] as const)),
    ...(info.defaultPrivileges.length ? (["defaults"] as const) : []),
    ...(info.roles || info.members ? (["roles"] as const) : []),
    "sql",
  ];
  const view = pages.includes(page) ? page : "general";
  const isRole = !!def && (def.role || (info.roleAttrs && !def.login));
  const isPublic = info.fixedName && def?.name === PUBLIC;
  const pageLabel = (p: Page) => t(p === "server" && info.privilegeOptions && !info.deny ? "users.page.system" : `users.page.${p}`);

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
          {info.roles && (
            <IconButton label={t("users.newRole")} size="sm" disabled={ro} onClick={() => guard(() => loadUser("newRole"))}>
              <Users size={15} />
            </IconButton>
          )}
          <IconButton label={t("common.refresh")} size="sm" disabled={listLoading} onClick={loadList}>
            {listLoading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}
          </IconButton>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto py-1">
          {(pick === "new" || pick === "newRole") && (
            <div className="mx-1 flex h-8 items-center gap-2 rounded-md bg-accent/10 px-2 text-[13px] text-accent">
              {pick === "new" ? <UserPlus size={14} className="shrink-0" /> : <Users size={14} className="shrink-0" />}
              <span className="truncate">{def?.name.trim() || t(pick === "new" ? "users.newTitle" : "users.newRoleTitle")}</span>
            </div>
          )}
          {shown.map((u) => (
            <button
              key={roleKey(u)}
              type="button"
              className={cx(
                "mx-1 flex h-8 w-[calc(100%-0.5rem)] items-center gap-2 rounded-md px-2 text-left text-[13px]",
                sameAccount(pick, u) ? "bg-accent/10 text-accent" : "hover:bg-subtle",
              )}
              onClick={() => !sameAccount(pick, u) && guard(() => loadUser({ name: u.name, host: u.host }))}
            >
              {u.role ? <Users size={14} className="shrink-0 text-muted" /> : <User size={14} className="shrink-0 text-muted" />}
              <span className="min-w-0 truncate">{u.name || t("users.anonymous")}</span>
              {u.host && <span className="min-w-0 shrink truncate text-xs text-muted">{info.deny ? u.host : `@${u.host}`}</span>}
              <span className="flex-1" />
              {u.current && <Tag>{t("users.current")}</Tag>}
              {u.system && <Tag>{t("common.system")}</Tag>}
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
            <div className="flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-1.5">
              <Segmented className="h-7.5" value={view} onChange={setPage} options={pages.map((p) => ({ value: p, label: pageLabel(p) }))} />
              <Button size="sm" variant="primary" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || ro || saving} onClick={requestSave}>
                {t("design.save")}
              </Button>
              {original && !isPublic && (
                <Button size="sm" icon={<Trash2 size={13} />} disabled={ro} onClick={() => setDropping(true)}>
                  {t(isRole ? "users.dropRole" : "users.drop")}
                </Button>
              )}
              {original && (
                <Button size="sm" icon={<FileCode size={13} />} onClick={() => setExporting(true)}>
                  {t("users.exportSql")}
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
            {info.scopes && (page === "server" || page === "objects" || page === "roles") && (
              <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2 text-xs text-muted">
                {t("users.scope")}
                <Segmented
                  className="h-7"
                  value={scope}
                  onChange={changeScope}
                  options={[
                    { value: "all", label: t("users.scope.all") },
                    { value: "current", label: t("users.scope.current") },
                  ]}
                />
                <span className="min-w-0 truncate">{t(scope === "all" ? "users.scopeAllHint" : "users.scopeCurrentHint")}</span>
              </div>
            )}
            <div className="min-h-0 flex-1 overflow-y-auto">
              {view === "general" && info.deny ? (
                <LoginGeneral
                  conn={conn}
                  info={info}
                  def={def}
                  isNew={!original}
                  confirmPw={confirmPw}
                  onConfirmPw={setConfirmPw}
                  database={grantDb}
                  onDatabase={changeDatabase}
                  set={set}
                />
              ) : view === "general" ? (
                <General info={info} def={def} isNew={!original} confirmPw={confirmPw} onConfirmPw={setConfirmPw} set={set} />
              ) : view === "server" ? (
                <ServerPrivileges info={info} def={def} set={set} />
              ) : view === "objects" ? (
                <ObjectPrivileges
                  conn={conn}
                  info={info}
                  def={def}
                  database={grantDb}
                  databases={openInfo?.databases ?? []}
                  onDatabase={changeDatabase}
                  onAdd={() => setAdding(true)}
                  set={set}
                />
              ) : view === "defaults" ? (
                <DefaultPrivileges
                  conn={conn}
                  info={info}
                  def={def}
                  database={grantDb}
                  databases={openInfo?.databases ?? []}
                  onDatabase={changeDatabase}
                  owners={list.map((u) => u.name)}
                  me={list.find((u) => u.current)?.name ?? ""}
                  set={set}
                />
              ) : view === "roles" ? (
                <RolesPage conn={conn} info={info} def={def} list={list} database={grantDb} onDatabase={changeDatabase} set={set} />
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
          database={grantDb}
          databases={openInfo?.databases ?? []}
          grants={def.grants}
          onAdd={(g) => {
            set({ grants: [...def.grants, g] });
            setAdding(false);
          }}
          onClose={() => setAdding(false)}
        />
      )}
      {exporting && original && (
        <ScriptDialog conn={conn} database={info.perDatabase ? grantDb : ""} user={original} label={accountLabel(original)} onClose={() => setExporting(false)} />
      )}
      {dropping && original && (
        <DropDialog
          conn={conn}
          info={info}
          user={original}
          label={accountLabel(original)}
          role={isRole}
          current={!!currentItem?.current}
          others={list.filter((u) => u.name !== original.name).map((u) => u.name)}
          onDone={dropped}
          onClose={() => setDropping(false)}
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
  const isPublic = info.fixedName && def.name === PUBLIC;
  // 角色有没有密码由开关决定，其他数据库的角色没有密码。
  const showPassword = def.role ? info.rolePassword && !isPublic : true;
  const showExpired = !def.role && (info.passwordExpire || info.expireNow);
  const showLock = !def.role && info.lock;
  const passwordHint = def.role
    ? def.passwordSet && !isNew
      ? t("users.rolePasswordKeep")
      : undefined
    : isNew
      ? info.noAuthentication
        ? t("users.noPasswordHint")
        : undefined
      : t("users.passwordKeep");
  const count = (v: string) => Math.max(0, Math.trunc(Number(v) || 0));
  const limits: { key: "maxQueries" | "maxUpdates" | "maxConnections" | "maxUserConnections"; label: string }[] = [
    { key: "maxQueries", label: t("users.maxQueries") },
    { key: "maxUpdates", label: t("users.maxUpdates") },
    { key: "maxConnections", label: t("users.maxConnections") },
    { key: "maxUserConnections", label: t("users.maxUserConnections") },
  ];
  return (
    <>
      <Section title={t("users.account")}>
        <div className="grid max-w-3xl grid-cols-2 gap-3">
          <Field label={info.roleAttrs || def.role ? t("users.roleName") : t("users.name")} hint={isNew && info.scopes ? t("users.commonHint") : undefined}>
            <Input
              value={def.name}
              autoFocus={isNew}
              disabled={info.fixedName && !isNew}
              onChange={(e) => set({ name: info.fixedName ? e.target.value.toUpperCase() : e.target.value })}
            />
          </Field>
          {info.host && (!def.role || info.roleHost) && (
            <Field label={t("users.host")} hint={t("users.hostHint")}>
              <Input mono value={def.host} placeholder="%" onChange={(e) => set({ host: e.target.value })} />
            </Field>
          )}
          {info.plugins.length > 0 && !def.role && (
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
        {def.role && <div className="mt-2 text-xs text-muted">{t(isPublic ? "users.publicHint" : info.rolePassword ? "users.roleHintPassword" : "users.roleHint")}</div>}
      </Section>
      {showPassword && (
        <Section title={t("users.password")}>
          {def.role && (
            <div className="mb-3 max-w-3xl">
              <SwitchRow
                title={t("users.rolePassword")}
                desc={t("users.rolePasswordDesc")}
                checked={def.passwordSet}
                onChange={(passwordSet) => {
                  set(passwordSet ? { passwordSet } : { passwordSet, password: "" });
                  if (!passwordSet) onConfirmPw("");
                }}
              />
            </div>
          )}
          <div className="grid max-w-3xl grid-cols-2 gap-3">
            {(!def.role || def.passwordSet) && (
              <>
                <Field label={t("users.newPassword")} hint={passwordHint}>
                  <PasswordInput value={def.password} autoComplete="new-password" onChange={(e) => set({ password: e.target.value })} />
                </Field>
                <Field label={t("users.passwordConfirm")} error={mismatch ? t("users.passwordMismatch") : undefined}>
                  <PasswordInput value={confirmPw} invalid={mismatch} autoComplete="new-password" onChange={(e) => onConfirmPw(e.target.value)} />
                </Field>
              </>
            )}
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
          {(showExpired || showLock) && (
            <div className="mt-3 grid max-w-3xl gap-1">
              {showExpired && <SwitchRow title={t("users.expired")} desc={t("users.expiredDesc")} checked={def.expired} onChange={(expired) => set({ expired })} />}
              {showLock && <SwitchRow title={t("users.locked")} desc={t("users.lockedDesc")} checked={def.locked} onChange={(locked) => set({ locked })} />}
            </div>
          )}
        </Section>
      )}
      {info.profiles.length > 0 && !def.role && <Storage info={info} def={def} set={set} />}
      {info.resourceLimits && !def.role && (
        <Section title={t("users.limits")}>
          <div className="grid max-w-3xl grid-cols-2 gap-3">
            {limits.map(({ key, label }) => (
              <Field key={key} label={label}>
                <Input type="number" min={0} value={def[key]} onChange={(e) => set({ [key]: count(e.target.value) })} />
              </Field>
            ))}
          </div>
          <div className="mt-2 text-xs text-muted">{t("users.limitsHint")}</div>
        </Section>
      )}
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

/** SQL Server 的登录名、服务器角色，以及数据库里的用户和角色。登录名可以同时编辑它在所选数据库里对应的用户。 */
function LoginGeneral({
  conn,
  info,
  def,
  isNew,
  confirmPw,
  onConfirmPw,
  database,
  onDatabase,
  set,
}: {
  conn: ConnView;
  info: UserInfo;
  def: UserDef;
  isNew: boolean;
  confirmPw: string;
  onConfirmPw: (v: string) => void;
  database: string;
  onDatabase: (d: string) => void;
  set: (patch: Partial<UserDef>) => void;
}) {
  const { t } = useI18n();
  const db = useDb();
  const dbOptions = useDbOptions(conn, info.accountDatabases);
  const isLogin = !def.host && !def.role;
  const sql = !def.role && (def.plugin === "" || def.plugin === SQL_LOGIN);
  const mismatch = confirmPw !== "" && confirmPw !== def.password;
  const schemas = db.schemas[cacheKey(conn.id, database)] ?? [];
  const needSchemas = !def.role && !!database && (!isLogin || !!def.dbUser);
  useEffect(() => {
    if (needSchemas) db.loadSchemas(conn.id, database);
  }, [needSchemas, database]);

  const server = { value: "", label: t(def.role ? "users.at.serverRole" : "users.at.login") };
  const place = (host: string) =>
    set({
      host,
      grants: [],
      roles: [],
      global: [],
      globalAdmin: [],
      globalDenied: [],
      dbUser: "",
      defaultSchema: "",
      locked: false,
      plugin: !host && def.plugin === NO_LOGIN ? SQL_LOGIN : def.plugin,
    });
  const plugins = info.plugins.filter((p) => p !== NO_LOGIN || !!def.host);
  const changePlugin = (plugin: string) => {
    if (plugin !== SQL_LOGIN) onConfirmPw("");
    set(plugin === SQL_LOGIN ? { plugin, checkPolicy: info.passwordPolicy } : { plugin, password: "", checkPolicy: false, checkExpiration: false, mustChange: false });
  };
  const rename = (name: string) => set(isLogin && def.dbUser && def.dbUser === def.name ? { name, dbUser: name } : { name });
  const access = (on: boolean) =>
    set(on ? { dbUser: def.name.trim() } : { dbUser: "", defaultSchema: "", grants: [], roles: def.roles.filter((r) => !r.host) });
  const defaultDbs = def.defaultDatabase && !info.accountDatabases.includes(def.defaultDatabase) ? [{ value: def.defaultDatabase, label: def.defaultDatabase }, ...dbOptions] : dbOptions;
  const owner = def.dbUser.toLowerCase() === "dbo";
  const schemaField = (
    <Field label={t("users.defaultSchema")} hint={t("users.defaultSchemaHint")}>
      <ComboInput value={def.defaultSchema} options={schemas} onChange={(defaultSchema) => set({ defaultSchema })} />
    </Field>
  );
  return (
    <>
      <Section title={t("users.account")}>
        <div className="grid max-w-3xl grid-cols-2 gap-3">
          <Field label={t(def.role ? "users.roleName" : isLogin ? "users.loginName" : "users.name")} hint={!def.role && def.plugin === "WINDOWS" ? t("users.windowsHint") : undefined}>
            <Input value={def.name} autoFocus={isNew} onChange={(e) => rename(e.target.value)} />
          </Field>
          <Field label={t("users.location")}>
            {isNew ? <Select value={def.host} options={info.logins ? [server, ...dbOptions] : dbOptions} onChange={place} /> : <Input value={def.host || server.label} disabled />}
          </Field>
          {!def.role && (
            <Field label={t("users.auth")}>
              <Select
                value={def.plugin || SQL_LOGIN}
                disabled={!isNew}
                options={(plugins.includes(def.plugin || SQL_LOGIN) ? plugins : [def.plugin, ...plugins]).map((p) => ({ value: p, label: AUTH_LABEL[p] ? t(AUTH_LABEL[p]) : p }))}
                onChange={changePlugin}
              />
            </Field>
          )}
          {!def.role && !isLogin && schemaField}
        </div>
        {def.role && <div className="mt-2 text-xs text-muted">{t("users.roleHint")}</div>}
      </Section>
      {sql && (
        <Section title={t("users.password")}>
          <div className="grid max-w-3xl grid-cols-2 gap-3">
            <Field label={t("users.newPassword")} hint={isNew ? undefined : t("users.passwordKeep")}>
              <PasswordInput value={def.password} autoComplete="new-password" onChange={(e) => set({ password: e.target.value })} />
            </Field>
            <Field label={t("users.passwordConfirm")} error={mismatch ? t("users.passwordMismatch") : undefined}>
              <PasswordInput value={confirmPw} invalid={mismatch} autoComplete="new-password" onChange={(e) => onConfirmPw(e.target.value)} />
            </Field>
          </div>
          {!isLogin && info.passwordPolicy && <div className="mt-2 text-xs text-muted">{t("users.containedHint")}</div>}
          {isLogin && info.passwordPolicy && (
            <div className="mt-3 grid max-w-3xl gap-1">
              <SwitchRow
                title={t("users.policy")}
                desc={t("users.policyDesc")}
                checked={def.checkPolicy}
                onChange={(checkPolicy) => set(checkPolicy ? { checkPolicy } : { checkPolicy, checkExpiration: false, mustChange: false })}
              />
              <SwitchRow
                title={t("users.expiration")}
                desc={t("users.expirationDesc")}
                checked={def.checkExpiration}
                onChange={(checkExpiration) => set(checkExpiration ? { checkExpiration, checkPolicy: true } : { checkExpiration, mustChange: false })}
              />
              <SwitchRow
                title={t("users.mustChange")}
                desc={t("users.mustChangeDesc")}
                checked={def.mustChange}
                onChange={(mustChange) => set(mustChange ? { mustChange, checkExpiration: true, checkPolicy: true } : { mustChange })}
              />
            </div>
          )}
        </Section>
      )}
      {isLogin && (
        <Section title={t("users.loginOptions")}>
          {info.passwordPolicy && (
            <div className="mb-3 grid max-w-3xl grid-cols-2 gap-3">
              <Field label={t("users.defaultDatabase")}>
                <Select value={def.defaultDatabase} options={isNew || !def.defaultDatabase ? [{ value: "", label: "master" }, ...defaultDbs.filter((o) => o.value !== "master")] : defaultDbs} onChange={(defaultDatabase) => set({ defaultDatabase })} />
              </Field>
            </div>
          )}
          <div className="max-w-3xl">
            <SwitchRow title={t("users.disabled")} desc={t("users.disabledDesc")} checked={def.locked} onChange={(locked) => set({ locked })} />
          </div>
        </Section>
      )}
      {isLogin && (
        <Section title={t("users.mapping")}>
          <div className="grid max-w-3xl grid-cols-2 gap-3">
            <Field label={t("users.database")}>
              <Select value={database} options={dbOptions} onChange={onDatabase} />
            </Field>
          </div>
          <div className="my-3 max-w-3xl">
            <SwitchRow title={t("users.access")} desc={t(def.dbUser ? "users.accessOnDesc" : "users.accessOffDesc")} checked={!!def.dbUser} disabled={owner || (!def.dbUser && !def.name.trim())} onChange={access} />
          </div>
          {!!def.dbUser && (
            <div className="grid max-w-3xl grid-cols-2 gap-3">
              <Field label={t("users.dbUser")}>
                <Input value={def.dbUser} disabled={owner} onChange={(e) => e.target.value && set({ dbUser: e.target.value })} />
              </Field>
              {!owner && schemaField}
            </div>
          )}
        </Section>
      )}
    </>
  );
}

/** Oracle 用户的表空间、配额和概要文件。 */
function Storage({ info, def, set }: { info: UserInfo; def: UserDef; set: (patch: Partial<UserDef>) => void }) {
  const { t } = useI18n();
  const [space, setSpace] = useState("");
  const options = (list: string[], current: string, optional = false) => [
    // 已有的用户总有一个值，只有新建时可以不选。
    ...(current && !optional ? [] : [{ value: "", label: t(optional ? "users.noProfile" : "users.databaseDefault") }]),
    ...(current && !list.includes(current) ? [current, ...list] : list).map((v) => ({ value: v, label: v })),
  ];
  const left = info.tablespaces.filter((s) => !def.quotas.some((q) => q.tablespace === s));
  const picked = left.includes(space) ? space : (left[0] ?? "");
  const update = (tablespace: string, patch: Partial<Quota>) => set({ quotas: def.quotas.map((q) => (q.tablespace === tablespace ? { ...q, ...patch } : q)) });
  return (
    <Section title={t("users.storage")}>
      <div className="grid max-w-3xl grid-cols-2 gap-3">
        {info.tablespaces.length > 0 && (
          <Field label={t("users.defaultTablespace")}>
            <Select value={def.defaultTablespace} options={options(info.tablespaces, def.defaultTablespace)} onChange={(defaultTablespace) => set({ defaultTablespace })} />
          </Field>
        )}
        {info.tempTablespaces.length > 0 && (
          <Field label={t("users.tempTablespace")}>
            <Select value={def.tempTablespace} options={options(info.tempTablespaces, def.tempTablespace)} onChange={(tempTablespace) => set({ tempTablespace })} />
          </Field>
        )}
        <Field label={t("users.profile")} hint={t("users.profileHint")}>
          <Select value={def.profile} options={options(info.profiles, def.profile, info.unlimitedQuotas)} onChange={(profile) => set({ profile })} />
        </Field>
      </div>
      {info.tablespaces.length > 0 && (
        <>
          <div className="mt-4 mb-1 text-xs font-medium text-muted">{t("users.quotas")}</div>
          <div className="mb-2 text-xs text-muted">{t(info.unlimitedQuotas ? "users.quotaLimitHint" : "users.quotaHint")}</div>
        </>
      )}
      {left.length > 0 && (
        <div className="mb-2 flex max-w-3xl items-center gap-2">
          <Select className="w-64" size="sm" value={picked} options={left.map((v) => ({ value: v, label: v }))} onChange={setSpace} />
          <Button
            size="sm"
            icon={<Plus size={13} />}
            onClick={() => set({ quotas: [...def.quotas, { tablespace: picked, limit: info.unlimitedQuotas ? "1G" : "UNLIMITED", used: 0 }].sort((a, b) => a.tablespace.localeCompare(b.tablespace)) })}
          >
            {t("users.add")}
          </Button>
        </div>
      )}
      {def.quotas.length > 0 && (
        <div className="max-w-3xl rounded-lg border border-line">
          {def.quotas.map((q) => (
            <div key={q.tablespace} className="flex h-10 items-center gap-2 border-b border-line px-3 last:border-b-0">
              <span className="min-w-0 flex-1 truncate font-mono text-[13px]">{q.tablespace}</span>
              <span className="text-xs text-muted">{t("users.quotaUsed", { size: formatBytes(q.used) })}</span>
              <div className="w-40">
                <Input mono className="h-7.5" value={q.limit} placeholder="UNLIMITED" onChange={(e) => update(q.tablespace, { limit: e.target.value.toUpperCase() })} />
              </div>
              <IconButton label={t("users.removeQuota")} size="sm" tone="danger" onClick={() => set({ quotas: def.quotas.filter((x) => x.tablespace !== q.tablespace) })}>
                <X size={14} />
              </IconButton>
            </div>
          ))}
        </div>
      )}
    </Section>
  );
}

/** 一项权限；canGrant 时勾选后在旁边单独设置能不能转授。 */
function PrivilegeItem({
  name,
  comment,
  checked,
  canGrant,
  grantable,
  denied,
  onChange,
  onGrantable,
  onDeny,
}: {
  name: string;
  comment?: string;
  checked: boolean;
  canGrant: boolean;
  grantable: boolean;
  denied?: boolean;
  onChange: (v: boolean) => void;
  onGrantable: (v: boolean) => void;
  /** 不为空时可以明确拒绝。 */
  onDeny?: (v: boolean) => void;
}) {
  const { t } = useI18n();
  return (
    <div className="flex min-w-0 items-center gap-1">
      <div className="min-w-0">
        <CheckItem checked={checked} label={name} title={comment || name} onChange={onChange} />
      </div>
      {checked && canGrant && (
        <button
          type="button"
          aria-pressed={grantable}
          title={t(grantable ? "users.grantableOn" : "users.grantableOff")}
          className={cx(
            "flex shrink-0 items-center gap-1 rounded px-1.5 text-[11px] leading-5",
            grantable ? "bg-accent/10 text-accent" : "text-muted/70 hover:bg-subtle hover:text-ink",
          )}
          onClick={() => onGrantable(!grantable)}
        >
          <KeyRound size={11} />
          {t("users.grantOption")}
        </button>
      )}
      {onDeny && (
        <button
          type="button"
          aria-pressed={!!denied}
          title={t(denied ? "users.denyOn" : "users.denyOff")}
          className={cx(
            "flex shrink-0 items-center gap-1 rounded px-1.5 text-[11px] leading-5",
            denied ? "bg-red-500/10 text-red-600 dark:text-red-400" : "text-muted/70 hover:bg-subtle hover:text-ink",
          )}
          onClick={() => onDeny(!denied)}
        >
          <Ban size={11} />
          {t("users.deny")}
        </button>
      )}
    </div>
  );
}

/** 只能查看的授权，每行一项。 */
function ReadonlyLines({ title, hint, lines }: { title: string; hint: string; lines: string[] }) {
  const { t } = useI18n();
  if (!lines.length) return null;
  return (
    <div className="mt-4">
      <div className="mb-1 flex items-center gap-1.5 text-xs font-medium text-muted">
        <Lock size={12} />
        {title}
        <Tag>{lines.length}</Tag>
      </div>
      <div className="mb-2 text-xs text-muted">{hint}</div>
      <pre className="max-h-60 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-5 selectable">
        {lines.slice(0, MAX_LINES).join("\n")}
        {lines.length > MAX_LINES && `\n${t("users.moreItems", { count: lines.length - MAX_LINES })}`}
      </pre>
    </div>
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
    return [...info.global, ...[...def.global, ...def.globalDenied].filter((p) => !known.has(p)).map((name) => ({ name, comment: "" }))];
  }, [info.global, def.global, def.globalDenied]);
  const s = q.trim().toLowerCase();
  const shown = all.filter((p) => !s || p.name.toLowerCase().includes(s) || p.comment.toLowerCase().includes(s));
  // 去掉一项权限时，它的转授也一起去掉。
  const setGlobal = (global: string[], globalDenied = def.globalDenied) =>
    set(info.privilegeOptions ? { global, globalAdmin: def.globalAdmin.filter((p) => global.includes(p)), globalDenied: globalDenied.filter((p) => !global.includes(p)) } : { global });
  const deny = (name: string, on: boolean) =>
    setGlobal(
      def.global.filter((p) => p !== name),
      toggle(def.globalDenied, name, on),
    );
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
        <Button size="sm" onClick={() => setGlobal([...new Set([...def.global, ...shown.map((p) => p.name)])].sort())}>
          {t("users.selectAll")}
        </Button>
        <Button size="sm" onClick={() => {
            const rest = (l: string[]) => l.filter((p) => !shown.some((x) => x.name === p));
            setGlobal(rest(def.global), rest(def.globalDenied));
          }}>
          {t("users.selectNone")}
        </Button>
        <span className="flex-1" />
        {!info.privilegeOptions && <CheckItem checked={def.globalGrant} label={t("users.grantOption")} onChange={(globalGrant) => set({ globalGrant })} />}
      </div>
      {info.privilegeOptions ? (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] gap-x-3">
          {shown.map((p) => (
            <PrivilegeItem
              key={p.name}
              name={p.name}
              comment={p.comment}
              checked={def.global.includes(p.name)}
              canGrant={!NO_ADMIN_OPTION.includes(p.name)}
              grantable={def.globalAdmin.includes(p.name)}
              denied={def.globalDenied.includes(p.name)}
              onDeny={info.deny ? (on) => deny(p.name, on) : undefined}
              onChange={(on) => setGlobal(toggle(def.global, p.name, on))}
              onGrantable={(on) => set({ globalAdmin: toggle(def.globalAdmin, p.name, on) })}
            />
          ))}
        </div>
      ) : (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(15rem,1fr))] gap-x-3">
          {shown.map((p) => (
            <CheckItem key={p.name} checked={def.global.includes(p.name)} label={p.name} title={p.comment || undefined} onChange={(on) => setGlobal(toggle(def.global, p.name, on))} />
          ))}
        </div>
      )}
      <ReadonlyLines title={t("users.inherited")} hint={t("users.inheritedHint")} lines={def.inherited.global.filter((p) => p.toLowerCase().includes(s))} />
    </div>
  );
}

const grantKey = (g: Grant) => [g.level, g.database, g.schema, g.name, g.column, g.args].join("\u0000");

/** 授权对象的写法：库、模式、表（带列）或例程（带参数）。 */
function grantTarget(g: Grant, quote: (s: string) => string, schemas: boolean, routineArgs: boolean) {
  const obj = `${quote(schemas ? g.schema : g.database)}.${quote(g.name)}`;
  switch (g.level) {
    case "database":
      return quote(g.database);
    case "directory":
      return quote(g.name);
    case "schema":
    case "allTables":
      return quote(g.schema);
    case "column":
      return `${obj} (${quote(g.column)})`;
    case "function":
    case "procedure":
      return routineArgs ? `${obj}(${g.args})` : obj;
    default:
      return obj;
  }
}

/** MySQL 库名里没有转义的 % 和 _ 是通配符。 */
const hasWildcard = (name: string) => /(^|[^\\])[%_]/.test(name);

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
  const dbOptions = useDbOptions(conn, databases);
  const [q, setQ] = useState("");
  const update = (key: string, patch: Partial<Grant>) => set({ grants: def.grants.map((g) => (grantKey(g) === key ? { ...g, ...patch } : g)) });
  const quote = (s: string) => quoteIdent(conn.kind, s);
  const plain = (s: string) => s.replace(/["[\]]/g, "").toLowerCase();
  const order = (l: GrantLevel) => info.levels.findIndex((x) => x.level === l);
  // 对象授权属于某个数据库时，只显示所选数据库里的，库一级的授权都显示。
  const s = q.trim().toLowerCase();
  const target = (g: Grant) => grantTarget(g, quote, conn.caps.schemas, conn.caps.schemas && !info.deny);
  const found = def.grants
    .filter((g) => (!info.perDatabase || g.level === "database" || g.database === database) && (!s || plain(target(g)).includes(s)))
    .sort((a, b) => order(a.level) - order(b.level));
  const shown = found.slice(0, MAX_GRANTS);
  const match = (line: string) => plain(line).includes(s);
  return (
    <div className="px-4 py-3">
      <div className="mb-3 flex items-center gap-2">
        <Button size="sm" icon={<Plus size={13} />} onClick={onAdd}>
          {t("users.addGrant")}
        </Button>
        {(def.grants.length > 5 || q) && (
          <Input
            className="h-7.5 w-60 text-[13px]"
            placeholder={t("users.searchGrant")}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
        )}
        {info.perDatabase && !(info.deny && def.host) && (
          <>
            <span className="ml-3 text-xs text-muted">{t("users.tablesIn")}</span>
            <div className="w-52">
              <Select size="sm" value={database} options={dbOptions} onChange={onDatabase} />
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
            const level = info.levels.find((l) => l.level === g.level);
            const base = level?.privileges ?? [];
            const names = [...base, ...[...g.privileges, ...g.denied].filter((p) => !base.includes(p))];
            const wildcard = g.level === "database" && !info.perDatabase && !conn.caps.databasesAreSchemas && hasWildcard(g.database);
            // Oracle 的对象权限不能让角色转授，模式级的可以。
            const canGrant = !!level?.grantOption && (info.deny || !def.role || def.name === PUBLIC || g.level === "database");
            return (
              <div key={key} className="min-w-0 rounded-lg border border-line">
                <div className="flex h-9 items-center gap-2 border-b border-line bg-subtle/40 px-3">
                  <Tag>{levelLabel(conn, g.level, t)}</Tag>
                  <span className="min-w-0 truncate font-mono text-[13px]">{target(g)}</span>
                  {wildcard && (
                    <span title={t("users.wildcardHint")}>
                      <Tag>{t("users.wildcard")}</Tag>
                    </span>
                  )}
                  <span className="flex-1" />
                  {level?.grantOption && !info.privilegeOptions && <CheckItem checked={g.grantOption} label={t("users.grantOption")} onChange={(grantOption) => update(key, { grantOption })} />}
                  <IconButton label={t("users.selectAll")} size="sm" onClick={() => update(key, { privileges: [...names].sort(), denied: [] })}>
                    <Check size={14} />
                  </IconButton>
                  <IconButton label={t("users.removeGrant")} size="sm" tone="danger" onClick={() => set({ grants: def.grants.filter((x) => grantKey(x) !== key) })}>
                    <X size={14} />
                  </IconButton>
                </div>
                <div className={cx("grid gap-x-3 px-2 py-1.5", info.privilegeOptions ? "grid-cols-[repeat(auto-fill,minmax(16rem,1fr))]" : "grid-cols-[repeat(auto-fill,minmax(12rem,1fr))]")}>
                  {names.map((p) =>
                    info.privilegeOptions ? (
                      <PrivilegeItem
                        key={p}
                        name={p}
                        checked={g.privileges.includes(p)}
                        canGrant={canGrant}
                        grantable={g.grantable.includes(p)}
                        denied={g.denied.includes(p)}
                        onDeny={
                          info.deny
                            ? (on) => update(key, { denied: toggle(g.denied, p, on), privileges: g.privileges.filter((x) => x !== p), grantable: g.grantable.filter((x) => x !== p) })
                            : undefined
                        }
                        onChange={(on) =>
                          update(key, {
                            privileges: toggle(g.privileges, p, on),
                            grantable: on ? g.grantable : g.grantable.filter((x) => x !== p),
                            denied: on ? g.denied.filter((x) => x !== p) : g.denied,
                          })
                        }
                        onGrantable={(on) => update(key, { grantable: toggle(g.grantable, p, on) })}
                      />
                    ) : (
                      <CheckItem key={p} checked={g.privileges.includes(p)} label={p} onChange={(on) => update(key, { privileges: toggle(g.privileges, p, on) })} />
                    ),
                  )}
                </div>
              </div>
            );
          })}
          {found.length > shown.length && <div className="py-2 text-center text-xs text-muted">{t("users.moreGrants", { count: found.length - shown.length })}</div>}
        </div>
      )}
      <ReadonlyLines title={t("users.others")} hint={t("users.othersHint")} lines={def.others.filter(match)} />
      <ReadonlyLines title={t("users.inherited")} hint={t("users.inheritedHint")} lines={def.inherited.grants.filter(match)} />
    </div>
  );
}

/** 授权范围的名称，模式当作数据库一层时显示成模式。 */
const levelLabel = (conn: ConnView, level: GrantLevel, t: ReturnType<typeof useI18n>["t"]) =>
  t(level === "database" && conn.caps.databasesAreSchemas ? "users.level.schema" : `users.level.${level}`);

/** 添加授权时这一级要选的对象。 */
const objectFilter: Partial<Record<GrantLevel, (o: DbObject) => boolean>> = {
  table: (o) => isRelation(o.kind),
  column: (o) => isRelation(o.kind),
  sequence: (o) => o.kind === "sequence",
  function: (o) => o.kind === "function",
  procedure: (o) => o.kind === "procedure",
  package: (o) => o.kind === "package",
  type: (o) => o.kind === "type",
  // 目录不属于模式，不在对象列表里，只能输入名称。
  directory: () => false,
};

const objectLabel = {
  sequence: "users.object.sequence",
  function: "users.object.function",
  procedure: "users.object.procedure",
  package: "users.object.package",
  type: "users.object.type",
  directory: "users.object.directory",
} as const;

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
  const [level, setLevel] = useState<GrantLevel>(info.levels[0]?.level ?? "database");
  const [dbName, setDbName] = useState(info.perDatabase ? database : "");
  const [schema, setSchema] = useState("");
  const [name, setName] = useState("");
  const [column, setColumn] = useState("");
  const [columns, setColumns] = useState<string[]>([]);
  const [ungranted, setUngranted] = useState(true);
  const fixedDb = info.perDatabase && (info.deny || level !== "database");
  const pickUngranted = level === "database" && !fixedDb;
  // 按授权里写的库名比较，% 这类通配不算授权了某个库。
  const granted = new Set(grants.filter((x) => x.level === "database").map((x) => (info.perDatabase ? x.database : x.database.replace(/\\([%_])/g, "$1"))));
  const dbList = sortDbs(conn, databases.filter((d) => !(pickUngranted && ungranted && granted.has(d))));
  const dbGrouped = dbList.some((d) => d.group);
  const dbGroupOf = new Map(dbList.map((d) => [d.name, d.group || t("conn.ungrouped")]));
  const asSchema = conn.caps.databasesAreSchemas;
  const directory = level === "directory";
  const dbLabel = t(asSchema ? "users.schema" : "users.database");
  const objDb = directory ? "" : (fixedDb ? database : dbName).trim();
  const needSchema = conn.caps.schemas && level !== "database";
  const filter = objectFilter[level];
  const s = schema.trim();
  const listReady = !!filter && !!objDb && (!conn.caps.schemas || !!s);
  const schemas = db.schemas[cacheKey(conn.id, objDb)] ?? [];
  const objects = db.objects[cacheKey(conn.id, objDb, s)] ?? [];
  const routine = level === "function" || level === "procedure";
  const options = filter ? objects.filter(filter).map((o) => (routine && !asSchema && !info.deny && o.args !== undefined ? `${o.name}(${o.args})` : o.name)) : [];

  useEffect(() => {
    if (needSchema && objDb) db.loadSchemas(conn.id, objDb);
  }, [needSchema, objDb, !db.schemas[cacheKey(conn.id, objDb)]]);
  useEffect(() => {
    if (listReady) db.loadObjects(conn.id, objDb, s, false, true);
  }, [listReady, objDb, s, !db.objects[cacheKey(conn.id, objDb, s)]]);
  const table = name.trim();
  useEffect(() => {
    setColumns([]);
    if (level !== "column" || !objDb || !table || (conn.caps.schemas && !s)) return;
    let stale = false;
    const timer = setTimeout(() => {
      dbApi.columns(conn.id, objDb, s, table).then(
        (cols) => !stale && setColumns(cols.map((c) => c.name)),
        () => {},
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [level, objDb, s, table]);

  // 例程写成 名称(参数)，参数用来区分重载。
  const m = routine && !info.deny ? /^([^(]*)\((.*)\)$/s.exec(table) : null;
  const g: Grant = {
    level,
    database: objDb,
    schema: needSchema ? s : "",
    name: filter ? (m ? m[1].trim() : table) : "",
    column: level === "column" ? column.trim() : "",
    args: m ? m[2].trim() : "",
    privileges: [],
    grantOption: false,
    grantable: [],
    denied: [],
  };
  const ready = (directory || !!g.database) && (!needSchema || !!g.schema) && (!filter || !!g.name) && (level !== "column" || !!g.column);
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
        <Field label={t("users.level")}>
          <Select value={level} options={info.levels.map((l) => ({ value: l.level, label: levelLabel(conn, l.level, t) }))} onChange={setLevel} />
        </Field>
        {directory ? null : fixedDb ? (
          <Field label={t("users.database")}>
            <Input value={database} disabled />
          </Field>
        ) : (
          <Field
            label={dbLabel}
            extra={
              pickUngranted && (
                <label className="flex cursor-pointer items-center gap-1.5 text-xs text-muted" title={t(asSchema ? "users.ungrantedSchemaHint" : "users.ungrantedOnlyHint")}>
                  <input type="checkbox" className="accent-[var(--color-accent)]" checked={ungranted} onChange={(e) => setUngranted(e.target.checked)} />
                  {t("users.ungrantedOnly")}
                </label>
              )
            }
            hint={!info.perDatabase && !asSchema && level === "database" ? t("users.databaseHint") : undefined}
          >
            <ComboInput
              value={dbName}
              options={dbList.map((d) => d.name)}
              icon={() => <DbIcon />}
              group={dbGrouped ? (d) => dbGroupOf.get(d) : undefined}
              badge={(d) => (
                <>
                  {conn.caps.systemDatabases.includes(d) && <Tag outline>{t("common.system")}</Tag>}
                  {pickUngranted && granted.has(d) && <Tag outline>{t("users.granted")}</Tag>}
                </>
              )}
              onChange={setDbName}
            />
          </Field>
        )}
        {needSchema && (
          <Field label={t("users.schema")}>
            <ComboInput value={schema} options={schemas} onChange={setSchema} />
          </Field>
        )}
        {filter && (
          <Field label={t(level in objectLabel ? objectLabel[level as keyof typeof objectLabel] : "users.object.table")} hint={routine && conn.caps.schemas && !info.deny ? t("users.routineHint") : undefined}>
            <ComboInput value={name} options={options} onChange={setName} />
          </Field>
        )}
        {level === "column" && (
          <Field label={t("users.column")}>
            <ComboInput value={column} options={columns} onChange={setColumn} />
          </Field>
        )}
        {level === "allTables" && <div className="text-xs text-muted">{t("users.allTablesHint")}</div>}
        {exists && <div className="text-xs text-amber-600 dark:text-amber-400">{t("users.grantExists")}</div>}
      </div>
    </Dialog>
  );
}

function RolesPage({
  conn,
  info,
  def,
  list,
  database,
  onDatabase,
  set,
}: {
  conn: ConnView;
  info: UserInfo;
  def: UserDef;
  list: UserItem[];
  /** SQL Server 的数据库角色所在的库。 */
  database: string;
  onDatabase: (d: string) => void;
  set: (patch: Partial<UserDef>) => void;
}) {
  const { t } = useI18n();
  const dbOptions = useDbOptions(conn, info.accountDatabases);
  // 服务器角色只能给登录名和服务器角色，数据库角色只能给同一个库里的用户和角色。
  const reachable = (u: UserItem) => !info.deny || (u.name !== "public" && (u.host ? u.host === database && !(def.role && !def.host) : !def.host));
  const self = (u: UserItem) => u.name === def.name && u.host === def.host;
  // 有成员关系的数据库里任何角色都可以授予，否则只能授予角色账户。
  const roleCandidates = list.filter((u) => (info.members || u.role) && reachable(u) && !(info.fixedName && u.name === PUBLIC && !info.autoRoles.includes(PUBLIC)) && !self(u) && !def.roles.some((r) => roleKey(r) === roleKey(u)));
  const memberCandidates = list.filter((u) => !self(u) && !def.members.some((r) => roleKey(r) === roleKey(u)));
  return (
    <>
      {info.roles && (
        <Section title={t("users.grantedRoles")}>
          {info.deny && !def.host && !def.role && (
            <div className="mb-3 flex items-center gap-2 text-xs text-muted">
              {t("users.rolesIn")}
              <div className="w-52">
                <Select size="sm" value={database} options={dbOptions} onChange={onDatabase} />
              </div>
            </div>
          )}
          <RoleList
            items={def.roles}
            candidates={roleCandidates}
            // 角色之间的授予总是一起生效，没有默认启用这一项。
            showDefault={info.defaultRoles && !(info.roleDefaultOn && def.role)}
            defaultOn={info.roleDefaultOn}
            single={info.singleDefaultRole}
            options={info.roleOptions}
            noAdmin={info.deny}
            label={info.deny ? inDatabase : roleLabel}
            empty={t("users.noRoles")}
            onChange={(roles) => set({ roles })}
          />
          <ReadonlyLines title={t("users.inherited")} hint={t("users.inheritedHint")} lines={def.inherited.roles.map((r) => (r.admin ? `${r.name} (${t("users.roleAdmin")})` : r.name))} />
        </Section>
      )}
      {info.members && (
        <Section title={t("users.members")}>
          <RoleList items={def.members} candidates={memberCandidates} options={info.roleOptions} empty={t("users.noMembers")} onChange={(members) => set({ members })} />
        </Section>
      )}
    </>
  );
}

function RoleList({
  items,
  candidates,
  showDefault,
  defaultOn,
  single,
  options,
  noAdmin,
  label = roleLabel,
  empty,
  onChange,
}: {
  items: RoleGrant[];
  candidates: UserItem[];
  showDefault?: boolean;
  /** 新添加的角色默认启用。 */
  defaultOn?: boolean;
  single?: boolean;
  /** 显示 INHERIT、SET 选项。 */
  options?: boolean;
  /** 角色不能再授予别人（SQL Server）。 */
  noAdmin?: boolean;
  label?: (r: { name: string; host: string }) => string;
  empty: string;
  onChange: (items: RoleGrant[]) => void;
}) {
  const { t } = useI18n();
  const [pick, setPick] = useState("");
  const found = candidates.find((u) => label(u) === pick.trim());
  const update = (key: string, patch: Partial<RoleGrant>) =>
    onChange(items.map((r) => (roleKey(r) === key ? { ...r, ...patch } : single && patch.default ? { ...r, default: false } : r)));
  const add = () => {
    if (!found) return;
    onChange(
      [...items, { name: found.name, host: found.host, admin: false, default: !!defaultOn, inherit: true, set: true }].sort((a, b) => roleLabel(a).localeCompare(roleLabel(b))),
    );
    setPick("");
  };
  return (
    <div className="max-w-3xl">
      <div className="mb-2 flex items-center gap-2">
        <ComboInput className="w-64" value={pick} options={candidates.map(label)} onChange={setPick} />
        <Button size="sm" icon={<Plus size={13} />} disabled={!found} onClick={add}>
          {t("users.add")}
        </Button>
      </div>
      {!items.length ? (
        <div className="py-4 text-xs text-muted">{empty}</div>
      ) : (
        <div className="rounded-lg border border-line">
          {items.map((r) => {
            const key = roleKey(r);
            return (
              <div key={key} className="flex h-9 items-center gap-2 border-b border-line px-3 last:border-b-0">
                <Users size={14} className="shrink-0 text-muted" />
                <span className="min-w-0 truncate font-mono text-[13px]">{label(r)}</span>
                <span className="flex-1" />
                {!noAdmin && <CheckItem checked={r.admin} label={t("users.roleAdmin")} onChange={(admin) => update(key, { admin })} />}
                {options && <CheckItem checked={r.inherit} label={t("users.roleInherit")} onChange={(inherit) => update(key, { inherit })} />}
                {options && <CheckItem checked={r.set} label={t("users.roleSet")} onChange={(v) => update(key, { set: v })} />}
                {showDefault && <CheckItem checked={r.default} label={t("users.roleDefault")} onChange={(d) => update(key, { default: d })} />}
                <IconButton label={t("users.removeRole")} size="sm" tone="danger" onClick={() => onChange(items.filter((x) => roleKey(x) !== key))}>
                  <X size={14} />
                </IconButton>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function DropDialog({
  conn,
  info,
  user,
  label,
  role,
  current,
  others,
  onDone,
  onClose,
}: {
  conn: ConnView;
  info: UserInfo;
  user: UserDef;
  label: string;
  role: boolean;
  current: boolean;
  /** 可以接收对象的其他角色。 */
  others: string[];
  onDone: () => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  /** SQL Server 的登录名：删除后它在各个库里的用户会留下来，默认一起删掉。 */
  const mapped = info.deny && !user.host && !role;
  const [release, setRelease] = useState(info.members || mapped);
  const [reassign, setReassign] = useState("");
  const [cascade, setCascade] = useState(false);
  const [plan, setPlan] = useState<DropUserPlan | { error: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const req = { user, release, reassign: reassign.trim(), cascade };

  useEffect(() => {
    let stale = false;
    const timer = setTimeout(() => {
      userApi.dropSql(conn.id, req).then(
        (p) => !stale && setPlan(p),
        (e) => !stale && setPlan({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [release, reassign, cascade]);

  const owned = plan && !("error" in plan) ? plan.owned : [];
  const text =
    plan && !("error" in plan)
      ? [
          ...(plan.databases.length ? [`-- ${t("users.dropEach", { list: plan.databases.join(", ") })}`, ...plan.each.map((s) => `${s};`), ""] : []),
          `${plan.last};`,
        ].join("\n")
      : "";
  const run = async () => {
    setBusy(true);
    try {
      await userApi.drop(conn.id, req);
      onDone();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      width="max-w-xl"
      title={t(role ? "users.dropRole" : "users.drop")}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="danger" disabled={busy || !plan || "error" in plan || (owned.length > 0 && !cascade)} icon={busy ? <Loader2 size={14} className="animate-spin" /> : undefined} onClick={run}>
            {t("common.delete")}
          </Button>
        </>
      }
    >
      <div className="grid gap-3 pb-2 text-[13px]">
        <div>{t("users.dropMessage", { name: label })}</div>
        {current && <div className="text-red-600 dark:text-red-400">{t("users.dropCurrent")}</div>}
        {conn.production && <div className="text-red-600 dark:text-red-400">{t("users.productionConfirm", { name: conn.name })}</div>}
        {info.members && (
          <>
            <SwitchRow title={t("users.release")} desc={t("users.releaseDesc")} checked={release} onChange={setRelease} />
            {release && (
              <Field label={t("users.reassign")} hint={t("users.reassignHint")}>
                <ComboInput value={reassign} options={others} onChange={setReassign} />
              </Field>
            )}
          </>
        )}
        {mapped && <SwitchRow title={t("users.releaseUsers")} desc={t("users.releaseUsersDesc")} checked={release} onChange={setRelease} />}
        {plan && !("error" in plan) && owned.length > 0 && (
          <div className="grid gap-2">
            <div>{t("users.owned", { count: plan.ownedTotal })}</div>
            <pre className="max-h-40 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-5 selectable">
              {owned.join("\n")}
              {plan.ownedTotal > owned.length && `\n${t("users.moreItems", { count: plan.ownedTotal - owned.length })}`}
            </pre>
            <CheckItem checked={cascade} label={t("users.dropOwned")} onChange={setCascade} />
          </div>
        )}
        {!plan ? (
          <div className="flex h-24 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        ) : "error" in plan ? (
          <div className="rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{plan.error}</div>
        ) : (
          <SqlViewer kind={conn.kind} value={text} compact className="h-32 rounded-lg border border-line" />
        )}
      </div>
    </Dialog>
  );
}

const defaultKey = (d: DefaultGrant) => [d.owner, d.schema, d.object].join("\u0000");

function DefaultPrivileges({
  conn,
  info,
  def,
  database,
  databases,
  onDatabase,
  owners,
  me,
  set,
}: {
  conn: ConnView;
  info: UserInfo;
  def: UserDef;
  database: string;
  databases: string[];
  onDatabase: (d: string) => void;
  /** 可以选作所有者的角色。 */
  owners: string[];
  /** 当前登录的角色，作为默认的所有者。 */
  me: string;
  set: (patch: Partial<UserDef>) => void;
}) {
  const { t } = useI18n();
  const db = useDb();
  const [owner, setOwner] = useState(me);
  const [schema, setSchema] = useState("");
  const [object, setObject] = useState<DefaultObject>(info.defaultPrivileges[0]?.object ?? "tables");
  const dbOptions = useDbOptions(conn, databases);
  const schemas = db.schemas[cacheKey(conn.id, database)] ?? [];
  useEffect(() => {
    if (database) db.loadSchemas(conn.id, database);
  }, [database, !db.schemas[cacheKey(conn.id, database)]]);

  const scoped = object !== "schemas";
  const draft: DefaultGrant = { owner: owner.trim(), schema: scoped ? schema.trim() : "", object, privileges: [], grantOption: false };
  const exists = def.defaultGrants.some((d) => defaultKey(d) === defaultKey(draft));
  const update = (key: string, patch: Partial<DefaultGrant>) =>
    set({ defaultGrants: def.defaultGrants.map((d) => (defaultKey(d) === key ? { ...d, ...patch } : d)) });
  const quote = (s: string) => `"${s}"`;

  return (
    <div className="px-4 py-3">
      <div className="mb-2 text-xs text-muted">{t("users.defaultsHint")}</div>
      <div className="mb-3 flex flex-wrap items-end gap-2">
        <Field label={t("users.defaultOwner")} className="w-44">
          <ComboInput value={owner} options={owners} onChange={setOwner} />
        </Field>
        <Field label={t("users.schema")} className="w-44">
          {scoped ? <ComboInput value={schema} options={schemas} placeholder={t("users.allSchemas")} onChange={setSchema} /> : <Input value="" placeholder={t("users.allSchemas")} disabled />}
        </Field>
        <Field label={t("users.defaultObject")} className="w-36">
          <Select value={object} options={info.defaultPrivileges.map((d) => ({ value: d.object, label: t(`users.defaultObject.${d.object}`) }))} onChange={setObject} />
        </Field>
        <Button
          icon={<Plus size={13} />}
          disabled={!draft.owner || exists}
          onClick={() => set({ defaultGrants: [...def.defaultGrants, draft].sort((a, b) => defaultKey(a).localeCompare(defaultKey(b))) })}
        >
          {t("users.add")}
        </Button>
        <span className="flex-1" />
        <span className="text-xs text-muted">{t("users.tablesIn")}</span>
        <div className="w-52">
          <Select size="sm" value={database} options={dbOptions} onChange={onDatabase} />
        </div>
      </div>
      {exists && <div className="mb-2 text-xs text-amber-600 dark:text-amber-400">{t("users.grantExists")}</div>}
      {!def.defaultGrants.length ? (
        <div className="px-4 py-8 text-center text-xs text-muted">{t("users.noDefaults")}</div>
      ) : (
        <div className="grid gap-2">
          {def.defaultGrants.map((d) => {
            const key = defaultKey(d);
            const base = info.defaultPrivileges.find((x) => x.object === d.object)?.privileges ?? [];
            const names = [...base, ...d.privileges.filter((p) => !base.includes(p))];
            return (
              <div key={key} className="rounded-lg border border-line">
                <div className="flex h-9 items-center gap-2 border-b border-line bg-subtle/40 px-3">
                  <Tag>{t(`users.defaultObject.${d.object}`)}</Tag>
                  <span className="min-w-0 truncate text-[13px]">
                    {d.schema
                      ? t("users.defaultTarget", { owner: quote(d.owner), schema: quote(d.schema) })
                      : t("users.defaultTargetAll", { owner: quote(d.owner) })}
                  </span>
                  <span className="flex-1" />
                  <CheckItem checked={d.grantOption} label={t("users.grantOption")} onChange={(grantOption) => update(key, { grantOption })} />
                  <IconButton label={t("users.selectAll")} size="sm" onClick={() => update(key, { privileges: [...names].sort() })}>
                    <Check size={14} />
                  </IconButton>
                  <IconButton label={t("users.removeGrant")} size="sm" tone="danger" onClick={() => set({ defaultGrants: def.defaultGrants.filter((x) => defaultKey(x) !== key) })}>
                    <X size={14} />
                  </IconButton>
                </div>
                <div className="grid grid-cols-[repeat(auto-fill,minmax(12rem,1fr))] gap-x-3 px-2 py-1.5">
                  {names.map((p) => (
                    <CheckItem key={p} checked={d.privileges.includes(p)} label={p} onChange={(on) => update(key, { privileges: toggle(d.privileges, p, on) })} />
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

function ScriptDialog({ conn, database, user, label, onClose }: { conn: ConnView; database: string; user: UserDef; label: string; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [script, setScript] = useState<{ sql: string } | { error: string } | null>(null);

  useEffect(() => {
    let stale = false;
    userApi.script(conn.id, database, user.name, user.host).then(
      (lines) => !stale && setScript({ sql: lines.map((s) => (s.trimEnd().endsWith(";") ? s : `${s};`)).join("\n") }),
      (e) => !stale && setScript({ error: errorMessage(e) }),
    );
    return () => {
      stale = true;
    };
  }, []);

  const sql = script && "sql" in script ? script.sql : "";
  const copy = async () => {
    try {
      await writeText(sql);
      toast.success(t("common.copied"));
    } catch (e) {
      toast.error(e);
    }
  };
  const save = async () => {
    try {
      const path = await fileApi.saveText(`${user.name || "user"}.sql`, `${sql}\n`);
      if (path) toast.success(t("users.exported", { path }));
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      width="max-w-3xl"
      title={t("users.exportTitle", { name: label })}
      footer={
        <>
          <Button icon={<Copy size={13} />} disabled={!sql} onClick={copy}>
            {t("common.copy")}
          </Button>
          <Button icon={<Save size={13} />} disabled={!sql} onClick={save}>
            {t("users.saveFile")}
          </Button>
          <Button variant="primary" onClick={onClose}>
            {t("common.close")}
          </Button>
        </>
      }
    >
      <div className="grid gap-2 pb-2">
        <div className="text-xs text-muted">{t(sql.includes('"<password>"') ? "users.exportPlaceholder" : "users.exportHint")}</div>
        {!script ? (
          <div className="flex h-64 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        ) : "error" in script ? (
          <div className="rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{script.error}</div>
        ) : (
          <SqlViewer kind={conn.kind} value={sql} className="h-80 rounded-lg border border-line" />
        )}
      </div>
    </Dialog>
  );
}
