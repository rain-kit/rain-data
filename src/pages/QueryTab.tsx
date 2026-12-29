import {
  AlertTriangle,
  Check,
  CheckCircle2,
  CircleDot,
  CircleSlash,
  CircleX,
  Download,
  History as HistoryIcon,
  ListTree,
  Loader2,
  Play,
  Save,
  Square,
  TextSelect,
  Undo2,
  WandSparkles,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import HistoryDialog from "../components/HistoryDialog";
import PlanView from "../components/PlanView";
import EditableResult from "../components/EditableResult";
import { ResizeHandle, useStoredSize, type SizeSpec } from "../components/Resizer";
import SqlEditor, { type LintItem, type SqlEditorHandle } from "../components/SqlEditor";
import ConnFlags from "../components/ConnFlags";
import { useConnOptions, useDbOptions } from "../components/ConnOptions";
import ExportDialog from "../components/ExportDialog";
import SavedQueryDialog, { type SavedQueryTask } from "../components/SavedQueryDialog";
import BulkRunDialog, { BULK_MIN } from "../components/BulkRunDialog";
import { Button, Confirm, cx, Select, Switch } from "../components/ui";
import { dbApi, ErrorCode, errorCode, errorMessage, tabApi } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { formatBytes, formatDuration, formatNumber, quoteIdent, upperNames } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, useKeymap, withHotkey } from "../lib/keys";
import { isRelation } from "../lib/objects";
import type { RunStatus } from "../lib/runStatus";
import { savedQueries, type SavedRef } from "../lib/savedQueries";
import { isCancelled, useTabSession } from "../lib/session";
import { formatScript } from "../lib/sqlFormat";
import { useConns, useSettings, useToast } from "../lib/store";
import type { ApiErrorBody, BulkOpts, Cell, Column, ConnView, Danger, DbKind, Plan, QueryEvent, ReadProgress, Relation } from "../lib/types";

const RESULTS: SizeSpec = { key: "query.results", initial: 0.45, min: 0.15, max: 0.85 };

/** 一条语句的执行结果。 */
interface StmtResult {
  index: number;
  start: number;
  end: number;
  sql: string;
  /** 是这条语句的第几个结果集，从 0 开始。 */
  part?: number;
  columns: Column[] | null;
  /** 列来自的表在语句里出现了不止一次，结果不能编辑。 */
  repeated?: boolean;
  rows: Cell[][];
  affected: number | null;
  rowCount: number;
  truncated: boolean;
  elapsedMs: number | null;
  error: ApiErrorBody | null;
  /** 执行到一半被取消。 */
  cancelled?: boolean;
  /** 执行时的数据库。 */
  database?: string;
  /** 语句前面注释的最后一行，用作结果标签的名称。 */
  name?: string;
  /** 执行时数据库输出的文字，按顺序。 */
  messages?: string[];
  /** 服务器读取了多少数据，执行中不断更新。 */
  read?: ReadProgress;
}

interface Summary {
  elapsedMs: number;
  cancelled: boolean;
}

/** 批量执行：选项，以及执行前从拆分结果得到的语句总数、有没有 DDL 和改变表名查找范围的语句。 */
interface BulkRun {
  opts: BulkOpts;
  total: number;
  ddl: boolean;
  scope: boolean;
}

/** 写入语句很多、等用户选择执行方式的 SQL。 */
interface BulkAsk extends Omit<BulkRun, "opts"> {
  sql: string;
  base: number;
  dml: number;
}

/** 批量执行的进度，结束后带上汇总。 */
interface BulkState {
  done: number;
  total: number;
  errors: number;
  /** 提交或回滚失败不属于脚本里的任何一条语句。 */
  txError?: ApiErrorBody;
  summary: { statements: number; affected: number; committed: boolean; rolledBack: boolean } | null;
}

interface Props {
  conn: ConnView;
  database: string;
  initialSql?: string;
  /** 从最近的文件打开时的 SQL 文件，只用来读取，保存时另存为查询。 */
  path?: string;
  /** 打开或保存过的查询，和 path 最多有一个。 */
  saved?: SavedRef;
  /** 另存为查询时建议的名称。 */
  name: string;
  active: boolean;
  onBusy: (busy: boolean) => void;
  /** 恢复上次的标签时，文件有未保存的修改。 */
  initialDirty?: boolean;
  /** 文件有未保存的修改。 */
  onDirty: (dirty: boolean) => void;
  /** 编辑器内容变化，用于下次启动时恢复。 */
  onDraft?: (sql: string) => void;
  /** 保存成了新的查询。 */
  onSaved: (saved: SavedRef) => void;
  /** 打开后立即执行全部内容，如执行函数、存储过程。 */
  autoRun?: boolean;
  /** 打开表数据标签并按 filter 过滤（结果里的外键跳转）。 */
  onOpenTable?: (database: string, schema: string, table: string, filter: string) => void;
  /** 在工具栏换了连接，database 是新连接的默认数据库。 */
  onConn: (connId: string, database: string) => void;
  /** 当前数据库变化，用于标签提示和下次启动时恢复。 */
  onDatabase: (database: string) => void;
  /** 最近一次执行的语句、行数和用时，显示在底部栏。 */
  onStatus?: (status: RunStatus | null) => void;
}

/** 一次执行的语句超过这么多条时，底部栏显示进度和条数。 */
const PROGRESS_MIN = 10;

