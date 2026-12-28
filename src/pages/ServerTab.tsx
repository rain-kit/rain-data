import { Activity, CircleAlert, Eraser, Loader2, OctagonX, Pencil, Plus, RefreshCw, Search, Square, Trash2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import AclUserDialog from "../components/AclUserDialog";
import { ClusterView, MutationsView, StorageView } from "../components/ClickhouseServer";
import KvDashboard from "../components/KvDashboard";
import SearchServer from "../components/SearchServer";
import { Button, ContextMenu, Confirm, cx, Dialog, Empty, Field, IconButton, Input, Segmented, Select, SwitchRow, Tag, type MenuItem } from "../components/ui";
import { errorMessage, serverApi } from "../lib/api";
import { kvApi, type AclUser, type AclUsers } from "../lib/kv";
import { useDb } from "../lib/db";
import { formatDateTime, formatMicros } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ConnView, Grid, SlowEntry, Variable } from "../lib/types";

type View = "dashboard" | "processes" | "variables" | "status" | "slowlog" | "cluster" | "acl" | "mutations" | "storage" | "topology";

const INTERVALS = ["0", "2", "5", "10", "30"];
const SLOWLOG_COUNTS = ["128", "512", "1024"];

type LabelKey = View | "empty" | "killQuery" | "killProcess" | "killQueryMessage" | "killMessage" | "queryKilled" | "killed";

/** 进程、变量等在键值数据库上叫法不同（客户端、配置），文案用 server.kv.* 这一套。 */
function useLabel(conn: ConnView) {
  const { t } = useI18n();
  const kv = conn.caps.model === "keyValue";
  return (key: LabelKey, params?: { id: string }) =>
    t(kv && key !== "mutations" && key !== "storage" && key !== "topology" ? `server.kv.${key}` : `server.${key}`, params);
}

/** 服务器监控：进程列表（可以结束进程、自动刷新）、服务器变量和状态；Redis 还有慢查询日志和集群节点。 */
export default function ServerTab({ conn, active }: { conn: ConnView; active: boolean }) {
  if (conn.caps.model === "search") return <SearchServer conn={conn} active={active} />;
  return <DbServerTab conn={conn} active={active} />;
}

function DbServerTab({ conn, active }: { conn: ConnView; active: boolean }) {
  const { t } = useI18n();
  const db = useDb();
  const label = useLabel(conn);
  const caps = conn.caps;
  const kv = db.states[conn.id]?.info?.kv;
  const cluster = kv?.mode === "cluster";
  const views: View[] = [
    ...(kv ? (["dashboard"] as const) : []),
    ...(caps.processes ? (["processes"] as const) : []),
    "variables",
    ...(caps.serverStatus ? (["status"] as const) : []),
    ...(caps.slowlog ? (["slowlog"] as const) : []),
    ...(cluster ? (["cluster"] as const) : []),
    ...(kv && kv.major >= 6 ? (["acl"] as const) : []),
    ...(caps.mutations ? (["mutations", "storage", "topology"] as const) : []),
  ];
  const [view, setView] = useState<View>(views[0]);
  const [q, setQ] = useState("");

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-3 border-b border-line px-3">
        <Segmented value={view} onChange={setView} options={views.map((v) => ({ value: v, label: label(v) }))} />
        {view !== "dashboard" && (
          <Input
            className="h-8 w-60 text-[13px]"
            placeholder={t("server.search")}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
        )}
      </div>
      {kv && (
        <div className={view === "dashboard" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
          <KvDashboard conn={conn} active={active && view === "dashboard"} />
        </div>
      )}
      {view === "dashboard" ? null : view === "processes" ? (
        <Processes conn={conn} q={q} active={active} />
      ) : view === "slowlog" ? (
        <SlowLog conn={conn} q={q} />
      ) : view === "cluster" ? (
        <ClusterNodes conn={conn} q={q} active={active} />
      ) : view === "acl" ? (
        <AclUsersView conn={conn} q={q} />
      ) : view === "mutations" ? (
        <MutationsView conn={conn} q={q} active={active} />
      ) : view === "storage" ? (
        <StorageView conn={conn} q={q} />
      ) : view === "topology" ? (
        <ClusterView conn={conn} q={q} active={active} />
      ) : (
        <Variables key={view} conn={conn} q={q} status={view === "status"} active={active} />
      )}
    </div>
  );
}

