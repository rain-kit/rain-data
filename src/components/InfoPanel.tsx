import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Database, FolderTree, Info, Loader2, RefreshCw, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { dbApi, errorMessage } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { defaultPort, formatBytes, formatNumber, hostPort, KIND_LABEL, sshAddress } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { objId, objLabel, isPublicSynonym, isRelation, OBJECT_KINDS } from "../lib/objects";
import { awsRegionOf } from "../lib/search";
import { useConns, useSettings, useSshProfiles, useToast } from "../lib/store";
import type { ConnView, DatabaseInfo, ObjectKind, ObjRef, TableStat } from "../lib/types";
import ConnFlags from "./ConnFlags";
import KindIcon from "./KindIcon";
import { useObjectActions } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import { ResizeHandle, type SizeSpec, type StoredSize } from "./Resizer";
import { useSearchInfo, type SearchInfoTarget } from "./SearchInfo";
import { SqlViewer } from "./SqlEditor";
import { cx, Empty, IconButton, Segmented } from "./ui";

/** 信息面板显示的内容：连接，数据库（schema 不为空时是模式），或数据库里的一个对象。 */
export type InfoTarget =
  | { type: "conn"; connId: string }
  | { type: "database"; connId: string; database: string; schema: string }
  | { type: "object"; connId: string; database: string; schema: string; obj: ObjRef }
  | SearchInfoTarget;

export const INFO_WIDTH: SizeSpec = { key: "info.width", initial: 0.2, min: 0.12, max: 0.45 };
const TAB_KEY = "info.tab";

type Tab = "general" | "ddl";
type Loaded = { type: "database"; info: DatabaseInfo } | { type: "object"; stat: TableStat | null };
/** 读取结果带上所属的 target，切换后旧的结果不再显示。 */
type Result<T> = { key: string } & ({ value: T } | { error: string });

const empty = (v: unknown) => v === null || v === undefined || v === "";

type Item = [string, ReactNode];

