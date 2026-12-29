import { ArrowDown, ArrowUp, FileCode2, Grid2x2Plus, LayoutGrid, List, Loader2, RefreshCw, Search } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import type { InfoTarget } from "../components/InfoPanel";
import ObjectIcon from "../components/ObjectIcon";
import { useObjectActions, type ObjTarget } from "../components/ObjectActions";
import { Button, ContextMenu, cx, Empty, IconButton, Input, Segmented, type MenuItem } from "../components/ui";
import { dbApi, errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes, formatNumber, selectSql } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { MessageKey } from "../locales/zh-CN";
import type { ConnView, TableStat } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  /** 要选中并滚动到的表或视图，n 变化时生效。 */
  focus?: { name: string; n: number };
  onOpenTable: (conn: ConnView, database: string, schema: string, table: string) => void;
  /** sql：编辑器里预填的语句。 */
  onNewQuery: (conn: ConnView, database: string, sql?: string) => void;
  /** 选中对象或点击空白处后调用，信息面板显示这个对象或数据库。 */
  onFocus: (target: InfoTarget) => void;
}

type Col = keyof Omit<TableStat, "name" | "kind" | "noStats">;

/** 详细信息视图的列，所有行都没有值的列不显示。 */
const COLUMNS: { key: Col; label: MessageKey; numeric?: boolean; format?: (v: number) => string }[] = [
  { key: "rows", label: "objects.col.rows", numeric: true, format: formatNumber },
  { key: "dataSize", label: "objects.col.dataSize", numeric: true, format: formatBytes },
  { key: "indexSize", label: "objects.col.indexSize", numeric: true, format: formatBytes },
  { key: "engine", label: "objects.col.engine" },
  { key: "collation", label: "objects.col.collation" },
  { key: "autoIncrement", label: "objects.col.autoIncrement", numeric: true, format: formatNumber },
  { key: "created", label: "objects.col.created" },
  { key: "updated", label: "objects.col.updated" },
  { key: "owner", label: "objects.col.owner" },
  { key: "comment", label: "objects.col.comment" },
];

const VIEW_KEY = "objects.view";
const hasValue = (v: unknown) => v !== null && v !== undefined && v !== "";