/** 读取数据前确保连接已打开（恢复的标签第一次显示时连接可能还没打开）。 */
export function useLoader<T>(conn: ConnView, fetch: () => Promise<T>, deps: unknown[]) {
  const toast = useToast();
  const db = useDb();
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [loading, setLoading] = useState(false);
  const seq = useRef(0);
  const shown = useRef(false);
  const load = useCallback(
    async (quiet = false) => {
      const n = ++seq.current;
      if (!quiet) setLoading(true);
      try {
        if (!(await db.open(conn.id))) return;
        const r = await fetch();
        if (n !== seq.current) return;
        shown.current = true;
        setData(r);
        setError(null);
      } catch (e) {
        if (n !== seq.current) return;
        // 还没有数据时错误显示在列表的位置，已有的数据留着。
        if (!shown.current) setError(e);
        else if (!quiet) toast.error(e);
      } finally {
        if (n === seq.current) setLoading(false);
      }
    },
    [conn.id, ...deps],
  );
  return { data, error, loading, load };
}

/** 读取失败（如没有权限）时代替列表，不显示成空列表。 */
export function LoadError({ error }: { error: unknown }) {
  const { t } = useI18n();
  if (!error) return null;
  return <Empty icon={<CircleAlert size={22} />} title={t("server.loadFailed")} desc={errorMessage(error)} compact />;
}

/** 只在标签显示时按间隔静默刷新。 */
export function useAutoRefresh(active: boolean, every: string, load: (quiet?: boolean) => void) {
  useEffect(() => {
    const sec = Number(every);
    if (!active || !sec) return;
    const timer = window.setInterval(() => load(true), sec * 1000);
    return () => window.clearInterval(timer);
  }, [active, every, load]);
}

export const matches = (q: string, values: (string | null | undefined)[]) => {
  const s = q.trim().toLowerCase();
  return !s || values.some((v) => v?.toLowerCase().includes(s));
};

export function Toolbar({ loading, onRefresh, children }: { loading: boolean; onRefresh: () => void; children?: ReactNode }) {
  const { t } = useI18n();
  return (
    <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
      {children}
      <IconButton className="ml-auto" label={t("common.refresh")} size="sm" disabled={loading} onClick={onRefresh}>
        {loading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}
      </IconButton>
    </div>
  );
}

export function AutoRefresh({ every, onChange }: { every: string; onChange: (v: string) => void }) {
  const { t } = useI18n();
  return (
    <div className="ml-3 flex shrink-0 items-center gap-1.5">
      <span className="shrink-0">{t("server.autoRefresh")}</span>
      <Select
        size="sm"
        className="w-[4.75rem] shrink-0"
        value={every}
        options={INTERVALS.map((v) => ({ value: v, label: v === "0" ? t("server.off") : t("server.seconds", { n: v }) }))}
        onChange={onChange}
      />
    </div>
  );
}