/** 主界面右侧的信息面板：选中连接时显示连接信息，选中数据库时还显示字符集、大小、对象数量等，选中表时显示行数、大小、引擎等和 DDL。 */
export default function InfoPanel({
  size,
  target,
  onClose,
  onOpenQuery,
}: {
  /** 宽度（INFO_WIDTH），底部栏的行数和用时跟着对齐。 */
  size: StoredSize;
  target: InfoTarget | null;
  onClose: () => void;
  onOpenQuery?: (conn: ConnView, database: string, sql: string) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const actions = useObjectActions();
  const { conns } = useConns();
  const { profiles: sshProfiles } = useSshProfiles();
  const { settings } = useSettings();
  const [width, setWidth, commitWidth] = size;
  const [tab, setTab] = useState<Tab>(() => (localStorage.getItem(TAB_KEY) === "general" ? "general" : "ddl"));
  const [data, setData] = useState<Result<Loaded> | null>(null);
  const [ddl, setDdl] = useState<Result<string> | null>(null);
  const [version, setVersion] = useState(0);
  const [loading, setLoading] = useState(false);
  const [ddlLoading, setDdlLoading] = useState(false);

  const conn = target ? conns.find((c) => c.id === target.connId) : undefined;
  const open = !!target && db.states[target.connId]?.status === "open";
  /** 数据库和对象要从数据库读取；连接信息直接取自配置和连接状态。 */
  const usable = !!target && target.type !== "conn" && target.type !== "search" && !!conn && conn.caps.model === "sql" && open;
  const key = usable ? JSON.stringify(target) : "";
  const cur = data?.key === key ? data : null;
  const curDdl = ddl?.key === key ? ddl : null;
  const loaded = cur && "value" in cur ? cur.value : null;

  const reload = () => setVersion((v) => v + 1);
  const targetRef = useRef(target);
  targetRef.current = target;
  useEffect(
    () =>
      actions.onChanged((tg) => {
        const x = targetRef.current;
        if (x && x.type !== "search" && tg.conn.id === x.connId && (!tg.database || x.type === "conn" || tg.database === x.database)) reload();
      }),
    [],
  );

  useEffect(() => {
    if (!usable || !target || !conn) return;
    let stale = false;
    const done = (r: { value: Loaded } | { error: string }) => {
      if (stale) return;
      setData({ key, ...r });
      setLoading(false);
    };
    const fail = (e: unknown) => done({ error: errorMessage(e) });
    const { connId, database, schema } = target;
    setLoading(true);
    if (target.type === "database") {
      dbApi.databaseInfo(connId, database, schema).then((info) => done({ value: { type: "database", info } }), fail);
      // 对象数量取对象树里的缓存，还没读取过时在后台读取。
      if (!conn.caps.schemas || schema) db.loadObjects(connId, database, schema, false, true);
    } else if (isRelation(target.obj.kind)) {
      dbApi.tableStat(connId, database, schema, target.obj.name).then((stat) => done({ value: { type: "object", stat } }), fail);
    } else {
      done({ value: { type: "object", stat: null } });
    }
    return () => {
      stale = true;
    };
  }, [key, version]);

  // 从标签打开的表不知道是表还是视图，等统计信息读出类型后再读取 DDL。
  const ddlKind: ObjectKind | null =
    target?.type !== "object"
      ? null
      : !isRelation(target.obj.kind)
        ? target.obj.kind
        : cur
          ? loaded?.type === "object"
            ? (loaded.stat?.kind ?? target.obj.kind)
            : target.obj.kind
          : null;
  useEffect(() => {
    if (!usable || tab !== "ddl" || target?.type !== "object" || !ddlKind) {
      setDdlLoading(false);
      return;
    }
    let stale = false;
    setDdlLoading(true);
    dbApi.ddl(target.connId, target.database, target.schema, { ...target.obj, kind: ddlKind }).then(
      (sql) => {
        if (stale) return;
        setDdl({ key, value: sql });
        setDdlLoading(false);
      },
      (e) => {
        if (stale) return;
        setDdl({ key, error: errorMessage(e) });
        setDdlLoading(false);
      },
    );
    return () => {
      stale = true;
    };
  }, [key, version, tab, ddlKind]);

  const changeTab = (v: Tab) => {
    setTab(v);
    localStorage.setItem(TAB_KEY, v);
  };

  const isObject = usable && target?.type === "object";
  const sql = curDdl && "value" in curDdl ? curDdl.value : null;
  const refreshing = loading || (isObject && tab === "ddl" && ddlLoading);

  const spinner = (
    <div className="flex h-24 items-center justify-center gap-2 text-sm text-muted">
      <Loader2 size={14} className="animate-spin" />
      {t("common.loading")}
    </div>
  );
  const errorText = (msg: string) => <div className="px-4 py-3 text-[13px] break-words text-red-600 dark:text-red-400">{msg}</div>;

  const list = (items: Item[]) => (
    <dl className="space-y-3 text-[13px]">
      {items
        .filter(([, v]) => !empty(v))
        .map(([label, value]) => (
          <div key={label}>
            <dt className="text-xs text-muted">{label}</dt>
            <dd className="mt-0.5 break-words whitespace-pre-wrap select-text">{value}</dd>
          </div>
        ))}
    </dl>
  );
  /** 带标题的一组属性，全部为空时不显示。 */
  const section = (title: string, items: Item[]) =>
    items.some(([, v]) => !empty(v)) && (
      <section className="px-4 pb-4">
        <div className="mb-2.5 flex items-center gap-2 text-[11px] font-semibold tracking-wide text-muted uppercase">
          {title}
          <span className="h-px flex-1 bg-line" />
        </div>
        {list(items)}
      </section>
    );

  /** 连接的配置和状态，参考 Navicat 选中连接时的信息。 */
  const connItems = (c: ConnView, withName: boolean): Item[] => {
    const state = db.states[c.id];
    const server = state?.status === "open" ? state.info : undefined;
    const status = state?.status ?? "closed";
    const kv = c.kind === "redis" ? c.kv : undefined;
    const deploy = c.kind === "redis" ? (server?.kv?.mode ?? (kv?.cluster?.enabled ? "cluster" : kv?.sentinel?.master ? "sentinel" : "standalone")) : null;
    const ssh = c.sshId ? sshProfiles.find((p) => p.id === c.sshId) : undefined;
    const sshAddr = ssh && sshAddress(ssh.server);
    const proxy = c.proxyMode && c.proxyMode !== "none" ? c.proxyMode : null;
    return [
      [t("info.connName"), withName ? c.name : ""],
      [
        t("info.status"),
        <span className="inline-flex items-center gap-1.5">
          <span className={cx("size-2 rounded-full", status === "open" ? "bg-emerald-500" : status === "opening" ? "bg-amber-500" : "bg-zinc-400")} />
          {t(`info.status.${status}`)}
        </span>,
      ],
      [t("info.type"), KIND_LABEL[c.kind]],
      [t("info.serverVersion"), server?.serverVersion],
      [t("info.deploy"), deploy && t(`kv.mode.${deploy}`)],
      [t("info.file"), c.kind === "sqlite" ? c.file : ""],
      [t("editor.host"), c.kind === "sqlite" ? "" : c.host],
      // 有实例名、没有端口时由 SQL Server Browser 查询。
      [t("editor.port"), c.kind === "sqlite" || (c.mssql?.instance && !c.port) ? "" : String(c.port || defaultPort(c))],
      [t("editor.mssql.instance"), c.mssql?.instance],
      [t("editor.mssql.auth"), c.mssql && c.mssql.auth !== "sql" ? t(`editor.mssql.auth.${c.mssql.auth}`) : ""],
      [t(c.oracle?.sid ? "editor.oracle.sid" : "editor.oracle.service"), c.oracle?.service],
      [t("ssl.oracle.wallet"), c.oracle?.walletDir],
      [t("editor.oracle.role"), c.oracle && c.oracle.role !== "default" ? c.oracle.role.toUpperCase() : ""],
      [t("search.editor.path"), c.search?.path || c.clickhouse?.path],
      [t("search.editor.auth"), c.search && t(`search.auth.${c.search.auth}`)],
      [t("editor.user"), !c.search || c.search.auth === "basic" ? c.user : ""],
      ["Access Key ID", c.search?.auth === "aws" ? c.user : ""],
      [t("search.aws.region"), c.search?.auth === "aws" ? c.search.aws?.region || awsRegionOf(c.host ?? "") : ""],
      [t("editor.sentinelMaster"), kv?.sentinel?.master],
      [t("info.ssh"), ssh && `${ssh.name === sshAddr ? sshAddr : `${ssh.name} · ${sshAddr}`}${ssh.jumps?.length ? t("info.viaJumps", { n: ssh.jumps.length }) : ""}`],
      [t("info.ssl"), c.ssl && c.ssl.mode !== "disable" ? t(`ssl.mode.${c.ssl.mode}`) : ""],
      [
        t("info.proxy"),
        proxy &&
          `${t(`proxy.mode.${proxy}`)}${proxy === "custom" && c.proxy?.host ? ` · ${c.proxy.kind.toUpperCase()} ${hostPort(c.proxy.host, c.proxy.port)}` : ""}`,
      ],
      [t("editor.charset"), c.charset],
      [t("editor.timeZone"), c.timeZone],
      [t("editor.group"), c.group],
      [
        t("info.flags"),
        (c.production || c.readOnly) && (
          <span className="flex flex-wrap gap-1.5">
            <ConnFlags conn={c} />
          </span>
        ),
      ],
      [t("editor.note"), c.note],
    ];
  };

  const copyText = (text: string) => writeText(text).then(() => toast.success(t("common.copied")), toast.error);
  /** 标题区：图标、名称（后面跟复制按钮）和类型。 */
  const titleBlock = (icon: ReactNode, name: string, copyValue: string, kindLabel: string) => (
    <div className="flex items-center gap-2.5 px-4 pt-4 pb-3">
      <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-subtle">{icon}</div>
      <div className="min-w-0">
        <div className="flex min-w-0 items-center gap-0.5">
          <span className="truncate font-semibold select-text" title={name}>
            {name}
          </span>
          <IconButton label={t("table.copyName")} size="sm" className="size-6 shrink-0" onClick={() => copyText(copyValue)}>
            <Copy size={13} />
          </IconButton>
        </div>
        <div className="text-xs text-muted first-letter:uppercase">{kindLabel}</div>
      </div>
    </div>
  );

  const search = useSearchInfo(target?.type === "search" ? target : null, { spinner, errorText, list, titleBlock });

  const body = (): ReactNode => {
    if (!target || !conn) return <Empty compact icon={<Info size={22} />} title={t("info.empty")} />;
    if (search) return search.body ?? <Empty compact icon={<Info size={22} />} title={t("info.empty")} />;
    if (target.type === "conn")
      return (
        <>
          {titleBlock(<KindIcon kind={conn.kind} size={18} />, conn.name, conn.name, t("info.conn"))}
          <div className="px-4 pb-4">{list(connItems(conn, false))}</div>
        </>
      );
    if (!usable) return <Empty compact icon={<Info size={22} />} title={t("info.empty")} />;
    const { database, schema } = target;
    let icon: ReactNode;
    let name: string;
    let copyValue: string;
    let kindLabel: string;
    if (target.type === "database") {
      icon = schema || conn.caps.databasesAreSchemas ? <FolderTree size={18} className="text-muted" /> : conn.caps.databases ? <Database size={18} className="text-amber-600 dark:text-amber-400" /> : <KindIcon kind={conn.kind} size={18} />;
      name = copyValue = schema || (conn.caps.databases ? database : conn.name);
      kindLabel = t(schema || conn.caps.databasesAreSchemas ? "info.kind.schema" : "info.kind.database");
    } else {
      const kind = ddlKind ?? target.obj.kind;
      icon = <ObjectIcon kind={kind} size={18} />;
      name = objLabel(target.obj);
      copyValue = target.obj.name;
      kindLabel = t(`obj.kind.${kind}`);
    }
    const header = titleBlock(icon, name, copyValue, kindLabel);

    if (isObject && tab === "ddl")
      return (
        <>
          <div className="shrink-0 border-b border-line">{header}</div>
          <div className="flex min-h-0 flex-1 flex-col bg-surface">
            {!curDdl ? (
              spinner
            ) : "error" in curDdl ? (
              errorText(curDdl.error)
            ) : (
              <SqlViewer
                compact
                kind={conn.kind}
                value={curDdl.value}
                fontSize={Math.max(11, (settings?.editor.fontSize ?? 13) - 1)}
                className="min-h-0 flex-1"
                onOpenQuery={onOpenQuery ? () => onOpenQuery(conn, target.database, curDdl.value) : undefined}
              />
            )}
          </div>
        </>
      );

    const withHeader = (node: ReactNode) => (
      <>
        {header}
        {node}
      </>
    );
    if (!cur) return withHeader(spinner);
    if ("error" in cur) return withHeader(errorText(cur.error));

    const where: Item[] = [
      [t(conn.caps.databasesAreSchemas ? "info.schema" : "info.database"), conn.caps.databases ? database : ""],
      [t("info.schema"), schema],
    ];
    let items: Item[];
    if (cur.value.type === "database") {
      const info = cur.value.info;
      const objects = !conn.caps.schemas || schema ? db.objects[cacheKey(conn.id, database, schema)] : undefined;
      const schemas = conn.caps.schemas && !schema ? db.schemas[cacheKey(conn.id, database)] : undefined;
      const dbItems: Item[] = [
        ...(schema ? [[t("info.database"), database] as Item] : []),
        [t("info.charset"), info.charset],
        [t("objects.col.collation"), info.collation],
        [t("objects.col.owner"), info.owner],
        [t("info.size"), info.size === null ? "" : formatBytes(info.size)],
        [t("info.schemas"), schemas ? formatNumber(schemas.length) : ""],
        ...OBJECT_KINDS.map((k): Item => {
          const n = objects?.filter((o) => o.kind === k).length;
          return [t(`tree.kind.${k}`), n || (k === "table" && objects) ? formatNumber(n ?? 0) : ""];
        }),
        // SQLite 的文件已经在连接信息里。
        [t("info.file"), conn.kind === "sqlite" && info.file === conn.file ? "" : info.file],
        [t("objects.col.comment"), info.comment],
      ];
      return (
        <>
          {header}
          {section(t("info.conn"), connItems(conn, true))}
          {section(t(schema || conn.caps.databasesAreSchemas ? "info.kind.schema" : "info.kind.database"), dbItems)}
        </>
      );
    } else if (target.type === "object" && isRelation(target.obj.kind)) {
      const s = cur.value.stat;
      if (!s) return withHeader(errorText(t("info.notFound")));
      const num = (v: number | null, f: (n: number) => string) => (v === null ? "" : f(v));
      items = [
        ...where,
        [t("objects.col.rows"), s.noStats ? t("info.noStats") : num(s.rows, formatNumber)],
        [t("objects.col.dataSize"), num(s.dataSize, formatBytes)],
        [t("objects.col.indexSize"), num(s.indexSize, formatBytes)],
        [t("objects.col.engine"), s.engine],
        [t("objects.col.collation"), s.collation],
        [t("objects.col.autoIncrement"), num(s.autoIncrement, formatNumber)],
        [t("objects.col.created"), s.created],
        [t("objects.col.updated"), s.updated],
        [t("objects.col.owner"), s.owner],
        [t("objects.col.comment"), s.comment],
      ];
    } else if (target.type === "object") {
      const id = objId(target.obj);
      const o = db.objects[cacheKey(conn.id, database, schema)]?.find((x) => objId(x) === id);
      const synonym = target.obj.kind === "synonym";
      items = [
        ...where,
        [t(synonym ? "info.pointsTo" : "info.table"), target.obj.table],
        [t("info.args"), synonym ? "" : target.obj.args],
        [t("info.status"), [o?.disabled && t("obj.disabled"), o?.invalid && t("obj.invalid"), isPublicSynonym(target.obj) && t("synonym.public")].filter(Boolean).join("\n")],
        [t("objects.col.comment"), o?.comment],
      ];
    } else items = [];

    return (
      <>
        {header}
        <div className="px-4 pb-4">{list(items)}</div>
      </>
    );
  };

  return (
    <aside className="relative flex min-w-0 shrink-0 flex-col border-l border-line bg-surface/60" style={{ width: `${width * 100}%` }}>
      <ResizeHandle spec={INFO_WIDTH} side="left" size={width} onChange={setWidth} onCommit={commitWidth} />
      <div className="flex h-9 shrink-0 items-center gap-0.5 border-b border-line pr-1.5 pl-2">
        {search ? (
          search.tabs
        ) : isObject ? (
          <Segmented
            className="h-7"
            value={tab}
            onChange={changeTab}
            options={[
              { value: "ddl", label: "DDL" },
              { value: "general", label: t("info.general") },
            ]}
          />
        ) : (
          <span className="px-1.5 text-xs font-semibold tracking-wide text-muted">{t("info.title")}</span>
        )}
        <div className="flex-1" />
        {isObject && tab === "ddl" && (
          <IconButton label={t("obj.copyDdl")} size="sm" disabled={sql === null} onClick={() => sql !== null && copyText(sql)}>
            <Copy size={14} />
          </IconButton>
        )}
        {usable && (
          <IconButton label={t("common.refresh")} size="sm" disabled={refreshing} onClick={reload}>
            <RefreshCw size={14} className={refreshing ? "animate-spin" : undefined} />
          </IconButton>
        )}
        {search?.open && (
          <IconButton label={t("common.refresh")} size="sm" disabled={search.refreshing} onClick={search.refresh}>
            <RefreshCw size={14} className={search.refreshing ? "animate-spin" : undefined} />
          </IconButton>
        )}
        <IconButton label={t("info.hide")} size="sm" onClick={onClose}>
          <X size={15} />
        </IconButton>
      </div>
      <div className={cx("min-h-0 flex-1", isObject && tab === "ddl" ? "flex flex-col overflow-hidden" : "overflow-y-auto")}>{body()}</div>
    </aside>
  );
}
