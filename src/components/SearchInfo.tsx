import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Braces, CalendarClock, Copy, Hash, Layers, Link2, ToggleLeft, Type, Waves } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes, formatDateTime, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { healthClass, isDateType, isNumericType, searchStore, useSearchStore, type SearchField } from "../lib/search";
import { useToast } from "../lib/store";
import { ContextMenu, cx, Empty, Segmented } from "./ui";

/** 信息面板里的搜索引擎索引、别名或数据流。 */
export type SearchInfoTarget = { type: "search"; connId: string; kind: "index" | "alias" | "stream"; name: string };
export type InfoItem = [string, ReactNode];

const TAB_KEY = "info.searchTab";
type Tab = "fields" | "general";

function FieldIcon({ type }: { type: string }) {
  const cls = "shrink-0 text-muted";
  if (type === "object" || type === "nested" || type === "flattened") return <Braces size={13} className={cls} />;
  if (isNumericType(type)) return <Hash size={13} className={cls} />;
  if (isDateType(type)) return <CalendarClock size={13} className={cls} />;
  if (type === "boolean") return <ToggleLeft size={13} className={cls} />;
  return <Type size={13} className={cls} />;
}

const flatten = (fields: SearchField[], depth = 0, out: { field: SearchField; depth: number }[] = []) => {
  for (const field of fields) {
    out.push({ field, depth });
    if (field.children) flatten(field.children, depth + 1, out);
  }
  return out;
};