export function GridTable({ data, rows, selected, onSelect, onMenu }: {
  data: Grid | null;
  rows: (string | null)[][];
  selected?: string | null;
  onSelect?: (key: string) => void;
  onMenu?: (key: string, at: { x: number; y: number }) => void;
}) {
  return (
    <table className="w-full text-xs">
      <thead className="sticky top-0 z-10 bg-subtle">
        <tr>
          {data?.columns.map((c) => (
            <th key={c} className="px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-muted">
              {c}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((r, i) => {
          const key = r[0] ?? String(i);
          return (
            <tr
              key={key}
              className={cx("border-t border-line", selected === key ? "bg-accent/10" : "hover:bg-subtle/60")}
              onMouseDown={() => onSelect?.(key)}
              onContextMenu={
                onMenu &&
                ((e) => {
                  e.preventDefault();
                  onSelect?.(key);
                  onMenu(key, { x: e.clientX, y: e.clientY });
                })
              }
            >
              {r.map((v, j) => (
                <td
                  key={j}
                  title={v ?? undefined}
                  className={cx("max-w-md truncate px-2.5 py-1 font-mono whitespace-nowrap select-text", v === null && "text-muted")}
                >
                  {v ?? "NULL"}
                </td>
              ))}
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

function Processes({ conn, q, active }: { conn: ConnView; q: string; active: boolean }) {
  const { t } = useI18n();
  const label = useLabel(conn);
  const toast = useToast();
  const { data, error, loading, load } = useLoader<Grid>(conn, () => serverApi.processes(conn.id), []);
  const [every, setEvery] = useState("5");
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; id: string } | null>(null);
  const [killing, setKilling] = useState<{ id: string; queryOnly: boolean } | null>(null);
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    load();
  }, []);
  useAutoRefresh(active, every, load);

  const rows = useMemo(() => (data?.rows ?? []).filter((r) => matches(q, r)), [data, q]);
  const ro = !!conn.readOnly;

  const kill = async (id: string, queryOnly: boolean) => {
    try {
      await serverApi.kill(conn.id, id, queryOnly);
      toast.success(label(queryOnly ? "queryKilled" : "killed", { id }));
      load(true);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 进程就是正在执行的查询，没有可以单独断开的连接（ClickHouse 的 HTTP 接口）。 */
  const queryOnly = conn.caps.mutations;
  const menuItems = (id: string): MenuItem[] => [
    // SQL Server 不能只中断语句。
    ...(conn.kind === "mssql" ? [] : [{ label: label("killQuery"), icon: <Square size={13} />, disabled: ro, onClick: () => setKilling({ id, queryOnly: true }) }]),
    ...(queryOnly ? [] : [{ label: label("killProcess"), icon: <OctagonX size={14} />, danger: true, disabled: ro, onClick: () => setKilling({ id, queryOnly: false }) }]),
  ];

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: rows.length })}</span>
        <AutoRefresh every={every} onChange={setEvery} />
        <IconButton
          label={label(queryOnly ? "killQuery" : "killProcess")}
          size="sm"
          tone="danger"
          disabled={ro || selected === null}
          onClick={() => selected !== null && setKilling({ id: selected, queryOnly })}
        >
          <OctagonX size={14} />
        </IconButton>
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        {data && !data.columns.length ? (
          <Empty icon={<Activity size={22} />} title={label("empty")} compact />
        ) : (
          <GridTable data={data} rows={rows} selected={selected} onSelect={setSelected} onMenu={(key, at) => setMenu({ at, id: key })} />
        )}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu ? menuItems(menu.id) : []} onClose={() => setMenu(null)} />
      <Confirm
        open={!!killing}
        title={label(killing?.queryOnly ? "killQuery" : "killProcess")}
        message={label(killing?.queryOnly ? "killQueryMessage" : "killMessage", { id: killing?.id ?? "" })}
        confirmText={label(killing?.queryOnly ? "killQuery" : "killProcess")}
        danger
        onConfirm={() => killing && kill(killing.id, killing.queryOnly)}
        onClose={() => setKilling(null)}
      />
    </>
  );
}

function Variables({ conn, q, status, active }: { conn: ConnView; q: string; status: boolean; active: boolean }) {
  const { t } = useI18n();
  const toast = useToast();
  const scoped = conn.caps.variableScope;
  const editable = conn.caps.variableEdit && !status;
  const ro = !!conn.readOnly;
  const [scope, setScope] = useState<"session" | "global">("global");
  const global = scope === "global";
  const { data, error, loading, load } = useLoader<Variable[]>(conn, () => serverApi.variables(conn.id, status, global), [status, global]);
  const [every, setEvery] = useState("0");
  const [editing, setEditing] = useState<{ name: string; value: string; original: string } | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    load();
  }, [load]);
  useAutoRefresh(active && status, every, load);

  const rows = useMemo(() => (data ?? []).filter((v) => matches(q, [v.name, v.value, v.description, v.group])), [data, q]);
  const described = rows.some((v) => v.description);
  const cols = (described ? 3 : 2) + (editable ? 1 : 0);

  const save = async () => {
    if (!editing) return;
    setSaving(true);
    try {
      await serverApi.setVariable(conn.id, editing.name, editing.value);
      toast.success(t("server.edited", { name: editing.name }));
      setEditing(null);
      load(true);
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };
  const submit = () => {
    if (!editing || editing.value === editing.original) return setEditing(null);
    if (conn.production) setConfirming(true);
    else save();
  };

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: rows.length })}</span>
        {scoped && (
          <Segmented
            className="ml-4 h-7 [&>button]:text-xs"
            value={scope}
            onChange={setScope}
            options={[
              { value: "global", label: t("server.global") },
              { value: "session", label: t("server.session") },
            ]}
          />
        )}
        {status && <AutoRefresh every={every} onChange={setEvery} />}
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        <table className={cx("w-full table-fixed text-xs", !data && "hidden")}>
          <thead className="sticky top-0 z-10 bg-subtle">
            <tr>
              <th className="w-80 px-2.5 py-1.5 text-left font-medium text-muted">{t("server.name")}</th>
              <th className="px-2.5 py-1.5 text-left font-medium text-muted">{t("server.value")}</th>
              {described && <th className="px-2.5 py-1.5 text-left font-medium text-muted">{t("server.description")}</th>}
              {editable && <th className="w-10" />}
            </tr>
          </thead>
          <tbody>
            {rows.map((v, i) => (
              <VariableRow
                key={`${v.group ?? ""}\u0000${v.name}`}
                v={v}
                header={v.group && v.group !== rows[i - 1]?.group ? v.group : undefined}
                cols={cols}
                described={described}
                onEdit={editable ? () => setEditing({ name: v.name, value: v.value, original: v.value }) : undefined}
                editDisabled={ro}
              />
            ))}
          </tbody>
        </table>
      </div>
      <Dialog
        open={!!editing}
        onClose={() => !saving && setEditing(null)}
        title={t("server.editTitle")}
        footer={
          <>
            <Button onClick={() => setEditing(null)} disabled={saving}>
              {t("common.cancel")}
            </Button>
            <Button variant="primary" disabled={saving} onClick={submit}>
              {t("common.save")}
            </Button>
          </>
        }
      >
        <Field label={<span className="font-mono">{editing?.name}</span>} hint={t("server.editHint")}>
          <Input
            autoFocus
            className="font-mono"
            value={editing?.value ?? ""}
            onChange={(e) => editing && setEditing({ ...editing, value: e.target.value })}
            onKeyDown={(e) => e.key === "Enter" && submit()}
          />
        </Field>
      </Dialog>
      <Confirm
        open={confirming}
        title={t("server.editProductionTitle")}
        message={t("server.editProductionMessage", { name: editing?.name ?? "", conn: conn.name })}
        confirmText={t("common.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirming(false)}
      />
    </>
  );
}