/** 对象列表：一个数据库（模式）下的表和视图，带行数、大小等信息。 */
export default function ObjectsTab({ conn, database, schema, focus, onOpenTable, onNewQuery, onFocus }: Props) {
  const { t } = useI18n();
  const actions = useObjectActions();
  const db = useDb();
  const [list, setList] = useState<TableStat[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [q, setQ] = useState("");
  const [view, setView] = useState<"list" | "detail">(() => (localStorage.getItem(VIEW_KEY) === "list" ? "list" : "detail"));
  const [sort, setSort] = useState<{ key: "name" | Col; desc: boolean }>({ key: "name", desc: false });
  const [selected, setSelected] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const target: ObjTarget = { conn, database, schema };
  const loadSeq = useRef(0);
  const bodyRef = useRef<HTMLDivElement>(null);
  /** 已经滚动过去的 focus.n。 */
  const scrolled = useRef(0);

  const load = async () => {
    const seq = ++loadSeq.current;
    setLoading(true);
    try {
      // 恢复的标签打开时连接可能还没打开。
      await db.open(conn.id);
      const stats = await dbApi.tableStats(conn.id, database, schema);
      if (seq !== loadSeq.current) return;
      setList(stats);
      setError(null);
    } catch (e) {
      if (seq === loadSeq.current) setError(errorMessage(e));
    } finally {
      if (seq === loadSeq.current) setLoading(false);
    }
  };

  // 换了数据库时清掉上一个数据库的列表和选中。
  const where = useRef("");
  useEffect(() => {
    const key = [conn.id, database, schema].join("\u0000");
    if (where.current && where.current !== key) {
      setList(null);
      setError(null);
      setSelected(null);
    }
    where.current = key;
    load();
  }, [conn.id, database, schema]);

  useEffect(() => {
    if (!focus) return;
    setSelected(focus.name);
    setQ((cur) => (cur.trim() && !focus.name.toLowerCase().includes(cur.trim().toLowerCase()) ? "" : cur));
  }, [focus?.n]);

  useEffect(() => {
    if (!focus || scrolled.current === focus.n || !list?.some((s) => s.name === focus.name)) return;
    scrolled.current = focus.n;
    bodyRef.current?.querySelector(`[data-name="${CSS.escape(focus.name)}"]`)?.scrollIntoView({ block: "nearest" });
  }, [focus?.n, list, view]);

  useEffect(
    () =>
      actions.onChanged((tg) => {
        if (tg.conn.id === conn.id && tg.database === database && tg.schema === schema) load();
      }),
    [conn.id, database, schema],
  );

  const changeView = (v: "list" | "detail") => {
    setView(v);
    localStorage.setItem(VIEW_KEY, v);
  };

  const columns = useMemo(() => COLUMNS.filter((c) => list?.some((s) => hasValue(s[c.key]))), [list]);
  const rows = useMemo(() => {
    const qn = q.trim().toLowerCase();
    const hit = (list ?? []).filter((s) => !qn || s.name.toLowerCase().includes(qn) || s.comment.toLowerCase().includes(qn));
    const key = sort.key;
    const cmp = (a: TableStat, b: TableStat) => {
      const x = a[key];
      const y = b[key];
      if (!hasValue(x) || !hasValue(y)) return hasValue(x) ? -1 : hasValue(y) ? 1 : 0;
      return typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
    };
    return [...hit].sort((a, b) => (sort.desc ? -cmp(a, b) : cmp(a, b)) || a.name.localeCompare(b.name));
  }, [list, q, sort]);

  const open = (s: TableStat) => onOpenTable(conn, database, schema, s.name);
  /** 选中了表或视图时预填查询它的语句。 */
  const newQuery = () => {
    const hit = list?.find((s) => s.name === selected);
    onNewQuery(conn, database, hit ? selectSql(conn.kind, database, schema, hit.name) : undefined);
  };
  const select = (s: TableStat | null) => {
    setSelected(s?.name ?? null);
    onFocus(
      s
        ? { type: "object", connId: conn.id, database, schema, obj: { kind: s.kind ?? "table", name: s.name } }
        : { type: "database", connId: conn.id, database, schema },
    );
  };
  const itemMenu = (s: TableStat, e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    select(s);
    setMenu({ at: { x: e.clientX, y: e.clientY }, items: actions.objectMenu(target, { kind: s.kind ?? "table", name: s.name }, () => open(s)) });
  };
  const blankMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    setMenu({
      at: { x: e.clientX, y: e.clientY },
      items: [
        { label: t("query.new"), icon: <FileCode2 size={14} />, onClick: () => onNewQuery(conn, database) },
        ...actions.newMenu(target),
        { label: t("common.refresh"), icon: <RefreshCw size={14} />, onClick: load },
      ],
    });
  };

  const sortBy = (key: "name" | Col) => setSort((s) => ({ key, desc: s.key === key ? !s.desc : false }));
  const header = (key: "name" | Col, label: string, numeric?: boolean) => (
    <th key={key} className={cx("sticky top-0 z-10 border-b border-line bg-surface px-3 py-1.5 font-medium whitespace-nowrap text-muted", numeric ? "text-right" : "text-left")}>
      <button className={cx("inline-flex items-center gap-1 hover:text-ink", numeric && "flex-row-reverse")} onClick={() => sortBy(key)}>
        {label}
        {sort.key === key && (sort.desc ? <ArrowDown size={12} /> : <ArrowUp size={12} />)}
      </button>
    </th>
  );

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <div className="w-64 min-w-0">
          <Input className="h-7.5" placeholder={t("objects.search")} value={q} onChange={(e) => setQ(e.target.value)} suffix={<Search size={13} className="mr-1.5 text-muted" />} />
        </div>
        <span className="text-xs text-muted tabular-nums">{list && t("objects.count", { count: rows.length })}</span>
        <div className="flex-1" />
        <IconButton label={t("obj.newTable")} size="sm" disabled={!!conn.readOnly} onClick={() => actions.openDesign(target, "")}>
          <Grid2x2Plus size={15} />
        </IconButton>
        <Button size="sm" variant="ghost" className="px-2 text-muted hover:text-ink" icon={<FileCode2 size={15} />} onClick={newQuery}>
          {t("query.new")}
        </Button>
        <IconButton label={t("common.refresh")} size="sm" onClick={load} disabled={loading}>
          <RefreshCw size={14} className={loading ? "animate-spin" : undefined} />
        </IconButton>
        <Segmented
          className="h-7.5"
          value={view}
          onChange={changeView}
          options={[
            { value: "list", label: <LayoutGrid size={14} />, title: t("objects.listView") },
            { value: "detail", label: <List size={14} />, title: t("objects.detailView") },
          ]}
        />
      </div>

      <div ref={bodyRef} className="min-h-0 flex-1 overflow-auto" onContextMenu={blankMenu} onMouseDown={(e) => e.target === e.currentTarget && select(null)}>
        {error ? (
          <div className="px-4 py-6 text-sm text-red-600 dark:text-red-400">{error}</div>
        ) : !list ? (
          <div className="flex h-40 items-center justify-center gap-2 text-sm text-muted">
            <Loader2 size={14} className="animate-spin" />
            {t("common.loading")}
          </div>
        ) : rows.length === 0 ? (
          <Empty compact icon={<ObjectIcon kind="table" muted size={22} />} title={t(q.trim() ? "tree.noMatch" : "objects.empty")} />
        ) : view === "list" ? (
          <div className="grid grid-cols-[repeat(auto-fill,minmax(12rem,1fr))] gap-0.5 p-2">
            {rows.map((s) => (
              <div
                key={s.name}
                data-name={s.name}
                title={s.comment || undefined}
                onMouseDown={() => select(s)}
                onDoubleClick={() => open(s)}
                onContextMenu={(e) => itemMenu(s, e)}
                className={cx("flex h-7 items-center gap-1.5 rounded-md px-2 text-[13px] select-none", selected === s.name ? "bg-accent/10" : "hover:bg-subtle")}
              >
                <ObjectIcon kind={s.kind ?? "table"} />
                <span className="truncate">{s.name}</span>
              </div>
            ))}
          </div>
        ) : (
          <table className="w-full border-separate border-spacing-0 text-[13px]">
            <thead>
              <tr>
                {header("name", t("objects.col.name"))}
                {columns.map((c) => header(c.key, t(c.label), c.numeric))}
              </tr>
            </thead>
            <tbody>
              {rows.map((s) => (
                <tr
                  key={s.name}
                  data-name={s.name}
                  onMouseDown={() => select(s)}
                  onDoubleClick={() => open(s)}
                  onContextMenu={(e) => itemMenu(s, e)}
                  className={cx("scroll-mt-8 select-none", selected === s.name ? "bg-accent/10" : "hover:bg-subtle")}
                >
                  <td className="border-b border-line/60 px-3 py-1">
                    <span className="flex items-center gap-1.5">
                      <ObjectIcon kind={s.kind ?? "table"} />
                      <span className="truncate">{s.name}</span>
                    </span>
                  </td>
                  {columns.map((c) => {
                    const v = s[c.key];
                    return (
                      <td
                        key={c.key}
                        className={cx("max-w-80 truncate border-b border-line/60 px-3 py-1 whitespace-nowrap", c.numeric ? "text-right tabular-nums" : "text-muted")}
                        title={c.key === "comment" && v ? String(v) : undefined}
                      >
                        {hasValue(v) ? (typeof v === "number" && c.format ? c.format(v) : String(v)) : ""}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
    </div>
  );
}
