import { Layers, LayoutGrid, List, Loader2, Plus, RefreshCw, Search, SquareTerminal, Table2, Trash2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import SearchDialog, { type SearchTask } from "../components/SearchDialogs";
import { Button, ContextMenu, cx, Empty, IconButton, Input, Segmented, Select, Tag, type MenuItem } from "../components/ui";
import { useDb } from "../lib/db";
import { formatBytes, formatDateTime, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { healthClass, searchApi, searchRequestText, searchStore, useSearchStore, type IndexInfo } from "../lib/search";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

interface Health {
  cluster_name: string;
  status: string;
  number_of_nodes: number;
  number_of_data_nodes: number;
  active_primary_shards: number;
  active_shards: number;
  unassigned_shards: number;
}

type SortBy = "name" | "docs" | "size" | "created";
/** 空字符串表示不过滤；close 是关闭的索引。 */
type HealthFilter = "" | "green" | "yellow" | "red" | "close";
const REFRESH_CHOICES = [0, 5, 10, 30, 60];
const VIEW_KEY = "search.indices.view";

/** 搜索引擎的索引列表：集群概况、筛选和排序，按卡片或列表显示，可以自动刷新。 */
export default function SearchIndicesTab({
  conn,
  active,
  onOpenDocs,
  onOpenConsole,
}: {
  conn: ConnView;
  active: boolean;
  onOpenDocs: (index: string) => void;
  onOpenConsole: (text: string) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const info = db.states[conn.id]?.info?.search;
  const store = useSearchStore();
  const list = store.lists[conn.id];
  const loading = !!store.loading[conn.id];
  const [health, setHealth] = useState<Health | null>(null);
  const [q, setQ] = useState("");
  const [hidden, setHidden] = useState(false);
  const [sortBy, setSortBy] = useState<SortBy>("name");
  const [healthFilter, setHealthFilter] = useState<HealthFilter>("");
  const [view, setView] = useState<"list" | "cards">(() => (localStorage.getItem(VIEW_KEY) === "cards" ? "cards" : "list"));
  const [every, setEvery] = useState(0);
  const [selected, setSelected] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; index: IndexInfo } | null>(null);
  const [task, setTask] = useState<SearchTask | null>(null);
  const ro = !!conn.readOnly;

  const refresh = async (quiet = false) => {
    try {
      const [h] = await Promise.all([searchApi.get<Health>(conn.id, "/_cluster/health"), searchStore.loadIndices(conn.id, true)]);
      setHealth(h);
    } catch (e) {
      if (!quiet) toast.error(e);
    }
  };

  useEffect(() => {
    refresh();
  }, [conn.id]);

  useEffect(() => {
    if (!every || !active) return;
    const id = window.setInterval(() => refresh(true), every * 1000);
    return () => clearInterval(id);
  }, [every, active, conn.id]);

  const indices = useMemo(() => {
    const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
    // 含 * 或 ? 的词按通配符匹配整个名称，其他的按包含匹配。
    const tests = words.map((w) => {
      if (!/[*?]/.test(w)) return (name: string) => name.includes(w);
      const re = new RegExp(`^${w.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".")}$`);
      return (name: string) => re.test(name);
    });
    const healthOk = (i: IndexInfo) => !healthFilter || (healthFilter === "close" ? i.status === "close" : i.health === healthFilter);
    const out = (list?.indices ?? []).filter((i) => (hidden || !i.hidden) && healthOk(i) && tests.every((test) => test(i.name.toLowerCase())));
    const num = (v: number | null) => v ?? -1;
    return out.sort((a, b) =>
      sortBy === "docs"
        ? num(b.docs) - num(a.docs)
        : sortBy === "size"
          ? num(b.size) - num(a.size)
          : sortBy === "created"
            ? num(b.created) - num(a.created)
            : a.name.localeCompare(b.name),
    );
  }, [list, q, hidden, sortBy, healthFilter]);

  const totals = useMemo(() => {
    const all = list?.indices ?? [];
    return {
      count: all.length,
      docs: all.reduce((s, i) => s + (i.docs ?? 0), 0),
      size: all.reduce((s, i) => s + (i.size ?? 0), 0),
    };
  }, [list]);

  const aliasesOf = useMemo(() => {
    const m = new Map<string, string[]>();
    for (const a of list?.aliases ?? []) for (const i of a.indices) m.set(i, [...(m.get(i) ?? []), a.name]);
    return m;
  }, [list]);

  const setViewMode = (v: "list" | "cards") => {
    setView(v);
    localStorage.setItem(VIEW_KEY, v);
  };

  const menuItems = (ix: IndexInfo): MenuItem[] => {
    const closed = ix.status === "close";
    return [
      { label: t("search.docs.open"), icon: <Table2 size={14} />, disabled: closed, onClick: () => onOpenDocs(ix.name) },
      { label: t("search.tree.queryInConsole"), icon: <SquareTerminal size={14} />, onClick: () => onOpenConsole(searchRequestText(ix.name)) },
      { label: t("search.alias.add"), icon: <Plus size={14} />, divider: true, disabled: ro, onClick: () => setTask({ type: "addAlias", conn, index: ix.name }) },
      closed
        ? { label: t("search.index.openIndex"), disabled: ro, onClick: () => setTask({ type: "indexOp", conn, index: ix.name, op: "open" }) }
        : { label: t("search.index.closeIndex"), disabled: ro, onClick: () => setTask({ type: "indexOp", conn, index: ix.name, op: "close" }) },
      { label: t("search.index.refreshIndex"), disabled: ro || closed, onClick: () => setTask({ type: "indexOp", conn, index: ix.name, op: "refresh" }) },
      { label: t("search.index.delete"), icon: <Trash2 size={14} />, danger: true, disabled: ro, onClick: () => setTask({ type: "deleteIndex", conn, index: ix.name }) },
    ];
  };

  const rowProps = (ix: IndexInfo) => ({
    onMouseDown: () => setSelected(ix.name),
    onDoubleClick: () => ix.status !== "close" && onOpenDocs(ix.name),
    onContextMenu: (e: React.MouseEvent) => {
      e.preventDefault();
      setSelected(ix.name);
      setMenu({ at: { x: e.clientX, y: e.clientY }, index: ix });
    },
  });

  const stat = (label: string, value: string) => (
    <div className="flex min-w-0 flex-col">
      <span className="text-[11px] text-muted">{label}</span>
      <span className="truncate text-sm font-medium tabular-nums">{value}</span>
    </div>
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 flex-wrap items-center gap-x-8 gap-y-2 border-b border-line px-4 py-3">
        <div className="flex min-w-0 items-center gap-2">
          <span className={cx("size-2.5 shrink-0 rounded-full", healthClass(health?.status ?? ""))} title={health?.status} />
          <div className="flex min-w-0 flex-col">
            <span className="truncate text-sm font-semibold">{health?.cluster_name ?? info?.clusterName ?? conn.name}</span>
            <span className="truncate text-[11px] text-muted">{info ? searchVersion(info) : ""}</span>
          </div>
        </div>
        {health && stat(t("search.cluster.nodes"), `${health.number_of_nodes} / ${health.number_of_data_nodes}`)}
        {stat(t("search.cluster.indices"), formatNumber(totals.count))}
        {stat(t("search.cluster.docs"), formatNumber(totals.docs))}
        {stat(t("search.cluster.size"), formatBytes(totals.size))}
        {health && stat(t("search.cluster.shards"), `${health.active_primary_shards} / ${health.active_shards}`)}
        {health && health.unassigned_shards > 0 && stat(t("search.cluster.unassigned"), String(health.unassigned_shards))}
      </div>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <Input
          className="h-8 w-60 text-[13px]"
          placeholder={t("search.indices.filter")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={13} className="mr-1.5 text-muted" />}
        />
        <label className="flex items-center gap-1.5 text-xs text-muted select-none">
          <input type="checkbox" checked={hidden} onChange={(e) => setHidden(e.target.checked)} />
          {t("search.tree.showHidden")}
        </label>
        <Select<HealthFilter>
          size="sm"
          className="w-32"
          value={healthFilter}
          onChange={setHealthFilter}
          options={(["", "green", "yellow", "red", "close"] as HealthFilter[]).map((h) => ({ value: h, label: t(`search.indices.health.${h || "all"}`) }))}
        />
        <Select<SortBy>
          size="sm"
          className="w-36"
          value={sortBy}
          onChange={setSortBy}
          options={(["name", "docs", "size", "created"] as SortBy[]).map((s) => ({ value: s, label: t(`search.indices.sort.${s}`) }))}
        />
        <span className="flex-1" />
        <Select
          size="sm"
          className="w-32"
          value={String(every)}
          onChange={(v) => setEvery(Number(v))}
          options={REFRESH_CHOICES.map((n) => ({ value: String(n), label: n ? t("search.indices.every", { n }) : t("search.indices.manual") }))}
        />
        <IconButton label={t("common.refresh")} size="sm" onClick={() => refresh()}>
          {loading ? <Loader2 size={15} className="animate-spin" /> : <RefreshCw size={15} />}
        </IconButton>
        <Segmented
          value={view}
          onChange={setViewMode}
          options={[
            { value: "list" as const, label: <List size={14} /> },
            { value: "cards" as const, label: <LayoutGrid size={14} /> },
          ]}
        />
        <Button size="sm" variant="primary" icon={<Plus size={14} />} disabled={ro} onClick={() => setTask({ type: "createIndex", conn })}>
          {t("search.index.create")}
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {!list ? (
          loading && (
            <div className="flex items-center justify-center gap-2 pt-16 text-xs text-muted">
              <Loader2 size={14} className="animate-spin" />
              {t("common.loading")}
            </div>
          )
        ) : indices.length === 0 ? (
          <Empty icon={<Layers size={28} />} title={t(q ? "search.indices.noMatch" : "search.indices.empty")} />
        ) : view === "list" ? (
          <table className="w-full border-collapse text-[13px]">
            <thead className="sticky top-0 z-10 bg-surface text-xs text-muted">
              <tr className="border-b border-line text-left">
                <th className="w-8 px-3 py-2" />
                <th className="px-2 py-2 font-medium">{t("search.index.name")}</th>
                <th className="px-2 py-2 font-medium">{t("search.indices.col.status")}</th>
                <th className="px-2 py-2 text-right font-medium">{t("search.indices.col.shards")}</th>
                <th className="px-2 py-2 text-right font-medium">{t("search.cluster.docs")}</th>
                <th className="px-2 py-2 text-right font-medium">{t("search.cluster.size")}</th>
                <th className="px-2 py-2 font-medium">{t("search.indices.col.aliases")}</th>
                <th className="px-3 py-2 font-medium">{t("search.indices.col.created")}</th>
              </tr>
            </thead>
            <tbody>
              {indices.map((ix) => (
                <tr
                  key={ix.name}
                  {...rowProps(ix)}
                  className={cx("cursor-default border-b border-line/60", selected === ix.name ? "bg-accent/10" : "hover:bg-subtle", ix.status === "close" && "text-muted")}
                >
                  <td className="px-3 py-1.5">
                    <span className={cx("block size-2 rounded-full", healthClass(ix.health))} title={ix.health} />
                  </td>
                  <td className="max-w-80 truncate px-2 py-1.5 font-mono">
                    {ix.name}
                    {ix.hidden && (
                      <Tag outline className="ml-2">
                        {t("search.index.hidden")}
                      </Tag>
                    )}
                    {ix.dataStream && (
                      <Tag outline className="ml-2">
                        {ix.dataStream}
                      </Tag>
                    )}
                  </td>
                  <td className="px-2 py-1.5">{t(ix.status === "close" ? "search.index.closed" : "search.index.opened")}</td>
                  <td className="px-2 py-1.5 text-right tabular-nums">
                    {ix.primaries} / {ix.replicas}
                  </td>
                  <td className="px-2 py-1.5 text-right tabular-nums">{ix.docs === null ? "" : formatNumber(ix.docs)}</td>
                  <td className="px-2 py-1.5 text-right tabular-nums">{ix.size === null ? "" : formatBytes(ix.size)}</td>
                  <td className="max-w-60 truncate px-2 py-1.5 text-muted">{aliasesOf.get(ix.name)?.join(", ")}</td>
                  <td className="px-3 py-1.5 whitespace-nowrap text-muted tabular-nums">{ix.created ? formatDateTime(ix.created) : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : (
          <div className="grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-3 p-3">
            {indices.map((ix) => (
              <div
                key={ix.name}
                {...rowProps(ix)}
                className={cx(
                  "flex cursor-default flex-col gap-2 rounded-xl border bg-surface p-3",
                  selected === ix.name ? "border-accent ring-1 ring-accent/25" : "border-line hover:bg-subtle/60",
                  ix.status === "close" && "opacity-60",
                )}
              >
                <div className="flex min-w-0 items-center gap-2">
                  <span className={cx("size-2 shrink-0 rounded-full", healthClass(ix.health))} />
                  <span className="truncate font-mono text-[13px] font-medium" title={ix.name}>
                    {ix.name}
                  </span>
                  {ix.hidden && <Tag outline>{t("search.index.hidden")}</Tag>}
                </div>
                <div className="grid grid-cols-2 gap-2">
                  {stat(t("search.cluster.docs"), ix.docs === null ? "-" : formatNumber(ix.docs))}
                  {stat(t("search.cluster.size"), ix.size === null ? "-" : formatBytes(ix.size))}
                  {stat(t("search.indices.col.shards"), `${ix.primaries} / ${ix.replicas}`)}
                  {stat(t("search.indices.col.status"), t(ix.status === "close" ? "search.index.closed" : "search.index.opened"))}
                </div>
                {aliasesOf.get(ix.name) && <div className="truncate text-[11px] text-muted">{aliasesOf.get(ix.name)!.join(", ")}</div>}
              </div>
            ))}
          </div>
        )}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu ? menuItems(menu.index) : []} onClose={() => setMenu(null)} />
      <SearchDialog task={task} onClose={() => setTask(null)} />
    </div>
  );
}

/** 版本显示，与后端 SearchInfo::display 一致。 */
export function searchVersion(info: { distribution: string; version: string; flavor?: string }): string {
  const name = info.distribution === "opensearch" ? "OpenSearch" : "Elasticsearch";
  return `${name} ${info.version}${info.flavor === "oss" ? " (OSS)" : ""}`;
}