function VariableRow({ v, header, cols, described, onEdit, editDisabled }: {
  v: Variable;
  header?: string;
  cols: number;
  described: boolean;
  onEdit?: () => void;
  editDisabled: boolean;
}) {
  const { t } = useI18n();
  return (
    <>
      {header && (
        <tr className="border-t border-line bg-subtle/50">
          <td colSpan={cols} className="px-2.5 py-1 font-medium text-ink">
            {header}
          </td>
        </tr>
      )}
      <tr className="group border-t border-line hover:bg-subtle/60" onDoubleClick={() => !editDisabled && onEdit?.()}>
        <td className="truncate px-2.5 py-1 font-mono select-text" title={v.name}>
          {v.name}
        </td>
        <td className="truncate px-2.5 py-1 font-mono select-text" title={v.value}>
          {v.value}
        </td>
        {described && (
          <td className="truncate px-2.5 py-1 text-muted select-text" title={v.description}>
            {v.description}
          </td>
        )}
        {onEdit && (
          <td className="px-1">
            <IconButton label={t("server.edit")} size="sm" className="size-6 opacity-0 group-hover:opacity-100" disabled={editDisabled} onClick={onEdit}>
              <Pencil size={12} />
            </IconButton>
          </td>
        )}
      </tr>
    </>
  );
}