/** 选中索引、别名或数据流时信息面板的内容：默认显示映射里的字段和类型，“常规”页显示文档数、大小等。target 为空时返回 null。 */
export function useSearchInfo(
  target: SearchInfoTarget | null,
  ui: {
    spinner: ReactNode;
    errorText: (msg: string) => ReactNode;
    list: (items: InfoItem[]) => ReactNode;
    titleBlock: (icon: ReactNode, name: string, copyValue: string, kindLabel: string) => ReactNode;
  },
) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const store = useSearchStore();
  const [tab, setTab] = useState<Tab>(() => (localStorage.getItem(TAB_KEY) === "general" ? "general" : "fields"));
  const [failed, setFailed] = useState<{ key: string; error: string } | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; path: string } | null>(null);

  const connId = target?.connId ?? "";
  const name = target?.name ?? "";
  const open = !!target && db.states[connId]?.status === "open";
  const mk = `${connId}\u0000${name}`;
  const mapping = target ? store.mappings[mk] : undefined;
  const mappingLoading = !!store.loading[mk];
  const list = target ? store.lists[connId] : undefined;
  const error = failed?.key === mk ? failed.error : null;

  const loadMapping = (force: boolean) =>
    searchStore.loadMapping(connId, name, force).then(
      () => setFailed(null),
      (e) => setFailed({ key: mk, error: errorMessage(e) }),
    );
  // 读取失败后不自动重试，点刷新再读。
  useEffect(() => {
    if (open && tab === "fields" && !mapping && !mappingLoading && error === null) loadMapping(false);
  }, [mk, open, tab, mapping, mappingLoading, error]);
  useEffect(() => {
    if (open && !list) searchStore.loadIndices(connId).catch(() => {});
  }, [connId, open, !!list]);

  if (!target) return null;

  const changeTab = (v: Tab) => {
    setTab(v);
    localStorage.setItem(TAB_KEY, v);
  };
  const refreshing = (tab === "fields" && mappingLoading) || !!store.loading[connId];
  const refresh = () => {
    setFailed(null);
    if (tab === "fields") loadMapping(true);
    searchStore.loadIndices(connId, true).catch(toast.error);
  };

  const icon =
    target.kind === "index" ? (
      <Layers size={18} className="text-teal-600 dark:text-teal-400" />
    ) : target.kind === "alias" ? (
      <Link2 size={18} className="text-indigo-600 dark:text-indigo-400" />
    ) : (
      <Waves size={18} className="text-sky-600 dark:text-sky-400" />
    );
  const header = ui.titleBlock(icon, name, name, t(`search.tree.${target.kind}`));

  const health = (h: string) =>
    h && (
      <span className="inline-flex items-center gap-1.5">
        <span className={cx("size-2 rounded-full", healthClass(h))} />
        {h}
      </span>
    );
  const num = (v: number | null) => (v === null ? "" : formatNumber(v));
  const bytes = (v: number | null) => (v === null ? "" : formatBytes(v));

  const general = (): ReactNode => {
    if (!list) return ui.spinner;
    let items: InfoItem[] | null = null;
    if (target.kind === "index") {
      const ix = list.indices.find((i) => i.name === name);
      if (ix)
        items = [
          [t("info.search.health"), health(ix.health)],
          [t("search.indices.col.status"), t(ix.status === "close" ? "search.index.closed" : "search.index.opened")],
          [t("info.search.docs"), num(ix.docs)],
          [t("info.search.deleted"), num(ix.deleted)],
          [t("info.size"), bytes(ix.size)],
          [t("info.search.primarySize"), bytes(ix.primarySize)],
          [t("search.indices.col.shards"), `${ix.primaries} / ${ix.replicas}`],
          [
            t("search.indices.col.aliases"),
            list.aliases
              .filter((a) => a.indices.includes(name))
              .map((a) => a.name)
              .join(", "),
          ],
          [t("info.search.dataStream"), ix.dataStream],
          [t("search.indices.col.created"), ix.created ? formatDateTime(ix.created) : ""],
          ["UUID", ix.uuid],
        ];
    } else if (target.kind === "alias") {
      const a = list.aliases.find((x) => x.name === name);
      if (a)
        items = [
          [t("info.search.indices"), a.indices.join(", ")],
          [t("search.alias.writeIndex"), a.writeIndex],
          [t("search.alias.filter"), a.filtered ? t("info.search.set") : ""],
        ];
    } else {
      const s = list.dataStreams.find((x) => x.name === name);
      if (s)
        items = [
          [t("info.search.health"), health(s.status)],
          [t("info.search.timestampField"), s.timestampField],
          [t("info.search.backing"), formatNumber(s.indices.length)],
          [t("info.search.generation"), formatNumber(s.generation)],
          [t("info.search.template"), s.template],
        ];
    }
    return items ? <div className="px-4 pb-4">{ui.list(items)}</div> : ui.errorText(t("info.notFound"));
  };

  const fields = (): ReactNode => {
    if (error !== null) return ui.errorText(error);
    if (!mapping) return ui.spinner;
    const rows = flatten(mapping.fields);
    if (!rows.length) return <Empty compact icon={<Braces size={22} />} title={t("info.search.noFields")} />;
    return (
      <div className="pb-2 text-[13px]">
        {rows.map(({ field, depth }) => (
          <div
            key={field.path}
            title={field.path}
            className="flex h-7 items-center gap-1.5 pr-3 hover:bg-subtle"
            style={{ paddingLeft: 16 + depth * 14 }}
            onContextMenu={(e) => {
              e.preventDefault();
              setMenu({ x: e.clientX, y: e.clientY, path: field.path });
            }}
          >
            <FieldIcon type={field.type} />
            <span className={cx("min-w-0 truncate", field.multi && "text-muted")}>{field.name}</span>
            <span className="ml-auto shrink-0 pl-2 font-mono text-[11px] text-muted">{field.type}</span>
          </div>
        ))}
        <ContextMenu
          at={menu}
          items={[
            {
              label: t("search.tree.copyPath"),
              icon: <Copy size={14} />,
              onClick: () => menu && writeText(menu.path).then(() => toast.success(t("common.copied")), toast.error),
            },
          ]}
          onClose={() => setMenu(null)}
        />
      </div>
    );
  };

  return {
    tabs: (
      <Segmented
        className="h-7"
        value={tab}
        onChange={changeTab}
        options={[
          { value: "fields", label: t("info.search.fields") },
          { value: "general", label: t("info.general") },
        ]}
      />
    ),
    open,
    refreshing,
    refresh,
    body: open ? (
      <>
        {header}
        {tab === "fields" ? fields() : general()}
      </>
    ) : null,
  };
}
