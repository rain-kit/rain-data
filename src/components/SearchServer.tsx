import { CircleHelp, Loader2, RefreshCw, Search, Square } from "lucide-react";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { formatBytes, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { healthClass, searchApi } from "../lib/search";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";
import { Button, Confirm, cx, Dialog, IconButton, Input, Segmented, SwitchRow } from "./ui";

type View = "overview" | "nodes" | "shards" | "tasks" | "settings";
const AUTO_MS = 5000;

type Row = Record<string, unknown>;
interface Col {
  key: string;
  label: string;
  right?: boolean;
  render?: (r: Row) => ReactNode;
}

const num = (v: unknown) => (v === null || v === undefined || v === "" ? null : Number(v));
const bytes = (v: unknown) => (num(v) === null ? "" : formatBytes(num(v)!));
const pct = (v: unknown) => (num(v) === null ? "" : `${num(v)}%`);

/** 搜索引擎的服务器监控：概览、节点、分片、任务和集群设置。 */
export default function SearchServer({ conn, active }: { conn: ConnView; active: boolean }) {
  const { t } = useI18n();
  const toast = useToast();
  const [view, setView] = useState<View>("overview");
  const [q, setQ] = useState("");
  const [auto, setAuto] = useState(false);
  const [data, setData] = useState<Partial<Record<View, unknown>>>({});
  const [loading, setLoading] = useState(false);
  const [cancelling, setCancelling] = useState<Row | null>(null);
  const [explaining, setExplaining] = useState<Row | null>(null);

  const load = async (v: View, quiet = false) => {
    setLoading(true);
    try {
      const get = <T,>(path: string) => searchApi.get<T>(conn.id, path);
      let value: unknown;
      if (v === "overview") {
        const [health, stats] = await Promise.all([get<Row>("/_cluster/health"), get<Row>("/_cluster/stats")]);
        value = { health, stats };
      } else if (v === "nodes")
        value = await get<Row[]>("/_cat/nodes?format=json&bytes=b&h=name,ip,node.role,master,heap.percent,ram.percent,cpu,load_1m,disk.used_percent,uptime,version");
      else if (v === "shards") value = await get<Row[]>("/_cat/shards?format=json&bytes=b&h=index,shard,prirep,state,docs,store,node,unassigned.reason");
      else if (v === "tasks") {
        const r = await get<{ tasks: Record<string, Row> }>("/_tasks?detailed=true&group_by=parents");
        value = Object.entries(r.tasks ?? {}).map(([id, x]) => ({ ...x, taskId: id }));
      } else {
        const r = await get<{ persistent: Row; transient: Row }>("/_cluster/settings?flat_settings=true");
        value = [
          ...Object.entries(r.persistent ?? {}).map(([key, value]) => ({ scope: "persistent", key, value })),
          ...Object.entries(r.transient ?? {}).map(([key, value]) => ({ scope: "transient", key, value })),
        ];
      }
      setData((d) => ({ ...d, [v]: value }));
    } catch (e) {
      if (!quiet) toast.error(e);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load(view);
  }, [view, conn.id]);

  useEffect(() => {
    if (!auto || !active) return;
    const id = window.setInterval(() => load(view, true), AUTO_MS);
    return () => clearInterval(id);
  }, [auto, active, view]);

  const cancelTask = async (r: Row) => {
    try {
      await searchApi.cancelTask(conn.id, String(r.taskId));
      toast.success(t("search.server.taskCancelled"));
      load("tasks", true);
    } catch (e) {
      toast.error(e);
    }
  };

  const cols: Record<Exclude<View, "overview">, Col[]> = {
    nodes: [
      { key: "name", label: t("search.server.col.name"), render: (r) => <span className="font-mono">{String(r.name ?? "")}{r.master === "*" ? " ★" : ""}</span> },
      { key: "ip", label: "IP" },
      { key: "node.role", label: t("search.server.col.roles") },
      { key: "heap.percent", label: "Heap", right: true, render: (r) => pct(r["heap.percent"]) },
      { key: "ram.percent", label: "RAM", right: true, render: (r) => pct(r["ram.percent"]) },
      { key: "cpu", label: "CPU", right: true, render: (r) => pct(r.cpu) },
      { key: "load_1m", label: "Load", right: true },
      { key: "disk.used_percent", label: t("search.server.col.disk"), right: true, render: (r) => pct(r["disk.used_percent"]) },
      { key: "uptime", label: t("search.server.col.uptime"), right: true },
      { key: "version", label: t("search.server.col.version") },
    ],
    shards: [
      { key: "index", label: t("search.index.name"), render: (r) => <span className="font-mono">{String(r.index ?? "")}</span> },
      { key: "shard", label: t("search.server.col.shard"), right: true },
      { key: "prirep", label: t("search.server.col.prirep"), render: (r) => t(r.prirep === "p" ? "search.server.primary" : "search.server.replica") },
      {
        key: "state",
        label: t("search.indices.col.status"),
        render: (r) => <span className={cx(r.state !== "STARTED" && "text-amber-600 dark:text-amber-400")}>{String(r.state ?? "")}</span>,
      },
      { key: "docs", label: t("search.cluster.docs"), right: true, render: (r) => (num(r.docs) === null ? "" : formatNumber(num(r.docs)!)) },
      { key: "store", label: t("search.cluster.size"), right: true, render: (r) => bytes(r.store) },
      { key: "node", label: t("search.server.col.node") },
      { key: "unassigned.reason", label: t("search.server.col.reason") },
      {
        key: "explain",
        label: "",
        render: (r) => (
          <IconButton label={t("search.server.explain")} size="sm" onClick={() => setExplaining(r)}>
            <CircleHelp size={13} />
          </IconButton>
        ),
      },
    ],
    tasks: [
      { key: "action", label: t("search.server.col.action"), render: (r) => <span className="font-mono">{String(r.action ?? "")}</span> },
      { key: "taskId", label: "ID", render: (r) => <span className="font-mono text-muted">{String(r.taskId)}</span> },
      { key: "description", label: t("search.server.col.description"), render: (r) => <span className="line-clamp-2 break-all">{String(r.description ?? "")}</span> },
      {
        key: "running_time_in_nanos",
        label: t("search.server.col.running"),
        right: true,
        render: (r) => (num(r.running_time_in_nanos) === null ? "" : formatDuration(num(r.running_time_in_nanos)! / 1e6)),
      },
      { key: "opaque", label: "X-Opaque-Id", render: (r) => String((r.headers as Row | undefined)?.["X-Opaque-Id"] ?? "") },
      {
        key: "cancel",
        label: "",
        render: (r) =>
          r.cancellable ? (
            <IconButton label={t("search.server.cancelTask")} size="sm" tone="danger" disabled={!!conn.readOnly} onClick={() => setCancelling(r)}>
              <Square size={12} />
            </IconButton>
          ) : null,
      },
    ],
    settings: [
      { key: "scope", label: t("search.server.col.scope") },
      { key: "key", label: t("search.server.col.key"), render: (r) => <span className="font-mono">{String(r.key)}</span> },
      { key: "value", label: t("search.server.col.value"), render: (r) => <span className="font-mono break-all">{typeof r.value === "string" ? r.value : JSON.stringify(r.value)}</span> },
    ],
  };

  const rows = useMemo(() => {
    if (view === "overview") return [];
    const list = (data[view] as Row[] | undefined) ?? [];
    const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!words.length) return list;
    return list.filter((r) => {
      const s = JSON.stringify(r).toLowerCase();
      return words.every((w) => s.includes(w));
    });
  }, [data, view, q]);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-3 border-b border-line px-3">
        <Segmented
          value={view}
          onChange={setView}
          options={(["overview", "nodes", "shards", "tasks", "settings"] as View[]).map((v) => ({ value: v, label: t(`search.server.${v}`) }))}
        />
        {view !== "overview" && (
          <Input
            className="h-8 w-60 text-[13px]"
            placeholder={t("server.search")}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
        )}
        <span className="flex-1" />
        <div className="w-40">
          <SwitchRow title={t("search.server.auto")} checked={auto} onChange={setAuto} />
        </div>
        <IconButton label={t("common.refresh")} size="sm" onClick={() => load(view)}>
          {loading ? <Loader2 size={15} className="animate-spin" /> : <RefreshCw size={15} />}
        </IconButton>
      </div>
      <div className="selectable min-h-0 flex-1 overflow-auto">
        {view === "overview" ? (
          <Overview value={data.overview as { health: Row; stats: Row } | undefined} />
        ) : (
          <table className="w-full border-collapse text-[13px]">
            <thead className="sticky top-0 bg-surface text-xs text-muted">
              <tr className="border-b border-line text-left">
                {cols[view].map((c) => (
                  <th key={c.key} className={cx("px-3 py-2 font-medium whitespace-nowrap", c.right && "text-right")}>
                    {c.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((r, i) => (
                <tr key={i} className="border-b border-line/60 hover:bg-subtle">
                  {cols[view].map((c) => (
                    <td key={c.key} className={cx("px-3 py-1.5 align-top", c.right && "text-right tabular-nums")}>
                      {c.render ? c.render(r) : String(r[c.key] ?? "")}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
      <Confirm
        open={!!cancelling}
        title={t("search.server.cancelTask")}
        message={t("search.server.cancelMessage", { action: String(cancelling?.action ?? ""), id: String(cancelling?.taskId ?? "") })}
        confirmText={t("search.server.cancelTask")}
        danger
        onConfirm={() => cancelling && cancelTask(cancelling)}
        onClose={() => setCancelling(null)}
      />
      {explaining && <ExplainDialog conn={conn} shard={explaining} onClose={() => setExplaining(null)} />}
    </div>
  );
}

interface Decider {
  decider: string;
  decision: string;
  explanation: string;
}

interface Explain {
  index: string;
  shard: number;
  primary: boolean;
  current_state: string;
  current_node?: { name: string };
  unassigned_info?: { reason: string; at?: string; details?: string; last_allocation_status?: string };
  can_allocate?: string;
  allocate_explanation?: string;
  can_remain_on_current_node?: string;
  can_rebalance_cluster?: string;
  rebalance_explanation?: string;
  node_allocation_decisions?: { node_name: string; node_decision: string; weight_ranking?: number; deciders?: Decider[] }[];
}

/** 分片为什么没有分配（或为什么在当前节点）：_cluster/allocation/explain 的结果。 */
function ExplainDialog({ conn, shard, onClose }: { conn: ConnView; shard: Row; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [value, setValue] = useState<Explain | null>(null);
  useEffect(() => {
    const body = { index: shard.index, shard: Number(shard.shard), primary: shard.prirep === "p" };
    searchApi
      .exec<Explain>(conn.id, "POST", "/_cluster/allocation/explain", body)
      .then(setValue)
      .catch((e) => {
        toast.error(e);
        onClose();
      });
  }, []);
  const line = (label: string, v: ReactNode) =>
    v ? (
      <div className="flex gap-3">
        <span className="w-32 shrink-0 text-muted">{label}</span>
        <span className="min-w-0 break-words">{v}</span>
      </div>
    ) : null;
  const decisionClass = (d: string) =>
    /^(yes|throttle|worse_balance)$/i.test(d) ? "text-emerald-600 dark:text-emerald-400" : /^(no|no_valid_shard_copy|no_attempt)$/i.test(d) ? "text-red-600 dark:text-red-400" : "text-amber-600 dark:text-amber-400";
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("search.server.explainTitle", { index: String(shard.index), shard: String(shard.shard), kind: t(shard.prirep === "p" ? "search.server.primary" : "search.server.replica") })}
      width="max-w-3xl"
      footer={<Button onClick={onClose}>{t("common.close")}</Button>}
    >
      {!value ? (
        <div className="flex items-center justify-center gap-2 py-16 text-xs text-muted">
          <Loader2 size={14} className="animate-spin" />
          {t("common.loading")}
        </div>
      ) : (
        <div className="selectable flex flex-col gap-4 text-[13px]">
          <div className="flex flex-col gap-1.5">
            {line(t("search.indices.col.status"), value.current_state)}
            {line(t("search.server.col.node"), value.current_node?.name)}
            {line(t("search.server.col.reason"), value.unassigned_info && [value.unassigned_info.reason, value.unassigned_info.at].filter(Boolean).join(" · "))}
            {line(t("search.server.explainDetails"), value.unassigned_info?.details)}
            {line(t("search.server.canAllocate"), value.can_allocate && <span className={decisionClass(value.can_allocate)}>{value.can_allocate}</span>)}
            {line(t("search.server.canRemain"), value.can_remain_on_current_node && <span className={decisionClass(value.can_remain_on_current_node)}>{value.can_remain_on_current_node}</span>)}
            {line(t("search.server.explanation"), value.allocate_explanation ?? value.rebalance_explanation)}
          </div>
          {!!value.node_allocation_decisions?.length && (
            <div className="flex flex-col gap-2">
              <span className="text-xs font-medium text-muted">{t("search.server.nodeDecisions")}</span>
              {value.node_allocation_decisions.map((n) => {
                const blocking = (n.deciders ?? []).filter((d) => d.decision.toUpperCase() !== "YES");
                return (
                  <div key={n.node_name} className="rounded-lg border border-line p-2.5">
                    <div className="flex items-center gap-2">
                      <span className="font-mono font-medium">{n.node_name}</span>
                      <span className={cx("text-xs", decisionClass(n.node_decision))}>{n.node_decision}</span>
                    </div>
                    {blocking.map((d) => (
                      <div key={d.decider} className="mt-1.5 text-xs">
                        <span className="font-mono text-muted">{d.decider}</span>
                        <span className={cx("ml-2", decisionClass(d.decision))}>{d.decision}</span>
                        <p className="mt-0.5 break-words">{d.explanation}</p>
                      </div>
                    ))}
                  </div>
                );
              })}
            </div>
          )}
          <details>
            <summary className="cursor-pointer text-xs text-muted select-none">JSON</summary>
            <pre className="mt-2 max-h-80 overflow-auto rounded-lg bg-subtle p-2 font-mono text-xs">{JSON.stringify(value, null, 2)}</pre>
          </details>
        </div>
      )}
    </Dialog>
  );
}

function Overview({ value }: { value?: { health: Row; stats: Row } }) {
  const { t } = useI18n();
  if (!value) return null;
  const h = value.health;
  const s = value.stats as {
    indices?: { count?: number; docs?: { count?: number }; store?: { size_in_bytes?: number } };
    nodes?: { versions?: string[]; jvm?: { mem?: { heap_used_in_bytes?: number; heap_max_in_bytes?: number } }; fs?: { total_in_bytes?: number; available_in_bytes?: number } };
  };
  const card = (label: string, v: ReactNode) => (
    <div className="flex flex-col gap-1 rounded-xl border border-line bg-surface p-3">
      <span className="text-xs text-muted">{label}</span>
      <span className="text-lg font-semibold tabular-nums">{v}</span>
    </div>
  );
  const heap = s.nodes?.jvm?.mem;
  const fs = s.nodes?.fs;
  return (
    <div className="grid grid-cols-[repeat(auto-fill,minmax(200px,1fr))] gap-3 p-4">
      {card(
        t("search.server.status"),
        <span className="flex items-center gap-2">
          <span className={cx("size-3 rounded-full", healthClass(String(h.status ?? "")))} />
          {String(h.status ?? "")}
        </span>,
      )}
      {card(t("search.cluster.nodes"), `${h.number_of_nodes ?? "-"} / ${h.number_of_data_nodes ?? "-"}`)}
      {card(t("search.cluster.indices"), formatNumber(s.indices?.count ?? 0))}
      {card(t("search.cluster.docs"), formatNumber(s.indices?.docs?.count ?? 0))}
      {card(t("search.cluster.size"), formatBytes(s.indices?.store?.size_in_bytes ?? 0))}
      {card(t("search.cluster.shards"), `${h.active_primary_shards ?? 0} / ${h.active_shards ?? 0}`)}
      {card(t("search.server.relocating"), `${h.relocating_shards ?? 0} / ${h.initializing_shards ?? 0} / ${h.unassigned_shards ?? 0}`)}
      {heap && card("JVM Heap", `${formatBytes(heap.heap_used_in_bytes ?? 0)} / ${formatBytes(heap.heap_max_in_bytes ?? 0)}`)}
      {fs && card(t("search.server.disk"), `${formatBytes((fs.total_in_bytes ?? 0) - (fs.available_in_bytes ?? 0))} / ${formatBytes(fs.total_in_bytes ?? 0)}`)}
      {s.nodes?.versions && card(t("search.server.col.version"), s.nodes.versions.join(", "))}
      {card(t("search.server.pending"), String(h.number_of_pending_tasks ?? 0))}
    </div>
  );
}