function SlowLog({ conn, q }: { conn: ConnView; q: string }) {
  const { t } = useI18n();
  const toast = useToast();
  const [count, setCount] = useState("128");
  const { data, error, loading, load } = useLoader<SlowEntry[]>(conn, () => serverApi.slowlog(conn.id, Number(count)), [count]);
  const [clearing, setClearing] = useState(false);

  useEffect(() => {
    load();
  }, [load]);

  const rows = useMemo(() => (data ?? []).filter((e) => matches(q, [e.command, e.client, e.clientName])), [data, q]);

  const reset = async () => {
    try {
      await serverApi.slowlogReset(conn.id);
      toast.success(t("server.slowlogCleared"));
      load(true);
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: rows.length })}</span>
        <span className="ml-3 shrink-0">{t("server.slowlogCount")}</span>
        <Select size="sm" className="w-16 shrink-0" value={count} options={SLOWLOG_COUNTS.map((v) => ({ value: v, label: v }))} onChange={setCount} />
        <IconButton label={t("server.slowlogClear")} size="sm" tone="danger" disabled={!!conn.readOnly || !data?.length} onClick={() => setClearing(true)}>
          <Eraser size={14} />
        </IconButton>
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        {data && !data.length ? (
          <Empty icon={<Activity size={22} />} title={t("server.slowlogEmpty")} desc={t("server.slowlogEmptyHint")} compact />
        ) : (
          <table className="w-full table-fixed text-xs">
            <thead className="sticky top-0 z-10 bg-subtle">
              <tr>
                <th className="w-16 px-2.5 py-1.5 text-left font-medium text-muted">ID</th>
                <th className="w-40 px-2.5 py-1.5 text-left font-medium text-muted">{t("server.slowlogAt")}</th>
                <th className="w-24 px-2.5 py-1.5 text-right font-medium text-muted">{t("server.slowlogDuration")}</th>
                <th className="px-2.5 py-1.5 text-left font-medium text-muted">{t("server.slowlogCommand")}</th>
                <th className="w-44 px-2.5 py-1.5 text-left font-medium text-muted">{t("server.slowlogClient")}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((e) => (
                <tr key={e.id} className="border-t border-line hover:bg-subtle/60">
                  <td className="px-2.5 py-1 font-mono tabular-nums text-muted">{e.id}</td>
                  <td className="px-2.5 py-1 tabular-nums">{formatDateTime(e.at * 1000)}</td>
                  <td className="px-2.5 py-1 text-right tabular-nums">{formatMicros(e.durationUs)}</td>
                  <td className="truncate px-2.5 py-1 font-mono select-text" title={e.command}>
                    {e.command}
                  </td>
                  <td className="truncate px-2.5 py-1 font-mono text-muted select-text" title={e.clientName ? `${e.client} (${e.clientName})` : e.client}>
                    {e.client}
                    {e.clientName && ` (${e.clientName})`}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
      <Confirm
        open={clearing}
        title={t("server.slowlogClear")}
        message={t("server.slowlogClearMessage")}
        danger
        onConfirm={reset}
        onClose={() => setClearing(false)}
      />
    </>
  );
}

function ClusterNodes({ conn, q, active }: { conn: ConnView; q: string; active: boolean }) {
  const { t } = useI18n();
  const { data, error, loading, load } = useLoader<Grid | null>(conn, () => serverApi.clusterNodes(conn.id), []);
  const [every, setEvery] = useState("0");

  useEffect(() => {
    load();
  }, []);
  useAutoRefresh(active, every, load);

  const rows = useMemo(() => (data?.rows ?? []).filter((r) => matches(q, r)), [data, q]);

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: rows.length })}</span>
        <AutoRefresh every={every} onChange={setEvery} />
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        <GridTable data={data} rows={rows} />
      </div>
    </>
  );
}