/** 去掉引号；Oracle 和达梦里没加引号的名称按大写查找。 */
const unquote = (name: string, kind: DbKind) => {
  const s = name.trim();
  if (kind === "mssql" && s.startsWith("[")) return s.slice(1).replace(/\]$/, "").replaceAll("]]", "]");
  return upperNames(kind) && !s.startsWith('"') ? s.toUpperCase() : s.replace(/^[`"[]|[`"\]]$/g, "");
};

/** 语句里引用的表（FROM、JOIN、UPDATE、INTO 后面）：[库名或模式名前缀, 表名]，去掉引号，没有前缀时前缀为空。 */
function tableRefs(sql: string, kind: DbKind): [string, string][] {
  const out = new Map<string, [string, string]>();
  const re = /\b(?:from|join|update|into)\s+(?:([`"[]?[\w$#]+[`"\]]?)\s*\.\s*)?([`"[]?[\w$#]+[`"\]]?)/gi;
  for (const m of sql.matchAll(re)) {
    const ref: [string, string] = [m[1] ? unquote(m[1], kind) : "", unquote(m[2], kind)];
    out.set(ref.join("\u0000"), ref);
  }
  return [...out.values()];
}

/** 语句里引用的表名，去掉引号和库名前缀。 */
const referencedTables = (sql: string, kind: DbKind) => [...new Set(tableRefs(sql, kind).map((r) => r[1]))];

/** 带库名或模式名前缀的表。 */
const prefixedTables = (sql: string, kind: DbKind) => tableRefs(sql, kind).filter((r) => r[0]);

/** 预览用：去掉多余空白，最多 120 个字符。 */
const preview = (sql: string) => {
  const s = sql.replace(/\s+/g, " ").trim();
  return s.length > 120 ? s.slice(0, 120) + "…" : s;
};

/** 去掉开头的注释。 */
const stripLeading = (sql: string) => sql.replace(/^(\s*(--[^\n]*(\n|$)|#[^\n]*(\n|$)|\/\*[\s\S]*?\*\/))*/, "");

/** 紧挨在语句前面、独占一行的注释的最后一行，没有时为空；拆分语句时开头的注释不算在语句里，所以从语句起点往前找。 */
function commentName(doc: string, start: number, kind: DbKind): string {
  const head = doc.slice(0, start).trimEnd();
  const line = head.slice(head.lastIndexOf("\n") + 1).trim();
  if (line.startsWith("--")) return line.slice(2).trim();
  if ((kind === "mysql" || kind === "clickhouse") && line.startsWith("#")) return line.slice(1).trim();
  if (!head.endsWith("*/")) return "";
  const open = head.lastIndexOf("/*");
  if (open < 0 || head.slice(head.lastIndexOf("\n", open) + 1, open).trim()) return "";
  const lines = head
    .slice(open + 2, -2)
    .split("\n")
    .map((l) => l.trim().replace(/^\*+\s*/, ""))
    .filter(Boolean);
  return lines[lines.length - 1] ?? "";
}

/** 会改变对象树的语句。 */
const isDdl = (sql: string) => /^\s*(create|drop|alter|rename)\b/i.test(stripLeading(sql));

/** 会改变不带前缀的表名查找范围的语句：之后语法检查不再判断这类表是否存在。 */
const changesScope = (sql: string) =>
  /^\s*(set\s+(session\s+|local\s+)?(search_path|schema)\b|attach\b|detach\b|create\s+(global\s+|local\s+)?temp(orary)?\s+(table|view)\b)/i.test(
    stripLeading(sql),
  );

/** 出错位置标到所在的单词结尾。 */
function wordEnd(doc: string, from: number) {
  let to = from;
  while (to < doc.length && /[\w$.`"]/.test(doc[to])) to++;
  return Math.max(to, from + 1);
}

/** 查询标签：SQL 编辑器、执行、多个结果集。 */
export default function QueryTab({
  conn,
  database: initialDatabase,
  initialSql,
  initialDirty,
  path,
  saved,
  name,
  active,
  onBusy,
  onDirty,
  onDraft,
  onSaved,
  autoRun,
  onOpenTable,
  onConn,
  onDatabase,
  onStatus,
}: Props) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const { settings } = useSettings();
  const { conns } = useConns();
  const db = useDb();
  const session = useTabSession(conn.id, initialDatabase);
  const editor = useRef<SqlEditorHandle>(null);
  const doc = useRef(initialSql ?? "");
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  /** 编辑器里有选中的内容：工具栏的执行按钮只执行选中部分。 */
  const [selected, setSelected] = useState(false);
  const [results, setResults] = useState<StmtResult[]>([]);
  const [summary, setSummary] = useState<Summary | null>(null);
  const [view, setView] = useState<"messages" | "plan" | number>("messages");
  const [plan, setPlan] = useState<Plan | null>(null);
  const [confirm, setConfirm] = useState<{ sql: string; base: number; writes: number; dangers: Danger[]; commits: boolean; bulk: BulkAsk | null } | null>(null);
  const [bulkAsk, setBulkAsk] = useState<BulkAsk | null>(null);
  const bulkLive = useRef<BulkState | null>(null);
  const [bulk, setBulk] = useState<BulkState | null>(null);
  const [height, setHeight, commitHeight] = useStoredSize(RESULTS);
  const live = useRef<StmtResult[]>([]);
  const frame = useRef(0);
  const acks = useRef(0);
  const sid = useRef<string | null>(null);
  /** 这次执行的语句总数。 */
  const stmtTotal = useRef(0);

  const info = db.states[conn.id]?.info;
  const databases = info?.databases ?? [];
  const database = session.database;

  useEffect(() => {
    onBusy(running);
  }, [running]);

  useEffect(() => {
    db.open(conn.id);
  }, [conn.id]);

  useEffect(() => {
    if (database) onDatabase(database);
  }, [database]);

  // 补全用的表名：当前数据库（PostgreSQL 是 public 模式）下的表和视图。
  const schema = conn.caps.schemas ? "public" : "";
  const objectsDb = conn.caps.databases ? database : "main";
  const objKey = cacheKey(conn.id, objectsDb, schema);
  useEffect(() => {
    if (info && objectsDb) db.loadObjects(conn.id, objectsDb, schema, false, true);
  }, [!!info, objKey]);
  const allObjects = db.objects[objKey];
  const objects = useMemo(() => allObjects?.filter((o) => isRelation(o.kind)), [allObjects]);

  // 列名补全：语句里引用到的表才去取列，结果按表名缓存。
  const [columns, setColumns] = useState<Record<string, string[]>>({});
  const [referenced, setReferenced] = useState<string[]>([]);
  // 带前缀的其他库（PostgreSQL 是其他模式）的表的列，补全和语法检查用，键是 cacheKey(库或模式, 表名)。
  const [prefixed, setPrefixed] = useState<[string, string][]>([]);
  const [otherColumns, setOtherColumns] = useState<Record<string, [string, string, string[]]>>({});
  const fetching = useRef(new Set<string>());
  // 对象列表重新读取后（如执行了 ALTER TABLE）列也重新取。
  useEffect(() => {
    setColumns({});
    setOtherColumns({});
    fetching.current.clear();
  }, [objKey, allObjects]);
  useEffect(() => {
    if (!objects) return;
    const known = new Map(objects.map((o) => [o.name.toLowerCase(), o.name]));
    for (const r of referenced) {
      const table = known.get(r.toLowerCase());
      if (!table || columns[table] || fetching.current.has(table)) continue;
      fetching.current.add(table);
      dbApi
        .columns(conn.id, objectsDb, schema, table)
        .then((cols) => setColumns((c) => ({ ...c, [table]: cols.map((x) => x.name) })))
        .catch(() => fetching.current.delete(table));
    }
  }, [referenced, objects, columns]);

  // 同一连接下的库（PostgreSQL 是当前库的模式），home 是不带前缀的表所在的那个。
  const home = schema || objectsDb;
  const scopes = conn.caps.schemas ? db.schemas[cacheKey(conn.id, database)] : conn.caps.databases ? databases : undefined;
  useEffect(() => {
    if (info && conn.caps.schemas && database) db.loadSchemas(conn.id, database);
  }, [!!info, database]);
  useEffect(() => {
    if (!info || !scopes) return;
    const find = <T,>(list: T[], name: string, key: (x: T) => string) =>
      list.find((x) => key(x) === name) ?? list.find((x) => key(x).toLowerCase() === name.toLowerCase());
    for (const [prefix, name] of prefixed) {
      const scope = find(scopes, prefix, (s) => s);
      if (!scope || scope === home) continue;
      const [dbName, sc] = conn.caps.schemas ? [database, scope] : [scope, ""];
      const list = db.objects[cacheKey(conn.id, dbName, sc)];
      if (!list) {
        db.loadObjects(conn.id, dbName, sc, false, true);
        continue;
      }
      const table = find(list.filter((o) => isRelation(o.kind)), name, (o) => o.name)?.name;
      const key = table && cacheKey(scope, table);
      if (!table || !key || otherColumns[key] || fetching.current.has(key)) continue;
      fetching.current.add(key);
      dbApi
        .columns(conn.id, dbName, sc, table)
        .then((cols) => setOtherColumns((c) => ({ ...c, [key]: [scope, table, cols.map((x) => x.name)] })))
        .catch(() => fetching.current.delete(key));
    }
  }, [prefixed, scopes, db.objects, otherColumns]);

  // 补全用的同一连接下全部库（PostgreSQL 是当前库的全部模式）的表，对象列表重新读取后（如执行了 DDL）也重新读取。
  const [relations, setRelations] = useState<Relation[]>([]);
  useEffect(() => {
    if (!info) return;
    let stale = false;
    const dbs = conn.caps.schemas ? (database ? [database] : []) : databases;
    dbApi
      .relations(conn.id, dbs)
      .then((list) => !stale && setRelations(list.filter((r) => !conn.caps.schemas || r.database === database)))
      .catch(() => {});
    return () => {
      stale = true;
    };
  }, [info, conn.id, database, allObjects]);

  // 补全：库或模式 → 表 → 列，当前库或模式的表不带前缀也能补全。名称里的点要转义，否则会被当成层级。
  const tables = useMemo(() => {
    const esc = (name: string) => name.replace(/\./g, "\\.");
    const ns: Record<string, Record<string, string[]>> = {};
    for (const s of scopes ?? []) ns[esc(s)] ??= {};
    for (const r of relations) {
      const scope = conn.caps.schemas ? r.schema : r.database;
      const cols = scope === home ? columns[r.name] : otherColumns[cacheKey(scope, r.name)]?.[2];
      (ns[esc(scope)] ??= {})[esc(r.name)] = cols ?? [];
    }
    if (home) {
      const own = (ns[esc(home)] ??= {});
      for (const o of objects ?? []) own[esc(o.name)] = columns[o.name] ?? [];
    }
    return ns;
  }, [scopes, relations, objects, columns, otherColumns, home]);
  const defaultSchema = home || undefined;
  // 只引用了一张表时，不带表名前缀也能补全它的列。
  const defaultTable = useMemo(() => {
    const hits = referenced.filter((r) => columns[r] || objects?.some((o) => o.name === r));
    return hits.length === 1 ? (objects?.find((o) => o.name.toLowerCase() === hits[0].toLowerCase())?.name ?? undefined) : undefined;
  }, [referenced, columns, objects]);

  // 实时语法检查：连接后读一次服务器信息缓存在后端，之后只在本地检查。
  const lintMode = settings?.editor.lint ?? "full";
  const [lintVer, setLintVer] = useState(0);
  const [loose, setLoose] = useState(false);
  useEffect(() => {
    if (!info || lintMode === "off") return;
    let stale = false;
    dbApi
      .lintRefresh(conn.id, database)
      .catch(() => {})
      .finally(() => !stale && setLintVer((n) => n + 1));
    return () => {
      stale = true;
    };
  }, [!!info, conn.id, database, allObjects, lintMode]);
  const lint = (sql: string): Promise<LintItem[]> =>
    dbApi
      .lint({
        kind: conn.kind,
        sql,
        connId: info ? conn.id : undefined,
        database,
        mode: lintMode === "syntax" ? "syntax" : "full",
        columns,
        columnsSchema: home,
        otherColumns: Object.values(otherColumns),
        loose,
      })
      .then((list) => list.map((d) => ({ from: d.from, to: d.to, severity: d.severity, message: tm(d.message), cause: d.cause })));
  const lintKey = `${lintMode}|${database}|${lintVer}|${loose}|${Object.keys(columns).length}|${Object.keys(otherColumns).length}`;

  const [manualOn, setManual] = useState(false);
  const manual = manualOn && conn.caps.transactions;
  const [inTx, setInTx] = useState(false);
  // 事务只在原会话里有效，不能在新会话上重试写入、提交或回滚。
  const callQuery = useCallback(async <T,>(fn: (id: string) => Promise<T>) => {
    if (!inTx) return session.call(fn);
    const id = session.currentId();
    try {
      if (!id) throw { code: ErrorCode.sessionNotFound, i18n: "err.sessionNotFound" };
      return await fn(id);
    } catch (e) {
      if (errorCode(e) === ErrorCode.sessionNotFound) {
        session.reset();
        setInTx(false);
      } else if (errorCode(e) === ErrorCode.txFailed) {
        setInTx(false);
      }
      throw e;
    }
  }, [inTx, session.call, session.reset]);
  const txSession = useMemo(() => ({ ...session, call: callQuery }), [session.database, callQuery]);

  // 查询结果里未提交的修改：重新执行、切换结果或数据库前要确认放弃。
  const [editPending, setEditPending] = useState(0);
  const editPendingRef = useRef(0);
  const onEditPending = useCallback((n: number) => {
    editPendingRef.current = n;
    setEditPending(n);
  }, []);
  const [discardThen, setDiscardThen] = useState<(() => void) | null>(null);
  /** 放弃修改时换一个 key 重新挂载结果，清掉暂存的修改。 */
  const [discardSeq, setDiscardSeq] = useState(0);
  const guardEdits = useCallback((fn: () => void) => {
    if (editPendingRef.current) setDiscardThen(() => fn);
    else fn();
  }, []);

  // 换了连接：上一个连接的结果、执行计划和出错标记都不再适用。
  const shownConn = useRef(conn.id);
  useEffect(() => {
    if (shownConn.current === conn.id) return;
    shownConn.current = conn.id;
    live.current = [];
    bulkLive.current = null;
    setBulk(null);
    setResults([]);
    setSummary(null);
    setPlan(null);
    setView("messages");
    onEditPending(0);
    editor.current?.markError(null);
    setLoose(false);
  }, [conn.id]);

  const scanTimer = useRef(0);
  /** 文件或保存的查询里的内容，null 表示不知道（恢复的标签上次有未保存的修改）。 */
  const linked = !!(path || saved);
  const savedDoc = useRef<string | null>(initialDirty && linked ? null : (initialSql ?? ""));
  const [dirty, setDirty] = useState(!!initialDirty && linked);
  // 保存的查询被删除后不再关联，也就没有未保存的修改。
  useEffect(() => {
    setDirty(linked && doc.current !== savedDoc.current);
  }, [linked]);
  // 没提交的事务在关闭标签时会回滚，和未保存的文件一样要确认。
  useEffect(() => {
    onDirty(dirty || inTx || editPending > 0);
  }, [dirty, inTx, editPending]);
  const onDocChange = (v: string) => {
    doc.current = v;
    onDraft?.(v);
    setDirty(linked && v !== savedDoc.current);
    clearTimeout(scanTimer.current);
    scanTimer.current = window.setTimeout(() => {
      const next = referencedTables(v, conn.kind);
      setReferenced((cur) => (cur.join("\n") === next.join("\n") ? cur : next));
      const pre = prefixedTables(v, conn.kind);
      setPrefixed((cur) => (cur.join("\n") === pre.join("\n") ? cur : pre));
    }, 400);
  };
  useEffect(() => {
    setReferenced(referencedTables(doc.current, conn.kind));
    setPrefixed(prefixedTables(doc.current, conn.kind));
    return () => clearTimeout(scanTimer.current);
  }, []);

  const [historyOpen, setHistoryOpen] = useState(false);
  const [exporting, setExporting] = useState<{ sql: string; result?: number; name?: string } | null>(null);

  /** 格式化选中部分，没有选中时格式化全部。 */
  const formatSql = async () => {
    const v = editor.current?.view();
    if (!v) return;
    const sel = v.state.selection.main;
    const [from, to] = sel.empty ? [0, v.state.doc.length] : [sel.from, sel.to];
    const text = v.state.sliceDoc(from, to);
    if (!text.trim()) return;
    const before = v.state.doc;
    try {
      const out = await formatScript(text, conn.kind, v.state.sliceDoc(0, from));
      // 等待时又改了内容，结果已经对不上。
      if (!v.state.doc.eq(before)) return;
      v.dispatch({ changes: { from, to, insert: out }, selection: sel.empty ? undefined : { anchor: from, head: from + out.length } });
    } catch (e) {
      toast.error(t("query.formatFailed", { cause: e instanceof Error ? e.message.split("\n")[0] : String(e) }));
    }
    v.focus();
  };

  // 新的查询默认放在当前连接的当前数据库下，保存时可以改；没选数据库时要在对话框里选。
  const [queryTask, setQueryTask] = useState<SavedQueryTask | null>(null);
  const saveAsQuery = () => {
    const here = { connId: conn.id, database: objectsDb };
    setQueryTask({
      title: t("savedQuery.saveTitle"),
      name: saved?.name ?? name.replace(/\.sql$/i, ""),
      location: here,
      submit: async (queryName, at = here) => {
        const content = doc.current;
        const info = await savedQueries.save({ id: "", connId: at.connId, database: at.database, name: queryName, sql: content });
        savedDoc.current = content;
        setDirty(false);
        onSaved({ id: info.id, name: info.name });
        toast.success(t("query.saved"));
      },
    });
  };

  /** 不保存到文件。关联了保存的查询时更新它，位置不随工具栏的连接和数据库变化（已被删除时改为另存）；否则另存为查询。 */
  const save = async () => {
    if (!saved) return saveAsQuery();
    try {
      const content = doc.current;
      await savedQueries.save({ id: saved.id, connId: conn.id, database: objectsDb, name: saved.name, sql: content });
      savedDoc.current = content;
      setDirty(false);
      toast.success(t("query.saved"));
    } catch (e) {
      if (errorCode(e) === ErrorCode.savedQueryNotFound) saveAsQuery();
      else toast.error(e);
    }
  };

  /** 历史里的语句插入到光标处，单独成行。 */
  const insertSql = (sql: string) => {
    const v = editor.current?.view();
    if (!v) return;
    const pos = v.state.selection.main.head;
    const line = v.state.doc.lineAt(pos);
    const before = line.text.trim() ? "\n" : "";
    const text = before + sql.trim() + (sql.trim().endsWith(";") ? "" : ";") + "\n";
    const at = line.text.trim() ? line.to : pos;
    v.dispatch({ changes: { from: at, insert: text }, selection: { anchor: at + text.length }, scrollIntoView: true });
    v.focus();
  };

  useEffect(() => {
    if (active) requestAnimationFrame(() => editor.current?.focus());
  }, [active]);

  /** 把累积的结果刷到界面上，再确认已处理的批次。 */
  const flush = () => {
    frame.current = 0;
    setResults(live.current.map((r) => ({ ...r })));
    setBulk(bulkLive.current && { ...bulkLive.current });
    const id = sid.current;
    for (; acks.current > 0; acks.current--) if (id) tabApi.ack(id).catch(() => {});
  };
  const schedule = () => {
    if (!frame.current) frame.current = requestAnimationFrame(flush);
  };

  const run = useCallback(
    async (sql: string, base: number, bulkRun?: BulkRun) => {
      if (running || !sql.trim()) return;
      editor.current?.markError(null);
      live.current = [];
      acks.current = 0;
      stmtTotal.current = 0;
      bulkLive.current = bulkRun ? { done: 0, total: bulkRun.total, errors: 0, summary: null } : null;
      setBulk(bulkLive.current);
      setResults([]);
      setSummary(null);
      setPlan(null);
      setView("messages");
      setRunning(true);
      let firstResult = true;
      let failed = false;
      const runDb = database;
      const onEvent = (e: QueryEvent, finish: () => void) => {
        let cur = live.current[live.current.length - 1];
        /** 同一条语句又返回了结果：另起一项，前面的保留。 */
        const another = () => {
          const { index, start, end, sql, database, name } = cur;
          const part = live.current.filter((r) => r.index === index && r.columns).length;
          cur = { index, start, end, sql, database, name, part, columns: null, rows: [], affected: null, rowCount: 0, truncated: false, elapsedMs: null, error: null };
          live.current.push(cur);
        };
        switch (e.type) {
          case "stmt":
            stmtTotal.current = e.total;
            live.current.push({
              index: e.index,
              start: e.start,
              end: e.end,
              sql: sql.slice(e.start - base, e.end - base),
              columns: null,
              rows: [],
              affected: null,
              rowCount: 0,
              truncated: false,
              elapsedMs: null,
              error: null,
              database: runDb,
              name: commentName(doc.current, e.start, conn.kind) || undefined,
            });
            editor.current?.markRunning({ from: e.start, to: e.end });
            break;
          case "columns":
            if (cur && (cur.columns || cur.elapsedMs !== null)) another();
            if (cur) Object.assign(cur, { columns: e.columns, repeated: e.repeated });
            if (firstResult) {
              firstResult = false;
              setView(live.current.length - 1);
            }
            break;
          case "rows":
            if (cur) for (const r of e.rows) cur.rows.push(r);
            acks.current++;
            break;
          case "message":
            if (cur) (cur.messages ??= []).push(e.text);
            break;
          case "read":
            if (cur) cur.read = e;
            break;
          case "done":
            if (cur?.columns && cur.elapsedMs !== null) {
              // 结果集之后语句本身结束，没有影响行数时不用再列一项。
              if (e.affected === null) break;
              another();
            }
            if (cur) Object.assign(cur, { affected: e.affected, rowCount: e.rows, truncated: e.truncated, elapsedMs: e.elapsedMs });
            break;
          case "error":
            failed = true;
            if (bulkLive.current) {
              bulkLive.current.txError = e.error;
              break;
            }
            // 已经完成的结果保留，错误另列一项。
            if (cur && cur.elapsedMs !== null) another();
            if (cur) cur.error = e.error;
            else
              live.current.push({
                index: 0,
                start: base,
                end: base + sql.length,
                sql,
                columns: null,
                rows: [],
                affected: null,
                rowCount: 0,
                truncated: false,
                elapsedMs: null,
                error: e.error,
              });
            {
              const at = e.error.position ?? cur?.start;
              if (at !== undefined) editor.current?.markError({ from: at, to: e.error.position !== undefined ? wordEnd(doc.current, at) : (cur?.end ?? at + 1) });
            }
            break;
          case "progress":
            if (bulkLive.current) Object.assign(bulkLive.current, { done: e.done, total: e.total, errors: e.errors });
            break;
          case "stmtError": {
            // 编辑器里只标出第一条出错的语句。
            const pos = e.error.position;
            if (!failed) editor.current?.markError({ from: pos ?? e.start, to: pos !== undefined ? wordEnd(doc.current, pos) : e.end });
            failed = true;
            live.current.push({
              index: e.index,
              start: e.start,
              end: e.end,
              sql: sql.slice(e.start - base, e.end - base),
              columns: null,
              rows: [],
              affected: null,
              rowCount: 0,
              truncated: false,
              elapsedMs: null,
              error: e.error,
              database: runDb,
            });
            break;
          }
          case "summary":
            if (bulkLive.current)
              Object.assign(bulkLive.current, {
                done: e.statements,
                errors: e.errors,
                summary: { statements: e.statements, affected: e.affected, committed: e.committed, rolledBack: e.rolledBack },
              });
            break;
          case "finished":
            for (const r of live.current) if (r.elapsedMs === null && !r.error) r.cancelled = true;
            cancelAnimationFrame(frame.current);
            flush();
            editor.current?.markRunning(null);
            setSummary({ elapsedMs: e.elapsedMs, cancelled: e.cancelled });
            setInTx(e.inTx);
            if (e.database) session.setDatabase(e.database);
            if (bulkRun?.ddl || live.current.some((r) => !r.error && isDdl(r.sql))) db.reloadObjects(conn.id);
            if (bulkRun?.scope || live.current.some((r) => !r.error && changesScope(r.sql))) setLoose(true);
            if (failed || e.cancelled) setView("messages");
            finish();
            return;
        }
        schedule();
      };
      try {
        await callQuery(
          (id) =>
            new Promise<void>((resolve, reject) => {
              sid.current = id;
              tabApi.run(id, sql, base, manual, bulkRun?.opts ?? null, (e) => onEvent(e, resolve)).catch(reject);
            }),
        );
      } catch (e) {
        editor.current?.markRunning(null);
        bulkLive.current = null;
        setBulk(null);
        if (!isCancelled(e)) {
          live.current.push({
            index: 0,
            start: base,
            end: base + sql.length,
            sql,
            columns: null,
            rows: [],
            affected: null,
            rowCount: 0,
            truncated: false,
            elapsedMs: null,
            error: e as ApiErrorBody,
          });
          flush();
        }
      } finally {
        setRunning(false);
        setCancelling(false);
      }
    },
    [running, manual, callQuery, database, conn.kind],
  );

  const endTx = async (commit: boolean) => {
    if (running) return;
    try {
      await callQuery((id) => tabApi.endTx(id, commit));
      setInTx(false);
      toast.success(t(commit ? "query.committed" : "query.rolledBack"));
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    }
    editor.current?.focus();
  };

  /**
   * 有危险语句（不带 WHERE 的 UPDATE / DELETE、DROP、TRUNCATE），或生产连接上有写入语句时先确认；
   * 增删改语句超过 BULK_MIN 条时再选择批量执行的方式。
   */
  const guardedRun = useCallback(
    async (sql: string, base: number) => {
      if (running || !sql.trim()) return;
      try {
        const stmts = await dbApi.split(conn.kind, sql);
        const dangers = [...new Set(stmts.flatMap((s) => (s.danger ? [s.danger] : [])))];
        const writes = conn.production ? stmts.filter((s) => !s.readOnly).length : 0;
        const dml = stmts.filter((s) => s.dml).length;
        // 手动提交时，DDL 会把前面没提交的修改一起提交。
        const ddl = stmts.findIndex((s) => s.commits);
        const commits = ddl >= 0 && (inTx || (manual && stmts.slice(0, ddl).some((s) => s.dml)));
        const texts = dml > BULK_MIN ? stmts.map((s) => sql.slice(s.start, s.end)) : [];
        const bulkAsk: BulkAsk | null =
          dml > BULK_MIN ? { sql, base, dml, total: stmts.length, ddl: texts.some(isDdl), scope: texts.some(changesScope) } : null;
        if (dangers.length || writes || commits) return setConfirm({ sql, base, writes, dangers, commits, bulk: bulkAsk });
        if (bulkAsk) return setBulkAsk(bulkAsk);
      } catch (e) {
        return toast.error(e);
      }
      run(sql, base);
    },
    [run, running, conn.kind, conn.production, manual, inTx],
  );

  const runBulk = (ask: BulkAsk, opts: BulkOpts | null) => {
    if (opts) run(ask.sql, ask.base, { opts, total: ask.total, ddl: ask.ddl, scope: ask.scope });
    else run(ask.sql, ask.base);
  };

  /** 选中的内容，没有选中时是光标所在的语句。 */
  const currentStmt = useCallback(async (): Promise<{ sql: string; base: number } | null> => {
    const v = editor.current?.view();
    if (!v) return null;
    const sel = v.state.selection.main;
    if (!sel.empty) return { sql: v.state.sliceDoc(sel.from, sel.to), base: sel.from };
    const text = v.state.doc.toString();
    if (!text.trim()) return null;
    try {
      const stmts = await dbApi.split(conn.kind, text);
      const pos = sel.head;
      const hit =
        stmts.find((s) => s.start <= pos && pos <= s.end + 1) ?? [...stmts].reverse().find((s) => s.end < pos) ?? stmts[0];
      return hit ? { sql: text.slice(hit.start, hit.end), base: hit.start } : null;
    } catch (e) {
      toast.error(e);
      return null;
    }
  }, [conn.kind]);

  const runCurrent = useCallback(async () => {
    if (running) return;
    const cur = await currentStmt();
    if (cur) guardEdits(() => guardedRun(cur.sql, cur.base));
  }, [guardedRun, running, currentStmt]);

  /** 查看选中内容或光标所在语句的执行计划。 */
  const explain = async () => {
    if (running) return;
    if (editPendingRef.current) {
      guardEdits(explain);
      return;
    }
    const cur = await currentStmt();
    if (!cur || !cur.sql.trim()) return;
    editor.current?.markError(null);
    live.current = [];
    bulkLive.current = null;
    setBulk(null);
    setResults([]);
    setSummary(null);
    setPlan(null);
    setRunning(true);
    try {
      const p = await callQuery((id) => {
        sid.current = id;
        return tabApi.explain(id, cur.sql, cur.base);
      });
      setPlan(p);
      setView("plan");
    } catch (e) {
      if (!isCancelled(e)) {
        const err = e as ApiErrorBody;
        live.current = [
          {
            index: 0,
            start: cur.base,
            end: cur.base + cur.sql.length,
            sql: cur.sql,
            columns: null,
            rows: [],
            affected: null,
            rowCount: 0,
            truncated: false,
            elapsedMs: null,
            error: err,
          },
        ];
        setResults(live.current);
        setView("messages");
        if (err.position !== undefined) editor.current?.markError({ from: err.position, to: wordEnd(doc.current, err.position) });
      }
    } finally {
      setRunning(false);
      setCancelling(false);
    }
  };

  useEffect(() => {
    if (!autoRun) return;
    const id = requestAnimationFrame(() => runAll());
    return () => cancelAnimationFrame(id);
  }, []);

  const runAll = useCallback(() => {
    const v = editor.current?.view();
    if (v) guardEdits(() => guardedRun(v.state.doc.toString(), 0));
  }, [guardedRun]);

  const cancel = async () => {
    const id = sid.current;
    if (!id) return;
    setCancelling(true);
    await tabApi.cancel(id).catch(toast.error);
  };

  const changeDatabase = async (name: string) => {
    if (editPendingRef.current) {
      guardEdits(() => changeDatabase(name));
      return;
    }
    try {
      await session.switchDatabase(name);
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    }
  };

  /** 换到另一个连接的默认数据库，编辑器内容保留。没打开的连接先打开，取消输入密码时不换。 */
  const changeConn = async (id: string) => {
    if (id === conn.id) return;
    if (editPendingRef.current) {
      guardEdits(() => changeConn(id));
      return;
    }
    const opened = await db.open(id);
    if (opened) onConn(id, opened.database);
  };

  const sqlConns = useMemo(() => conns.filter((c) => c.caps.model === "sql" || c.id === conn.id), [conns, conn.id]);
  const connOptions = useConnOptions(sqlConns);
  const dbOptions = useDbOptions(conn, databases.includes(database) || !database ? databases : [database, ...databases]);

  const shown = typeof view === "number" ? results[view] : null;
  // 复制为 INSERT / UPDATE 时用语句里的第一个表名，和导出 SQL 的默认表名一致。
  // 后面的结果集不一定来自第一个表。
  const shownSql = shown?.sql;
  const shownPart = shown?.part;
  const sqlTable = useMemo(
    () => (shownSql === undefined ? undefined : { kind: conn.kind, name: quoteIdent(conn.kind, (shownPart ? undefined : referencedTables(shownSql, conn.kind)[0]) ?? "result"), key: [] }),
    [conn.kind, shownSql, shownPart],
  );
  // 没有注释的结果用保存的查询名称，有多个时从第二个起加序号。
  let unnamed = 0;
  const resultTabs = results
    .map((r, i) => ({ r, i }))
    .filter(({ r }) => r.columns)
    .map(({ r, i }) => {
      if (r.name) return { r, i, label: r.part ? `${r.name} (${r.part + 1})` : r.name };
      if (!saved) return { r, i, label: undefined };
      unnamed++;
      return { r, i, label: unnamed > 1 ? `${saved.name} (${unnamed})` : saved.name };
    });
  const shownLabel = resultTabs.find((x) => x.i === view)?.label;
  const maxRows = settings?.data.maxRows ?? 0;

  // 底部栏显示正在看的结果；看消息时显示出错的那条，没有出错时显示最后一条。
  useEffect(() => {
    if (!onStatus) return;
    if (view === "plan" && plan) {
      return onStatus({ sql: plan.sql, state: "done" });
    }
    if (running && bulk) {
      return onStatus({ sql: "", state: "running", progress: { current: bulk.done, total: bulk.total } });
    }
    if (bulk?.txError) return onStatus({ sql: "", state: "error", error: tm(bulk.txError) });
    const r = shown ?? results.find((x) => x.error) ?? results[results.length - 1];
    if (!r) return onStatus(running ? { sql: "", state: "running" } : null);
    // 超过 PROGRESS_MIN 条时显示进度，语句之间的空档也算执行中，免得底部栏闪烁。
    const total = stmtTotal.current;
    const progress = running && total > PROGRESS_MIN ? { current: Math.min((results[results.length - 1]?.index ?? 0) + 1, total), total } : undefined;
    onStatus({
      sql: r.sql,
      state: r.error ? "error" : r.cancelled ? "cancelled" : r.elapsedMs === null || progress ? "running" : "done",
      error: r.error ? (r.error.i18n ? tm(r.error) : errorMessage(r.error)) : undefined,
      progress,
    });
  }, [results, view, plan, running, bulk]);

  /** 服务器读取的行数和字节数；没有读完就停下的查询只知道下限。 */
  const readText = (r: ReadProgress, done = false) =>
    !done && r.totalRows > r.readRows
      ? t("query.readOf", { n: formatNumber(r.readRows), total: formatNumber(r.totalRows), size: formatBytes(r.readBytes) })
      : t(done && !r.exact ? "query.readAtLeast" : "query.read", { n: formatNumber(r.readRows), size: formatBytes(r.readBytes) });
  const reading = running && !cancelling ? results[results.length - 1]?.read : undefined;

  const status = () =>
    running && (
      <span className="flex items-center gap-1.5">
        <Loader2 size={12} className="animate-spin" />
        {cancelling ? t("query.cancelling") : t("query.running")}
        {reading && readText(reading)}
      </span>
    );

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="shrink-0 border-b border-line">
        <div className="flex h-11 items-center gap-2 px-3">
          <div className="w-44 min-w-28 shrink" title={t("query.connection")}>
            <Select size="sm" value={conn.id} disabled={running || inTx} options={connOptions} onChange={changeConn} />
          </div>
          <div className="w-44 min-w-28 shrink" title={t(conn.caps.databasesAreSchemas ? "query.schema" : "query.database")}>
            <Select
              size="sm"
              value={database}
              disabled={running || inTx || !conn.caps.databases}
              options={dbOptions}
              placeholder={conn.caps.databases ? t(conn.caps.databasesAreSchemas ? "query.noSchema" : "query.noDatabase") : undefined}
              onChange={changeDatabase}
            />
          </div>
          <span className="mx-1 h-4 w-px bg-line" />
          <Button
            size="sm"
            variant={selected ? "success" : "primary"}
            icon={selected ? <TextSelect size={14} /> : <Play size={13} />}
            disabled={running}
            onClick={selected ? runCurrent : runAll}
            title={hotkey(km, selected ? "run" : "runAll")}
          >
            {t(selected ? "query.runSelected" : "query.runAll")}
          </Button>
          <Button
            size="sm"
            variant={running ? "danger" : "secondary"}
            icon={<Square size={11} className={running ? undefined : "text-red-500"} />}
            disabled={!running || cancelling}
            onClick={cancel}
            title={hotkey(km, "stop")}
          >
            {t("query.stop")}
          </Button>
          <Button size="sm" icon={<ListTree size={14} />} disabled={running} onClick={explain} title={withHotkey(t("query.explainHint"), km, "explain")}>
            {t("query.explain")}
          </Button>
          <div className="ml-auto truncate text-xs text-muted">{status()}</div>
          {inTx && (
            <span className="flex shrink-0 items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] text-amber-700 dark:text-amber-400">
              <CircleDot size={11} />
              {t("query.inTx")}
            </span>
          )}
          <ConnFlags conn={conn} />
        </div>
        <div className="flex h-9 items-center gap-2 border-t border-line px-3">
          <Button size="sm" className="shrink-0" icon={<Save size={13} />} onClick={save} title={hotkey(km, "save")}>
            {t("common.save")}
          </Button>
          <span className="mx-1 h-4 w-px bg-line" />
          {conn.caps.transactions && (
            <label
              className="flex shrink-0 items-center gap-1.5 text-xs text-muted select-none"
              title={inTx ? t("query.txOpenHint") : t("query.manualCommitHint")}
            >
              <Switch checked={manual} disabled={running || inTx} onChange={setManual} label={t("query.manualCommit")} />
              {t("query.manualCommit")}
            </label>
          )}
          {(manual || inTx) && (
            <>
              <Button size="sm" icon={<Check size={13} />} disabled={running || !inTx} onClick={() => endTx(true)}>
                {t("query.commit")}
              </Button>
              <Button size="sm" icon={<Undo2 size={13} />} disabled={running || !inTx} onClick={() => endTx(false)}>
                {t("query.rollback")}
              </Button>
            </>
          )}
          {conn.caps.transactions && <span className="mx-1 h-4 w-px bg-line" />}
          <Button size="sm" className="shrink-0" icon={<WandSparkles size={13} />} onClick={formatSql} title={withHotkey(t("query.format"), km, "format")}>
            {t("query.formatShort")}
          </Button>
          <Button size="sm" className="shrink-0" icon={<HistoryIcon size={13} />} onClick={() => setHistoryOpen(true)} title={t("history.title")}>
            {t("query.historyShort")}
          </Button>
        </div>
      </div>

      <div className="relative min-h-0 flex-1">
        <SqlEditor
          ref={editor}
          kind={conn.kind}
          initial={doc.current}
          tables={tables}
          defaultSchema={defaultSchema}
          defaultTable={defaultTable}
          fontSize={settings?.editor.fontSize ?? 13}
          fontFamily={settings?.editor.fontFamily}
          placeholder={
            hotkey(km, "run") && hotkey(km, "runAll")
              ? t("query.placeholder", { run: hotkey(km, "run"), runAll: hotkey(km, "runAll") })
              : t("query.placeholderPlain")
          }
          onChange={onDocChange}
          onSelect={setSelected}
          onRun={runCurrent}
          onRunAll={runAll}
          onSave={() => save()}
          onFormat={formatSql}
          onExplain={running ? undefined : explain}
          onStop={running && !cancelling ? cancel : undefined}
          lint={lintMode === "off" ? undefined : lint}
          lintKey={lintKey}
        />
      </div>

      <div className="relative flex shrink-0 flex-col border-t border-line" style={{ height: `${height * 100}%` }}>
        <ResizeHandle spec={RESULTS} side="top" size={height} onChange={setHeight} onCommit={commitHeight} />
        <div className="flex h-9 shrink-0 items-center border-b border-line bg-subtle/50 pr-1.5">
          <div className="flex h-full min-w-0 flex-1 items-end gap-0.5 overflow-x-auto px-2">
            <ResultTab active={view === "messages"} onClick={() => view !== "messages" && guardEdits(() => setView("messages"))}>
              {t("query.messages")}
            </ResultTab>
            {resultTabs.map(({ r, i, label }, n) => (
              <ResultTab key={i} active={view === i} onClick={() => view !== i && guardEdits(() => setView(i))} title={preview(r.sql)}>
                {label ? <span className="max-w-[12rem] truncate">{label}</span> : t("query.result", { n: n + 1 })}
                {r.truncated && <AlertTriangle size={12} className="text-amber-500" />}
              </ResultTab>
            ))}
            {plan && (
              <ResultTab active={view === "plan"} onClick={() => view !== "plan" && guardEdits(() => setView("plan"))} title={preview(plan.sql)}>
                {t("query.explain")}
              </ResultTab>
            )}
          </div>
          {/* 按钮置灰时收不到鼠标事件，提示放在外层。 */}
          <span className="shrink-0" title={shown?.columns ? t("export.resultHint") : t("export.needResult")}>
            <Button
              size="sm"
              variant="ghost"
              icon={<Download size={13} />}
              disabled={running || !shown?.columns}
              onClick={() => shown?.columns && setExporting({ sql: shown.sql, result: shown.part, name: shownLabel })}
            >
              {t("export.title")}
            </Button>
          </span>
        </div>

        {view === "plan" && plan ? (
          <>
            <PlanView plan={plan} />
            <div className="flex h-7 shrink-0 items-center gap-3 border-t border-line px-3 text-xs text-muted">
              <span className="min-w-0 flex-1 truncate font-mono" title={plan.sql}>
                {preview(plan.sql)}
              </span>
            </div>
          </>
        ) : shown?.columns ? (
          <EditableResult
            key={`${view}:${discardSeq}`}
            conn={conn}
            session={txSession}
            database={shown.database ?? database}
            columns={shown.columns}
            repeated={shown.repeated}
            rows={shown.rows}
            sqlTable={sqlTable}
            manual={manual || inTx}
            busy={running}
            onRows={(rows) => setResults((rs) => rs.map((r, i) => (i === view ? { ...r, rows, rowCount: rows.length } : r)))}
            onTx={setInTx}
            onPending={onEditPending}
            onOpenTable={onOpenTable}
          >
            <span className="min-w-0 flex-1 truncate font-mono" title={shown.sql}>
              {preview(shown.sql)}
            </span>
            <span className="flex shrink-0 items-center gap-3">
              <span>{t("query.rows", { n: shown.rows.length })}</span>
              {shown.elapsedMs !== null && <span>{formatDuration(shown.elapsedMs)}</span>}
              {shown.elapsedMs !== null && shown.read && <span>{readText(shown.read, true)}</span>}
              {shown.truncated && (
                <span className="flex items-center gap-1 text-amber-600 dark:text-amber-400">
                  <AlertTriangle size={12} />
                  {t("query.truncated", { n: maxRows })}
                </span>
              )}
            </span>
          </EditableResult>
        ) : (
          <div className="min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-[12.5px] selectable">
            {results.length === 0 && !running && !bulk && <div className="pt-6 text-center font-sans text-xs text-muted">{t("query.noResult")}</div>}
            {bulk && <BulkSummary bulk={bulk} running={running} summary={summary} listed={results.length} />}
            {results.map((r, i) => (
              <div key={i} className="flex gap-2 border-b border-line/60 py-1.5 last:border-0">
                {r.error ? (
                  <CircleX size={14} className="mt-0.5 shrink-0 text-red-500" />
                ) : r.cancelled ? (
                  <CircleSlash size={14} className="mt-0.5 shrink-0 text-amber-500" />
                ) : r.elapsedMs === null ? (
                  <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin text-muted" />
                ) : (
                  <CheckCircle2 size={14} className="mt-0.5 shrink-0 text-emerald-500" />
                )}
                <div className="min-w-0 flex-1">
                  <div className="truncate" title={r.sql}>
                    {preview(r.sql)}
                  </div>
                  <div className={cx("mt-0.5 font-sans text-xs", r.error ? "whitespace-pre-wrap text-red-600 dark:text-red-400" : "text-muted")}>
                    {r.error
                      ? r.error.i18n
                        ? tm(r.error)
                        : errorMessage(r.error)
                      : r.cancelled
                        ? t("query.cancelled")
                        : r.elapsedMs === null
                        ? [t("query.running"), r.read && readText(r.read)].filter(Boolean).join(" · ")
                        : [
                            r.columns ? t("query.rows", { n: r.rowCount }) : r.affected !== null ? t("query.affected", { n: r.affected }) : t("query.ok"),
                            formatDuration(r.elapsedMs),
                            r.read && readText(r.read, true),
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                  </div>
                  {r.messages && <div className="mt-1 whitespace-pre-wrap break-words text-ink">{r.messages.join("\n")}</div>}
                </div>
              </div>
            ))}
            {summary?.cancelled && <div className="py-1.5 font-sans text-xs text-amber-600 dark:text-amber-400">{t("query.cancelledHint")}</div>}
          </div>
        )}
      </div>
      <HistoryDialog open={historyOpen} connId={conn.id} onClose={() => setHistoryOpen(false)} onPick={insertSql} />
      <SavedQueryDialog task={queryTask} onClose={() => setQueryTask(null)} />
      <ExportDialog
        open={exporting !== null}
        onClose={() => setExporting(null)}
        session={session}
        name={(exporting?.result ? undefined : referencedTables(exporting?.sql ?? "", conn.kind)[0]) ?? "result"}
        fileName={exporting?.name}
        source={{ sql: exporting?.sql ?? "", result: exporting?.result ?? 0 }}
        serverFormats={conn.caps.serverFormats}
      />
      <Confirm
        open={!!confirm}
        title={t(confirm?.dangers.length ? "query.dangerTitle" : confirm?.writes ? "conn.productionConfirmTitle" : "query.commitTitle")}
        message={
          <div className="flex flex-col gap-2">
            {!!confirm?.dangers.length && (
              <>
                <span>{t("query.dangerMessage")}</span>
                <ul className="list-disc pl-5 text-ink">
                  {confirm.dangers.map((d) => (
                    <li key={d}>{t(`query.danger.${d}`)}</li>
                  ))}
                </ul>
              </>
            )}
            {!!confirm?.writes && <span>{t("conn.productionConfirmRun", { name: conn.name, n: confirm.writes })}</span>}
            {confirm?.commits && <span>{t("query.commitMessage")}</span>}
            {!!confirm?.dangers.length && !confirm.writes && <span>{t("query.dangerConfirm")}</span>}
          </div>
        }
        confirmText={t("query.run")}
        danger
        onConfirm={() => confirm && (confirm.bulk ? setBulkAsk(confirm.bulk) : run(confirm.sql, confirm.base))}
        onClose={() => {
          setConfirm(null);
          editor.current?.focus();
        }}
      />
      <BulkRunDialog
        ask={bulkAsk}
        caps={conn.caps}
        inTx={manual || inTx}
        onRun={(opts) => bulkAsk && runBulk(bulkAsk, opts)}
        onClose={() => {
          setBulkAsk(null);
          editor.current?.focus();
        }}
      />
      <Confirm
        open={!!discardThen}
        title={t("table.discardTitle")}
        message={t("table.discardMessage", { n: editPending })}
        confirmText={t("table.discard")}
        danger
        onConfirm={() => {
          editPendingRef.current = 0;
          setDiscardSeq((s) => s + 1);
          discardThen?.();
        }}
        onClose={() => setDiscardThen(null)}
      />
    </div>
  );
}

/** 批量执行的进度和汇总，显示在信息页最上面；出错的语句列在下面，listed 是列出的条数。 */
function BulkSummary({ bulk, running, summary, listed }: { bulk: BulkState; running: boolean; summary: Summary | null; listed: number }) {
  const { t, tm } = useI18n();
  const s = bulk.summary;
  const detail = s
    ? [
        t("query.affected", { n: s.affected }),
        s.committed && t("query.bulk.committed"),
        s.rolledBack && t("query.bulk.rolledBack"),
        summary && formatDuration(summary.elapsedMs),
      ].filter((x): x is string => !!x)
    : [];
  return (
    <div className="flex gap-2 border-b border-line/60 py-1.5 font-sans">
      {running || !s ? (
        <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin text-muted" />
      ) : bulk.txError ? (
        <CircleX size={14} className="mt-0.5 shrink-0 text-red-500" />
      ) : summary?.cancelled ? (
        <CircleSlash size={14} className="mt-0.5 shrink-0 text-amber-500" />
      ) : bulk.errors || s.rolledBack ? (
        <AlertTriangle size={14} className="mt-0.5 shrink-0 text-amber-500" />
      ) : (
        <CheckCircle2 size={14} className="mt-0.5 shrink-0 text-emerald-500" />
      )}
      <div className="min-w-0 flex-1 text-xs">
        <div className="text-ink">
          {t(s ? "query.bulk.done" : "query.bulk.progress", { done: bulk.done, total: bulk.total, errors: bulk.errors })}
        </div>
        {detail.length > 0 && <div className="mt-0.5 text-muted">{detail.join(" · ")}</div>}
        {bulk.txError && <div className="mt-0.5 whitespace-pre-wrap text-red-600 dark:text-red-400">{tm(bulk.txError)}</div>}
        {bulk.errors > listed && <div className="mt-0.5 text-muted">{t("query.bulk.moreErrors", { n: listed })}</div>}
      </div>
    </div>
  );
}

function ResultTab({ active, onClick, title, children }: { active: boolean; onClick: () => void; title?: string; children: React.ReactNode }) {
  return (
    <button
      title={title}
      onClick={onClick}
      className={cx(
        "-mb-px flex h-8 shrink-0 items-center gap-1.5 rounded-t-md border border-b-0 px-3 text-xs",
        active ? "border-line bg-surface font-medium text-ink" : "border-transparent text-muted hover:text-ink",
      )}
    >
      {children}
    </button>
  );
}
