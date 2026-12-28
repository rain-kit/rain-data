import { Activity, X } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { serverApi } from "../lib/api";
import { formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ClusterReplica, ConnView, Mutation, ServerCluster, ServerStorage } from "../lib/types";
import { AutoRefresh, GridTable, LoadError, matches, Toolbar, useAutoRefresh, useLoader } from "../pages/ServerTab";
import { Confirm, ContextMenu, cx, Empty, IconButton, Tag } from "./ui";

const th = "px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-muted";
const td = "max-w-md truncate px-2.5 py-1 font-mono whitespace-nowrap select-text";

const mutationId = (m: Mutation) => [m.database, m.table, m.id].join("\u0000");

/** 后台变更：没有完成的在前，可以取消。 */
export function MutationsView({ conn, q, active }: { conn: ConnView; q: string; active: boolean }) {
  const { t } = useI18n();
  const toast = useToast();
  const { data, error, loading, load } = useLoader<Mutation[]>(conn, () => serverApi.mutations(conn.id), []);
  const [every, setEvery] = useState("5");
  const [selected, setSelected] = useState<string | null>(null);
  const [menuAt, setMenuAt] = useState<{ x: number; y: number } | null>(null);
  const [killing, setKilling] = useState<Mutation | null>(null);

  useEffect(() => {
    load();
  }, []);
  useAutoRefresh(active, every, load);

  const rows = useMemo(() => (data ?? []).filter((m) => matches(q, [m.database, m.table, m.command, m.error, m.id])), [data, q]);
  const current = rows.find((m) => mutationId(m) === selected);
  const canKill = !conn.readOnly && !!current && !current.done;

  const kill = async (m: Mutation) => {
    try {
      await serverApi.killMutation(conn.id, m);
      toast.success(t("server.mutation.killed"));
      load(true);
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: rows.length })}</span>
        <AutoRefresh every={every} onChange={setEvery} />
        <IconButton label={t("server.mutation.kill")} size="sm" tone="danger" disabled={!canKill} onClick={() => current && setKilling(current)}>
          <X size={14} />
        </IconButton>
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        {data && !rows.length ? (
          <Empty icon={<Activity size={22} />} title={t("server.mutation.empty")} compact />
        ) : (
          <table className="w-full text-xs">
            <thead className="sticky top-0 z-10 bg-subtle">
              <tr>
                <th className={th}>{t("server.mutation.state")}</th>
                <th className={th}>{t("server.mutation.table")}</th>
                <th className={th}>{t("server.mutation.command")}</th>
                <th className={th}>{t("server.mutation.parts")}</th>
                <th className={th}>{t("server.mutation.created")}</th>
                <th className={th}>{t("server.mutation.error")}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((m) => {
                const id = mutationId(m);
                return (
                  <tr
                    key={id}
                    className={cx("border-t border-line", selected === id ? "bg-accent/10" : "hover:bg-subtle/60")}
                    onMouseDown={() => setSelected(id)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setSelected(id);
                      setMenuAt({ x: e.clientX, y: e.clientY });
                    }}
                  >
                    <td
                      className={cx(
                        "px-2.5 py-1 whitespace-nowrap",
                        m.done ? "text-emerald-600 dark:text-emerald-400" : m.error ? "text-red-600 dark:text-red-400" : "text-amber-600 dark:text-amber-400",
                      )}
                    >
                      {t(m.done ? "server.mutation.done" : m.error ? "server.mutation.failing" : "server.mutation.running")}
                    </td>
                    <td className={td}>{`${m.database}.${m.table}`}</td>
                    <td className={td} title={m.command}>
                      {m.command}
                    </td>
                    <td className={cx(td, "tabular-nums")}>{m.done ? "" : formatNumber(m.partsToDo)}</td>
                    <td className={td}>{m.created}</td>
                    <td className={cx(td, "text-red-600 dark:text-red-400")} title={m.error || undefined}>
                      {m.error}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
      <ContextMenu
        at={menuAt}
        items={[{ label: t("server.mutation.kill"), icon: <X size={14} />, danger: true, disabled: !canKill, onClick: () => current && setKilling(current) }]}
        onClose={() => setMenuAt(null)}
      />
      <Confirm
        open={!!killing}
        title={t("server.mutation.kill")}
        message={
          <div className="flex flex-col gap-2">
            <span>{t("server.mutation.killMessage")}</span>
            <code className="max-h-32 overflow-auto font-mono text-xs break-all whitespace-pre-wrap text-ink">{killing?.command}</code>
          </div>
        }
        confirmText={t("server.mutation.kill")}
        danger
        onConfirm={() => killing && kill(killing)}
        onClose={() => setKilling(null)}
      />
    </>
  );
}

function SectionTitle({ children }: { children: string }) {
  return <div className="px-3 pt-3 pb-1.5 text-xs font-medium text-muted">{children}</div>;
}

/** 磁盘空间和各分区的占用。 */
export function StorageView({ conn, q }: { conn: ConnView; q: string }) {
  const { t } = useI18n();
  const { data, error, loading, load } = useLoader<ServerStorage>(conn, () => serverApi.storage(conn.id), []);
  useEffect(() => {
    load();
  }, []);
  const partitions = useMemo(() => {
    // GridTable 用第一列作为行的标识，同一张表有多个分区，前面补一列编号。
    const list = (data?.partitions.rows ?? []).filter((r) => matches(q, r));
    return { columns: ["#", ...(data?.partitions.columns ?? [])], rows: list.map((r, i) => [String(i + 1), ...r]) };
  }, [data, q]);
  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.count", { count: partitions.rows.length })}</span>
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto">
        <LoadError error={error} />
        {data && (
          <>
            <SectionTitle>{t("server.storage.disks")}</SectionTitle>
            <GridTable data={data.disks} rows={data.disks.rows} />
            <SectionTitle>{t("server.storage.partitions")}</SectionTitle>
            <GridTable data={partitions} rows={partitions.rows} />
          </>
        )}
      </div>
    </>
  );
}

/** 按集群、分片列出副本，下面是当前服务器上复制表的状态。 */
export function ClusterView({ conn, q, active }: { conn: ConnView; q: string; active: boolean }) {
  const { t } = useI18n();
  const { data, error, loading, load } = useLoader<ServerCluster>(conn, () => serverApi.cluster(conn.id), []);
  const [every, setEvery] = useState("0");
  useEffect(() => {
    load();
  }, []);
  useAutoRefresh(active, every, load);

  const clusters = useMemo(() => {
    const out = new Map<string, Map<number, ClusterReplica[]>>();
    for (const n of data?.nodes ?? []) {
      if (!matches(q, [n.cluster, n.host, n.address])) continue;
      const shards = out.get(n.cluster) ?? new Map<number, ClusterReplica[]>();
      shards.set(n.shard, [...(shards.get(n.shard) ?? []), n]);
      out.set(n.cluster, shards);
    }
    return [...out];
  }, [data, q]);
  const replicas = useMemo(() => (data?.replicas.rows ?? []).filter((r) => matches(q, r)), [data, q]);

  const state = (n: ClusterReplica) =>
    n.active === false
      ? { text: t("server.topology.offline"), tone: "text-red-600 dark:text-red-400" }
      : n.errors
        ? { text: t("server.topology.errors", { n: n.errors, sec: n.recovery }), tone: "text-amber-600 dark:text-amber-400" }
        : n.active
          ? { text: t("server.topology.online"), tone: "text-emerald-600 dark:text-emerald-400" }
          : { text: t("server.topology.noErrors"), tone: "text-muted" };

  return (
    <>
      <Toolbar loading={loading} onRefresh={() => load()}>
        <span>{t("server.topology.count", { count: clusters.length })}</span>
        <AutoRefresh every={every} onChange={setEvery} />
      </Toolbar>
      <div className="min-h-0 flex-1 overflow-auto pb-4">
        <LoadError error={error} />
        {data && !clusters.length && !replicas.length && <Empty icon={<Activity size={22} />} title={t("server.topology.empty")} compact />}
        {clusters.map(([name, shards]) => (
          <div key={name}>
            <SectionTitle>{name}</SectionTitle>
            <div className="flex flex-wrap gap-3 px-3">
              {[...shards].map(([shard, nodes]) => (
                <div key={shard} className="min-w-64 rounded-lg border border-line bg-surface text-xs">
                  <div className="flex items-center justify-between gap-3 border-b border-line px-2.5 py-1.5 text-muted">
                    <span>{t("server.topology.shard", { n: shard })}</span>
                    <span>{t("server.topology.weight", { n: nodes[0].weight })}</span>
                  </div>
                  {nodes.map((n) => {
                    const s = state(n);
                    return (
                      <div key={n.replica} className="flex items-center gap-2 px-2.5 py-1.5" title={n.address}>
                        <span className="shrink-0 text-muted">{t("server.topology.replica", { n: n.replica })}</span>
                        <span className="min-w-0 flex-1 truncate font-mono select-text">{`${n.host}:${n.port}`}</span>
                        {n.local && <Tag>{t("server.topology.local")}</Tag>}
                        <span className={cx("shrink-0", s.tone)}>{s.text}</span>
                      </div>
                    );
                  })}
                </div>
              ))}
            </div>
          </div>
        ))}
        {replicas.length > 0 && data && (
          <>
            <SectionTitle>{t("server.topology.replicas")}</SectionTitle>
            <GridTable data={data.replicas} rows={replicas} />
          </>
        )}
      </div>
    </>
  );
}