const ruleList = (l: string[]) => l.join(" ");

/** ACL 用户：规则按键、频道、命令分列显示，双击查看完整规则，可以新建、编辑和删除。 */
function AclUsersView({ conn, q }: { conn: ConnView; q: string }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const kv = db.states[conn.id]?.info?.kv;
  const ro = !!conn.readOnly;
  const { data, error, loading, load } = useLoader<AclUsers>(conn, () => kvApi.aclUsers(conn.id), []);
  const [detail, setDetail] = useState<AclUser | null>(null);
  const [editing, setEditing] = useState<{ user: AclUser | null } | null>(null);
  const [dropping, setDropping] = useState<AclUser | null>(null);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; user: AclUser } | null>(null);

  useEffect(() => {
    load();
  }, []);

  const users = useMemo(() => (data?.users ?? []).filter((u) => matches(q, [u.name, u.rules])), [data, q]);
  const password = (u: AclUser) => (u.nopass ? t("server.acl.nopass") : u.passwords ? t("server.acl.passwords", { count: u.passwords }) : t("server.acl.noPassword"));
  const undeletable = (u: AclUser) => (u.name === "default" ? t("server.acl.defaultUndeletable") : u.name === data?.current ? t("server.acl.currentUndeletable") : "");
  const th = "px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-muted";
  const td = "truncate px-2.5 py-1 font-mono select-text";
  const menuItems = (u: AclUser): MenuItem[] => [
    { label: t("server.acl.view"), onClick: () => setDetail(u) },
    { label: t("server.acl.edit"), icon: <Pencil size={14} />, disabled: ro, onClick: () => setEditing({ user: u }) },
    { label: t("server.acl.drop"), icon: <Trash2 size={14} />, danger: true, disabled: ro || !!undeletable(u), desc: undeletable(u) || undefined, onClick: () => setDropping(u) },
  ];

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: users.length })}</span>
        {data?.current && <span className="ml-4">{t("server.acl.current", { name: data.current })}</span>}
        {kv && (
          <Button size="sm" className="ml-auto" icon={<Plus size={14} />} disabled={ro} onClick={() => setEditing({ user: null })}>
            {t("server.acl.add")}
          </Button>
        )}
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <table className="w-full table-fixed text-xs">
          <thead className="sticky top-0 z-10 bg-subtle">
            <tr>
              <th className={cx(th, "w-44")}>{t("server.acl.user")}</th>
              <th className={cx(th, "w-16")}>{t("server.acl.status")}</th>
              <th className={cx(th, "w-28")}>{t("server.acl.password")}</th>
              <th className={th}>{t("server.acl.keys")}</th>
              <th className={cx(th, "w-32")}>{t("server.acl.channels")}</th>
              <th className={th}>{t("server.acl.commands")}</th>
              <th className={cx(th, "w-20")}>{t("server.acl.selectors")}</th>
            </tr>
          </thead>
          <tbody>
            {users.map((u) => (
              <tr
                key={u.name}
                className="border-t border-line hover:bg-subtle/60"
                onDoubleClick={() => setDetail(u)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  setMenu({ at: { x: e.clientX, y: e.clientY }, user: u });
                }}
              >
                <td className={td} title={u.name}>
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate">{u.name}</span>
                    {u.name === data?.current && <Tag>{t("server.acl.me")}</Tag>}
                  </span>
                </td>
                <td className={cx("px-2.5 py-1", u.enabled ? "text-emerald-600 dark:text-emerald-400" : "text-muted")}>
                  {t(u.enabled ? "server.acl.on" : "server.acl.off")}
                </td>
                <td className="truncate px-2.5 py-1">{password(u)}</td>
                <td className={td} title={ruleList(u.keys)}>
                  {ruleList(u.keys)}
                </td>
                <td className={td} title={ruleList(u.channels)}>
                  {ruleList(u.channels)}
                </td>
                <td className={td} title={ruleList(u.commands)}>
                  {ruleList(u.commands)}
                </td>
                <td className="px-2.5 py-1 tabular-nums text-muted">{u.selectors.length || ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <LoadError error={error} />
        {data && !users.length && <Empty icon={<Activity size={22} />} title={t("server.acl.empty")} compact />}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu ? menuItems(menu.user) : []} onClose={() => setMenu(null)} />
      {editing && kv && (
        <AclUserDialog
          conn={conn}
          kv={kv}
          user={editing.user}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null);
            load(true);
          }}
        />
      )}
      {dropping && (
        <AclDropDialog
          conn={conn}
          user={dropping}
          onClose={() => setDropping(null)}
          onDone={() => {
            toast.success(t("server.acl.dropped", { name: dropping.name }));
            setDropping(null);
            load(true);
          }}
        />
      )}
      <Dialog
        open={!!detail}
        onClose={() => setDetail(null)}
        title={t("server.acl.detailTitle", { name: detail?.name ?? "" })}
        width="max-w-2xl"
        divided
        footer={
          detail && (
            <Button
              icon={<Pencil size={14} />}
              disabled={ro || !kv}
              onClick={() => {
                setEditing({ user: detail });
                setDetail(null);
              }}
            >
              {t("server.acl.edit")}
            </Button>
          )
        }
      >
        {detail && (
          <div className="flex flex-col gap-3 text-xs">
            <AclSection label={t("server.acl.status")} value={`${t(detail.enabled ? "server.acl.on" : "server.acl.off")} · ${password(detail)}`} plain />
            <AclSection label={t("server.acl.keys")} value={ruleList(detail.keys)} />
            <AclSection label={t("server.acl.channels")} value={ruleList(detail.channels)} />
            <AclSection label={t("server.acl.commands")} value={ruleList(detail.commands)} />
            {detail.selectors.map((s, i) => (
              <AclSection key={i} label={t("server.acl.selector", { n: i + 1 })} value={s} />
            ))}
            {detail.flags.length > 0 && <AclSection label={t("server.acl.flags")} value={ruleList(detail.flags)} />}
            <AclSection label={t("server.acl.rules")} value={`ACL SETUSER ${detail.name} ${detail.rules}`} />
          </div>
        )}
      </Dialog>
    </>
  );
}

function AclDropDialog({ conn, user, onClose, onDone }: { conn: ConnView; user: AclUser; onClose: () => void; onDone: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [persist, setPersist] = useState(true);
  const [busy, setBusy] = useState(false);
  const drop = async () => {
    setBusy(true);
    try {
      await kvApi.aclDrop(conn.id, user.name, persist);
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
      onClose={() => !busy && onClose()}
      title={t("server.acl.dropTitle")}
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </Button>
          <Button variant="danger" disabled={busy} onClick={drop}>
            {t("server.acl.drop")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <div className="text-sm text-muted">{t(conn.production ? "server.acl.dropProductionMessage" : "server.acl.dropMessage", { name: user.name, conn: conn.name })}</div>
        <SwitchRow title={t("server.acl.persist")} desc={t("server.acl.persistHint")} checked={persist} onChange={setPersist} />
      </div>
    </Dialog>
  );
}

function AclSection({ label, value, plain }: { label: string; value: string; plain?: boolean }) {
  return (
    <div className="flex flex-col gap-1">
      <span className="font-medium text-muted">{label}</span>
      <div className={cx("rounded-lg border border-line bg-subtle/40 px-2.5 py-1.5 break-all whitespace-pre-wrap select-text", !plain && "font-mono")}>
        {value || "—"}
      </div>
    </div>
  );
}
