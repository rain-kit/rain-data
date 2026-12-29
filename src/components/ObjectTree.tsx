import {
  Activity,
  ArrowRightLeft,
  Boxes,
  CalendarClock,
  ChartColumnBig,
  Layers,
  Link2,
  Table2,
  Waves,
  ChevronRight,
  Copy,
  CopyPlus,
  Database,
  DatabaseZap,
  Download,
  Ellipsis,
  Eraser,
  FileCode2,
  FileUp,
  Filter,
  FilterX,
  Folder,
  FolderInput,
  FolderPlus,
  FolderTree,
  Import,
  LayoutList,
  List,
  Loader2,
  Lock,
  Pencil,
  Plug,
  Plus,
  Radio,
  RefreshCw,
  ScrollText,
  Search,
  ShieldAlert,
  SquareTerminal,
  Timer,
  Trash2,
  TriangleAlert,
  Unplug,
  Upload,
  UserCog,
  X,
} from "lucide-react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { connApi, connFileApi } from "../lib/api";
import { cacheKey, hasDatabases, systemLast, useDb } from "../lib/db";
import { colorClass, connAddress, selectSql } from "../lib/format";
import { loadGroupOrder, loadGroups, saveGroupOrder, saveGroups, sortGroups } from "../lib/groups";
import { useI18n } from "../lib/i18n";
import { bytesId, bytesLabel, keyCommand, kvApi, type Bytes, type KeyEntry } from "../lib/kv";
import { buildKeyTree, globEscape, kvConfig, scanKey, searchPattern, searchText, useKv, type KeyNode, type KvScan } from "../lib/kvStore";
import { isPublicSynonym, isRelation, kindSupported, OBJECT_KINDS, objId, objLabel, objRef } from "../lib/objects";
import { savedQueries, useSavedQueries } from "../lib/savedQueries";
import {
  healthClass,
  searchRequestText,
  searchStore,
  useSearchStore,
  type AliasInfo,
  type DataStreamInfo,
  type IndexInfo,
} from "../lib/search";
import { useConns, useToast } from "../lib/store";
import type { ConnView, DbObject, ObjectKind, SavedQueryInfo } from "../lib/types";
import BackupDialog, { type BackupTask } from "./BackupDialog";
import ConnEditor from "./ConnEditor";
import ImportOthersDialog from "./ImportOthersDialog";
import ImportResultDialog, { type ImportOutcome } from "./ImportResultDialog";
import type { InfoTarget } from "./InfoPanel";
import KeyTypeIcon from "./KeyTypeIcon";
import KindIcon from "./KindIcon";
import KvDialog, { type KvTask } from "./KvDialogs";
import { useObjectActions } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import PdbDialog from "./PdbDialog";
import { ResizeHandle, type SizeSpec, type StoredSize } from "./Resizer";
import SavedQueryDialog, { type SavedQueryTask } from "./SavedQueryDialog";
import SearchDialog, { indexMenu, type SearchTask } from "./SearchDialogs";
import { Button, Confirm, ContextMenu, cx, Dialog, Field, Highlight, IconButton, Input, Menu, Select, Tag, type MenuItem } from "./ui";

/** 对象树里选中的位置，新建查询、数据传输和同步时用它决定连接和数据库。 */
export interface TreeTarget {
  connId: string;
  database: string;
  schema: string;
}

interface Props {
  onOpenTable: (conn: ConnView, database: string, schema: string, table: string) => void;
  /** sql：编辑器里预填的语句。 */
  onNewQuery: (conn: ConnView, database: string, sql?: string) => void;
  /** 当前标签所在的连接，没有标签时为 null。工具栏的新建查询优先在当前标签上新建，没有标签时按树里选中的位置。 */
  activeConn: ConnView | null;
  /** 在当前标签所在的连接和数据库上新建查询。 */
  onNewQueryActive: () => void;
  /** 打开保存的查询。 */
  onOpenSaved: (conn: ConnView, query: SavedQueryInfo) => void;
  /** name：在对象列表里选中这张表或视图。 */
  onOpenObjects: (conn: ConnView, database: string, schema: string, name?: string) => void;
  onOpenServer: (conn: ConnView) => void;
  /** 打开用户和权限页。 */
  onOpenUsers: (conn: ConnView) => void;
  /** 打开定时作业页。 */
  onOpenJobs: (conn: ConnView) => void;
  /** 打开键值数据库的发布订阅页。 */
  onOpenPubSub: (conn: ConnView) => void;
  /** 打开键值数据库的大键分析。 */
  onOpenAnalysis: (conn: ConnView, db: number) => void;
  /** 新建键值数据库的 Lua 脚本标签。 */
  onOpenLua: (conn: ConnView, db: number) => void;
  /** 打开键值数据库的一个键。 */
  onOpenKey: (conn: ConnView, db: number, key: Bytes, type: string) => void;
  /** 打开命令行标签，text 是预先填好的命令。 */
  onOpenConsole: (conn: ConnView, db: number, text?: string) => void;
  /** 搜索引擎：打开索引列表。 */
  onOpenSearchIndices: (conn: ConnView) => void;
  /** 搜索引擎：浏览索引、别名或数据流里的文档。 */
  onOpenSearchDocs: (conn: ConnView, index: string) => void;
  /** 搜索引擎：打开控制台，text 是要追加的请求。 */
  onOpenSearchConsole: (conn: ConnView, text?: string) => void;
  /** 选中的位置变化后调用，没有选中连接时为 null。 */
  onSelect: (target: TreeTarget | null) => void;
  /** 点击一行后调用，信息面板显示它；没有可以显示的信息时为 null。 */
  onFocus: (target: InfoTarget | null) => void;
  /** 宽度（TREE_WIDTH），底部栏左侧跟着一起变。 */
  size: StoredSize;
  /** 隐藏时不卸载，保留展开状态和滚动位置。 */
  hidden?: boolean;
}

type Row =
  | { type: "group"; id: string; depth: number; name: string; count: number }
  | { type: "conn"; id: string; depth: number; conn: ConnView }
  /** 连接下的数据库分组。 */
  | { type: "dbgroup"; id: string; depth: number; conn: ConnView; name: string; count: number }
  /** group：所在的数据库分组，未分组时为空。 */
  | { type: "db"; id: string; depth: number; conn: ConnView; database: string; group: string }
  | { type: "schema"; id: string; depth: number; conn: ConnView; database: string; schema: string }
  | { type: "cat"; id: string; depth: number; conn: ConnView; database: string; schema: string; kind: ObjectKind; count: number }
  | { type: "obj"; id: string; depth: number; conn: ConnView; database: string; schema: string; obj: DbObject }
  /** 保存的查询分类，排在数据库对象的分类后面；有模式的数据库放在模式后面。 */
  | { type: "qcat"; id: string; depth: number; conn: ConnView; database: string; count: number }
  | { type: "query"; id: string; depth: number; conn: ConnView; database: string; query: SavedQueryInfo }
  | { type: "loading"; id: string; depth: number }
  | { type: "empty"; id: string; depth: number }
  /** 键值数据库：按分隔符分组的文件夹，prefix 含末尾的分隔符。 */
  | { type: "kvfolder"; id: string; depth: number; conn: ConnView; database: string; prefix: string; name: string; count: number }
  | { type: "kvkey"; id: string; depth: number; conn: ConnView; database: string; entry: KeyEntry; name: string }
  /** 数据库下第一行的键搜索框。 */
  | { type: "kvsearch"; id: string; depth: number; conn: ConnView; database: string; scan: KvScan }
  /** 扫描进度：已加载的键数、加载更多、停止。 */
  | { type: "kvmore"; id: string; depth: number; conn: ConnView; database: string; scan: KvScan }
  /** 一个文件夹下的键太多，没有全部列出。 */
  | { type: "kvlimit"; id: string; depth: number; conn: ConnView; database: string; count: number }
  /** 搜索引擎连接下的分类，database 总是空的。 */
  | { type: "scat"; id: string; depth: number; conn: ConnView; database: string; kind: SearchCat; count: number }
  | { type: "sidx"; id: string; depth: number; conn: ConnView; database: string; index: IndexInfo }
  | { type: "salias"; id: string; depth: number; conn: ConnView; database: string; alias: AliasInfo }
  | { type: "sstream"; id: string; depth: number; conn: ConnView; database: string; stream: DataStreamInfo };

type SearchCat = "index" | "alias" | "stream";
/** 显示隐藏索引的连接。 */
const SEARCH_HIDDEN_KEY = "tree.searchHidden";

/** 一个文件夹下最多列出的键数，其余的用筛选查找。 */
const KEYS_PER_FOLDER = 50_000;
/** 行数超过这么多时只渲染可见的行。 */
const VIRTUAL_ROWS = 300;
/** 可见范围上下多渲染的行数。 */
const OVERSCAN = 20;
/** 键按列表显示（不分组）的连接。 */
const KV_LIST_KEY = "tree.kvList";
/** 键值连接在下拉框里选中的数据库，按连接 ID 记住。 */
const KV_DB_KEY = "tree.kvDb";

function loadKvDb(): Record<string, string> {
  try {
    const v = JSON.parse(localStorage.getItem(KV_DB_KEY) ?? "{}") as unknown;
    if (!v || typeof v !== "object" || Array.isArray(v)) return {};
    return Object.fromEntries(Object.entries(v).filter((e): e is [string, string] => typeof e[1] === "string"));
  } catch {
    return {};
  }
}

function loadKvList(key = KV_LIST_KEY): Set<string> {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? "[]") as unknown;
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}
const byName = <T extends { name: string }>(a: T, b: T) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);

export const TREE_WIDTH: SizeSpec = { key: "tree.width", initial: 0.22, min: 0.1, max: 0.5 };
const EXPANDED_KEY = "tree.expanded";

const nodeId = (...parts: string[]) => parts.join("\u0000");

/** 拖动连接或分组：按下后移动超过几像素才开始。 */
const DRAG_THRESHOLD = 4;

type DragItem =
  | { type: "conn"; id: string }
  | { type: "group"; name: string }
  | { type: "db"; connId: string; database: string }
  | { type: "dbgroup"; connId: string; name: string };
/** 放下的位置：某一行的上方、下方、分组里，或列表末尾（未分组）。 */
type DropAt = { rowId: string; pos: "before" | "after" | "into" } | { rowId: null; pos: "end" };

/** 按分组顺序稳定排序，保证调整组内顺序时分组之间的先后不变；未分组的排在最后。 */
function sortByGroup(ids: string[], groupOf: (id: string) => string, groups: string[]): string[] {
  const rank = (id: string) => {
    const i = groups.indexOf(groupOf(id));
    return i < 0 ? groups.length : i;
  };
  return ids.map((id, i) => ({ id, i, r: rank(id) })).sort((a, b) => a.r - b.r || a.i - b.i).map((x) => x.id);
}

/** 没有对象时也显示的分类：能在右键菜单里新建的对象。 */
function defaultKind(c: ConnView, kind: ObjectKind) {
  if (kind === "table" || kind === "view") return true;
  if (kind === "function" || kind === "procedure") return c.caps.routines;
  if (kind === "trigger") return c.caps.triggerEdit;
  if (kind === "sequence") return c.caps.sequenceEdit;
  if (kind === "event") return c.caps.events;
  return kind !== "materializedView" && kind !== "dictionary" && kindSupported(c.caps, kind);
}

/** 菜单里的一组：第一项上方加分隔线。 */
const grouped = (items: MenuItem[]): MenuItem[] => items.map((x, i) => (i === 0 ? { ...x, divider: true } : x));

const dbGroupId = (connId: string, name: string) => nodeId(`h${connId}`, name);
/** 只记住连接分组和数据库分组的展开状态，连接重启后都是关闭的。 */
const remembered = (id: string) => id.startsWith("g") || id.startsWith("h");

function loadExpanded(): Set<string> {
  try {
    const v = JSON.parse(localStorage.getItem(EXPANDED_KEY) ?? "[]") as unknown;
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && remembered(x)) : []);
  } catch {
    return new Set();
  }
}

/** 左侧的对象树：分组 → 连接 → 数据库 → 模式 → 对象分类 → 对象。 */
export default function ObjectTree({
  onOpenTable,
  onNewQuery,
  activeConn,
  onNewQueryActive,
  onOpenSaved,
  onOpenObjects,
  onOpenServer,
  onOpenUsers,
  onOpenJobs,
  onOpenPubSub,
  onOpenAnalysis,
  onOpenLua,
  onOpenKey,
  onOpenConsole,
  onOpenSearchIndices,
  onOpenSearchDocs,
  onOpenSearchConsole,
  onSelect,
  onFocus,
  size,
  hidden,
}: Props) {
  const { t, tx } = useI18n();
  const toast = useToast();
  const { conns, loaded, move, reorder, setDbGroups } = useConns();
  const db = useDb();
  const kv = useKv();
  const saved = useSavedQueries();
  const [kvTask, setKvTask] = useState<KvTask | null>(null);
  const [queryTask, setQueryTask] = useState<SavedQueryTask | null>(null);
  const [droppingQuery, setDroppingQuery] = useState<SavedQueryInfo | null>(null);
  /** 分组好的键，扫描结果变化后重新分组。 */
  const keyTrees = useRef(new Map<string, { keys: KeyEntry[]; version: number; sep: string; tree: KeyNode }>());
  const keyTree = (k: string, s: KvScan, sep: string) => {
    const hit = keyTrees.current.get(k);
    if (hit && hit.keys === s.keys && hit.version === s.version && hit.sep === sep) return hit.tree;
    const tree = buildKeyTree(s.keys, bytesLabel, sep);
    keyTrees.current.set(k, { keys: s.keys, version: s.version, sep, tree });
    return tree;
  };
  /** 列表显示时按名称排好的键。 */
  const keyLists = useRef(new Map<string, { keys: KeyEntry[]; version: number; list: { entry: KeyEntry; name: string }[] }>());
  const keyList = (k: string, s: KvScan) => {
    const hit = keyLists.current.get(k);
    if (hit && hit.keys === s.keys && hit.version === s.version) return hit.list;
    const list = s.keys.map((entry) => ({ entry, name: bytesLabel(entry.key) })).sort(byName);
    keyLists.current.set(k, { keys: s.keys, version: s.version, list });
    return list;
  };
  const [kvList, setKvList] = useState(loadKvList);
  const toggleKvList = (connId: string) =>
    setKvList((cur) => {
      const next = new Set(cur);
      if (!next.delete(connId)) next.add(connId);
      localStorage.setItem(KV_LIST_KEY, JSON.stringify([...next]));
      return next;
    });
  const isKv = (c: ConnView) => c.caps.model === "keyValue";
  const isSearch = (c: ConnView) => c.caps.model === "search";
  const search = useSearchStore();
  const [searchTask, setSearchTask] = useState<SearchTask | null>(null);
  const [searchHidden, setSearchHidden] = useState(() => loadKvList(SEARCH_HIDDEN_KEY));
  const toggleSearchHidden = (connId: string) =>
    setSearchHidden((cur) => {
      const next = new Set(cur);
      if (!next.delete(connId)) next.add(connId);
      localStorage.setItem(SEARCH_HIDDEN_KEY, JSON.stringify([...next]));
      return next;
    });
  const loadIndices = (connId: string, force = false) => searchStore.loadIndices(connId, force).catch(toast.error);
  const [kvDb, setKvDb] = useState(loadKvDb);
  /** 键值连接当前显示的数据库：上次选的，没有时用连接设置的默认数据库，再没有就是第一个。 */
  const kvDbOf = (c: ConnView, databases: string[]) => {
    for (const d of [kvDb[c.id], c.database]) if (d && databases.includes(d)) return d;
    return databases[0] ?? "0";
  };
  const pickKvDb = (c: ConnView, database: string) =>
    setKvDb((cur) => {
      const next = { ...cur, [c.id]: database };
      localStorage.setItem(KV_DB_KEY, JSON.stringify(next));
      return next;
    });
  const actions = useObjectActions();
  const [q, setQ] = useState("");
  const [expanded, setExpanded] = useState(loadExpanded);
  /** 默认展开的节点（表、视图分类和打开后的连接）中被手动折叠的。 */
  const [folded, setFolded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const [editor, setEditor] = useState<{ open: boolean; conn: ConnView | null; group?: string }>({ open: false, conn: null });
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; row: Row | null } | null>(null);
  const [deleting, setDeleting] = useState<ConnView | null>(null);
  /** 正在选择可插拔数据库的连接。 */
  const [pdbConn, setPdbConn] = useState<ConnView | null>(null);
  const [backup, setBackup] = useState<BackupTask | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const [importResult, setImportResult] = useState<ImportOutcome | null>(null);
  const [width, setWidth, commitWidth] = size;
  const [storedGroups, setStoredGroups] = useState(loadGroups);
  const [groupOrder, setGroupOrder] = useState(loadGroupOrder);
  /** 正在填名称的分组：连接分组，或某个连接下新建（move：建好后移进去的数据库）、重命名的数据库分组。 */
  const [naming, setNaming] = useState<{ type: "conn" } | { type: "db"; connId: string; rename?: string; move?: string } | null>(null);
  const [groupName, setGroupName] = useState("");
  const [groupError, setGroupError] = useState("");
  const [droppingGroup, setDroppingGroup] = useState<{ connId: string; name: string; count: number } | null>(null);
  const groupNames = useMemo(() => sortGroups(conns, storedGroups, groupOrder), [conns, storedGroups, groupOrder]);
  /** 有连接的分组；其余的是显式新建、还没有连接的。 */
  const usedGroups = useMemo(() => new Set(conns.map((c) => c.group ?? "")), [conns]);

  const saveOrder = (order: string[]) => {
    setGroupOrder(order);
    saveGroupOrder(order);
  };

  // 新建的分组放在最后（未分组的连接之前），展开并滚动到能看见。
  const addGroup = (name: string) => {
    const next = [...storedGroups.filter((g) => g !== name), name];
    setStoredGroups(next);
    saveGroups(next);
    saveOrder([...groupNames.filter((g) => g !== name), name]);
    setOpen(`g${name}`, true);
    requestAnimationFrame(() => listRef.current?.querySelector(`[data-row="${CSS.escape(`g${name}`)}"]`)?.scrollIntoView({ block: "nearest" }));
  };

  const removeGroup = (name: string) => {
    const next = storedGroups.filter((g) => g !== name);
    setStoredGroups(next);
    saveGroups(next);
    if (groupOrder.includes(name)) saveOrder(groupOrder.filter((g) => g !== name));
  };

  const askGroup = (task: NonNullable<typeof naming> = { type: "conn" }) => {
    setGroupName(task.type === "db" ? (task.rename ?? "") : "");
    setGroupError("");
    setNaming(task);
  };

  const submitGroup = () => {
    if (!naming) return;
    const name = groupName.trim();
    if (!name) return setGroupError(t("conn.groupRequired"));
    if (naming.type === "conn") {
      if (groupNames.includes(name)) return setGroupError(t("conn.groupExists"));
      addGroup(name);
    } else if (name !== naming.rename) {
      if (dbGroupsOf(naming.connId).some((g) => g.name === name)) return setGroupError(t("conn.groupExists"));
      if (naming.rename !== undefined) renameDbGroup(naming.connId, naming.rename, name);
      else addDbGroup(naming.connId, name, naming.move);
    }
    setNaming(null);
  };

  // ---------- 数据库分组 ----------

  const dbGroupsOf = (connId: string) => conns.find((c) => c.id === connId)?.dbGroups ?? [];

  /** 把数据库移到分组里，group 为空时移出分组。 */
  const moveDb = (connId: string, database: string, group: string) => {
    const groups = dbGroupsOf(connId);
    if ((groups.find((g) => g.databases?.includes(database))?.name ?? "") === group) return;
    setDbGroups(
      connId,
      groups.map((g) => ({ ...g, databases: [...(g.databases ?? []).filter((d) => d !== database), ...(g.name === group ? [database] : [])] })),
    );
    if (group) setOpen(dbGroupId(connId, group), true);
  };

  /** 新建的分组放在最后并展开；database 不为空时把它移进去。 */
  const addDbGroup = (connId: string, name: string, database?: string) => {
    const groups = dbGroupsOf(connId).map((g) => (database ? { ...g, databases: g.databases?.filter((d) => d !== database) } : g));
    setDbGroups(connId, [...groups, { name, databases: database ? [database] : [] }]);
    setOpen(dbGroupId(connId, name), true);
  };

  const renameDbGroup = (connId: string, from: string, to: string) => {
    setDbGroups(connId, dbGroupsOf(connId).map((g) => (g.name === from ? { ...g, name: to } : g)));
    if (expanded.has(dbGroupId(connId, from))) {
      setOpen(dbGroupId(connId, from), false);
      setOpen(dbGroupId(connId, to), true);
    }
  };

  const removeDbGroup = (connId: string, name: string) => {
    setDbGroups(connId, dbGroupsOf(connId).filter((g) => g.name !== name));
    setOpen(dbGroupId(connId, name), false);
  };

  const setOpen = (id: string, open: boolean) =>
    setExpanded((cur) => {
      if (cur.has(id) === open) return cur;
      const next = new Set(cur);
      if (open) next.add(id);
      else next.delete(id);
      localStorage.setItem(EXPANDED_KEY, JSON.stringify([...next].filter(remembered)));
      return next;
    });

  const toggleFolded = (id: string) =>
    setFolded((cur) => {
      const next = new Set(cur);
      if (!next.delete(id)) next.add(id);
      return next;
    });

  const run = async (fn: () => Promise<unknown>, ok?: string) => {
    try {
      await fn();
      if (ok) toast.success(ok);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 展开节点时读取下一层。 */
  const loadChildren = (row: Row) => {
    if (row.type === "conn" && isSearch(row.conn)) return void loadIndices(row.conn.id);
    if (row.type === "conn" && !row.conn.caps.databases) db.loadObjects(row.conn.id, "main", "");
    if (row.type === "db") {
      if (isKv(row.conn)) {
        if (!kv.scanOf(row.conn.id, Number(row.database))) kv.load(row.conn.id, Number(row.database), "first");
      } else if (row.conn.caps.schemas) db.loadSchemas(row.conn.id, row.database);
      else db.loadObjects(row.conn.id, row.database, "");
    }
    if (row.type === "schema") db.loadObjects(row.conn.id, row.database, row.schema);
  };

  const openConn = async (c: ConnView) => {
    const info = await db.open(c.id);
    if (!info) return;
    setOpen(`c${c.id}`, true);
    if (isKv(c)) {
      kv.loadCounts(c.id);
      return;
    }
    if (isSearch(c)) {
      loadIndices(c.id);
      return;
    }
    if (!c.caps.databases) db.loadObjects(c.id, "main", "");
    // 设置了默认数据库时直接展开它。
    if (c.caps.databases && c.database && info.databases.includes(c.database)) {
      void openDb(c, c.database);
    }
  };

  /** 打开选择的可插拔数据库：它的连接可能离得远或在折叠的分组里，选中并滚动到能看见。 */
  const openPdb = async (c: ConnView) => {
    const id = `c${c.id}`;
    if (c.group) setOpen(`g${c.group}`, true);
    setSelected(id);
    onFocus({ type: "conn", connId: c.id });
    await openConn(c);
    requestAnimationFrame(() => listRef.current?.querySelector(`[data-row="${CSS.escape(id)}"]`)?.scrollIntoView({ block: "center" }));
  };

  /** 数据库是不是打开着；不能单独打开、关闭的（Redis）总是打开。 */
  const isDbOpen = (c: ConnView, database: string) => !hasDatabases(c) || db.openDbs.has(cacheKey(c.id, database));

  /** 打开数据库并展开；list 为 true 时在中间显示它的对象列表。 */
  const openDb = async (c: ConnView, database: string, list = false) => {
    const id = nodeId(`d${c.id}`, database);
    setOpen(id, true);
    if (!(await db.openDatabase(c.id, database))) return setOpen(id, false);
    // 等待期间选中了别的行，就不再切换中间和右侧的内容。
    if (selectedRef.current !== id) return;
    onFocus({ type: "database", connId: c.id, database, schema: "" });
    if (list && !c.caps.schemas) onOpenObjects(c, database, "");
  };

  // 关闭数据库或连接后折叠它下面的节点，再次打开时从头展开。
  useEffect(() => {
    const collapse = (id: string, database?: string) => {
      const prefixes = ["d", "s"].map((k) => (database === undefined ? nodeId(k + id, "") : nodeId(k + id, database, "")));
      setExpanded((cur) => new Set([...cur].filter((x) => !prefixes.some((p) => (x + "\u0000").startsWith(p)))));
    };
    const offs = [db.onDatabaseClosed(collapse), db.onClosed((id) => collapse(id))];
    return () => offs.forEach((off) => off());
  }, []);

  // 展开的键值连接读取下拉框里选中的数据库的键。
  useEffect(() => {
    for (const c of conns) {
      const st = db.states[c.id];
      if (!isKv(c) || st?.status !== "open" || !st.info || !expanded.has(`c${c.id}`)) continue;
      const n = Number(kvDbOf(c, st.info.databases));
      if (!kv.scanOf(c.id, n)) kv.load(c.id, n, "first");
    }
  }, [conns, db.states, expanded, kvDb, kv.scans]);

  // 打开的关系型数据库和搜索引擎连接读取一次保存的查询。
  useEffect(() => {
    for (const c of conns) if ((c.caps.model === "sql" || isSearch(c)) && db.states[c.id]?.status === "open") savedQueries.load(c.id);
  }, [conns, db.states]);

  // 展开着的搜索引擎连接缓存被清掉后（例如刷新）重新读取索引列表。
  useEffect(() => {
    for (const c of conns) {
      if (!isSearch(c) || db.states[c.id]?.status !== "open" || !expanded.has(`c${c.id}`)) continue;
      if (!search.lists[c.id] && !search.loading[c.id] && !search.errors[c.id]) loadIndices(c.id);
    }
  }, [conns, db.states, expanded, search]);

  const toggle = (row: Row) => {
    if (row.type === "group") return setOpen(row.id, !expanded.has(row.id));
    if (row.type === "cat" || row.type === "qcat" || row.type === "scat") return toggleFolded(row.id);
    if (row.type === "conn" && db.states[row.conn.id]?.status !== "open") {
      openConn(row.conn);
      return;
    }
    if (row.type === "db" && !isDbOpen(row.conn, row.database)) return void openDb(row.conn, row.database);
    const open = !expanded.has(row.id);
    setOpen(row.id, open);
    if (open) loadChildren(row);
  };

  const qn = q.trim().toLowerCase().replace(/\s+/g, " ");
  const words = useMemo(() => (qn ? qn.split(" ") : []), [qn]);
  const hl = (text: string) => <Highlight text={text} words={words} />;
  const rows = useMemo(() => {
    const out: Row[] = [];
    // 空格分开的几个关键字都出现在名称里就算匹配，顺序不限。
    const match = (v: string) => {
      const s = v.toLowerCase();
      return words.every((w) => s.includes(w));
    };
    const matchConn = (c: ConnView) => match(`${c.name} ${connAddress(c)}`);
    const matchObj = (o: { name: string }) => match(o.name);
    // Redis 的库名是编号，不按名称匹配。
    const matchDb = (c: ConnView, database: string) => !isKv(c) && match(database);
    const dbGroups = (c: ConnView) => (hasDatabases(c) ? (c.dbGroups ?? []) : []);

    /** 已读取的对象、保存的查询或 Redis 键里有匹配项的数据库。 */
    const hitDbs = (c: ConnView) => {
      const out = new Set<string>();
      if (!qn) return out;
      const mine = c.id + "\u0000";
      for (const [k, list] of Object.entries(db.objects)) if (k.startsWith(mine) && list.some(matchObj)) out.add(k.split("\u0000")[1]);
      for (const q of saved[c.id] ?? []) if (matchObj(q)) out.add(q.database);
      // 键值连接只看下拉框里选中的数据库。
      const dbs = db.states[c.id]?.info?.databases;
      const shown = isKv(c) && dbs ? kvDbOf(c, dbs) : null;
      for (const [k, s] of Object.entries(kv.scans)) {
        const d = k.split("\u0000")[1];
        if (k.startsWith(mine) && (shown === null || d === shown) && s.keys.some((e) => match(bytesLabel(e.key)))) out.add(d);
      }
      return out;
    };
    const hits = new Map(conns.map((c) => [c.id, hitDbs(c)]));
    /** 搜索时连接下有匹配的数据库、数据库分组或对象。 */
    const found = (c: ConnView) => {
      if (!qn) return false;
      if (isSearch(c)) {
        const list = search.lists[c.id];
        return (
          (!!list && (list.indices.some(matchObj) || list.aliases.some(matchObj) || list.dataStreams.some(matchObj))) ||
          (saved[c.id] ?? []).some(matchObj)
        );
      }
      if (hits.get(c.id)!.size) return true;
      const st = db.states[c.id];
      if (st?.status !== "open" || !st.info) return false;
      return st.info.databases.some((d) => matchDb(c, d)) || dbGroups(c).some((g) => match(g.name));
    };

    const pushQueries = (c: ConnView, database: string, depth: number, all: boolean) => {
      const items = (saved[c.id] ?? []).filter((q) => q.database === database && (all || matchObj(q)));
      if (!all && !items.length) return;
      const id = nodeId(`q${c.id}`, database);
      out.push({ type: "qcat", id, depth, conn: c, database, count: items.length });
      if (folded.has(id) && !qn) return;
      for (const query of items) out.push({ type: "query", id: nodeId(`u${c.id}`, query.id), depth: depth + 1, conn: c, database, query });
    };

    const pushObjects = (c: ConnView, database: string, schema: string, depth: number, all: boolean) => {
      const key = cacheKey(c.id, database, schema);
      const list = db.objects[key];
      if (!list) {
        if (db.loading[key]) out.push({ type: "loading", id: `l${key}`, depth });
        return;
      }
      for (const kind of OBJECT_KINDS) {
        const items = list.filter((o) => o.kind === kind && (all || matchObj(o)));
        if (items.length === 0 && (!all || !defaultKind(c, kind))) continue;
        const id = nodeId(`k${c.id}`, database, schema, kind);
        out.push({ type: "cat", id, depth, conn: c, database, schema, kind, count: items.length });
        if (folded.has(id) && !qn) continue;
        for (const obj of items) out.push({ type: "obj", id: nodeId(`o${c.id}`, database, schema, objId(obj)), depth: depth + 1, conn: c, database, schema, obj });
      }
      if (!c.caps.schemas) pushQueries(c, database, depth, all);
    };

    const pushKeys = (c: ConnView, database: string, depth: number, all: boolean) => {
      const sk = scanKey(c.id, Number(database));
      const scan = kv.scans[sk];
      if (!scan) return;
      out.push({ type: "kvsearch", id: `r${sk}`, depth, conn: c, database, scan });
      const pushList = (keys: { entry: KeyEntry; name: string }[], depth: number, limitId: string) => {
        for (const k of keys.slice(0, KEYS_PER_FOLDER))
          out.push({ type: "kvkey", id: nodeId(`y${c.id}`, database, bytesId(k.entry.key)), depth, conn: c, database, entry: k.entry, name: k.name });
        if (keys.length > KEYS_PER_FOLDER) out.push({ type: "kvlimit", id: limitId, depth, conn: c, database, count: keys.length - KEYS_PER_FOLDER });
      };
      // 搜索时只列出名称匹配的键，照样按分隔符分组，文件夹都展开。
      const hits = all ? null : scan.keys.filter((e) => match(bytesLabel(e.key)));
      if (kvList.has(c.id)) {
        pushList(hits ? hits.map((entry) => ({ entry, name: bytesLabel(entry.key) })).sort(byName) : keyList(sk, scan), depth, `z${sk}`);
      } else {
        const sep = kvConfig(c).separator;
        const walk = (node: KeyNode, prefix: string, depth: number) => {
          for (const [name, child] of node.folders) {
            const p = prefix + name + sep;
            const fid = nodeId(`f${c.id}`, database, p);
            out.push({ type: "kvfolder", id: fid, depth, conn: c, database, prefix: p, name, count: child.count });
            if (hits || expanded.has(fid)) walk(child, p, depth + 1);
          }
          pushList(node.keys, depth, nodeId(`z${c.id}`, database, prefix));
        };
        walk(hits ? buildKeyTree(hits, bytesLabel, sep) : keyTree(sk, scan, sep), "", depth);
      }
      out.push({ type: "kvmore", id: `m${sk}`, depth, conn: c, database, scan });
    };

    /** 搜索引擎：索引、别名、数据流三个分类和保存的查询。 */
    const pushSearch = (c: ConnView, depth: number, all: boolean) => {
      const list = search.lists[c.id];
      if (!list) {
        if (search.loading[c.id]) out.push({ type: "loading", id: `l${c.id}`, depth });
        else if (qn) pushQueries(c, "main", depth, all);
        return;
      }
      const cat = (kind: SearchCat, count: number) => {
        const id = nodeId(`k${c.id}`, kind);
        out.push({ type: "scat", id, depth, conn: c, database: "", kind, count });
        return !folded.has(id) || !!qn;
      };
      const showHidden = searchHidden.has(c.id);
      const indices = list.indices.filter((i) => (showHidden || !i.hidden) && (all || matchObj(i))).sort(byName);
      if ((all || indices.length) && cat("index", indices.length))
        for (const index of indices) out.push({ type: "sidx", id: nodeId(`i${c.id}`, index.name), depth: depth + 1, conn: c, database: "", index });
      const aliases = list.aliases.filter((a) => all || matchObj(a)).sort(byName);
      if ((all || aliases.length) && cat("alias", aliases.length))
        for (const alias of aliases) out.push({ type: "salias", id: nodeId(`a${c.id}`, alias.name), depth: depth + 1, conn: c, database: "", alias });
      const streams = list.dataStreams.filter((s) => (showHidden || !s.hidden) && (all || matchObj(s))).sort(byName);
      if (db.states[c.id]?.info?.search?.features.dataStreams && (all || streams.length) && cat("stream", streams.length))
        for (const stream of streams) out.push({ type: "sstream", id: nodeId(`t${c.id}`, stream.name), depth: depth + 1, conn: c, database: "", stream });
      pushQueries(c, "main", depth, all);
    };

    const pushConn = (c: ConnView, depth: number) => {
      const st = db.states[c.id];
      const id = `c${c.id}`;
      out.push({ type: "conn", id, depth, conn: c });
      if (st?.status !== "open" || !st.info) return;
      // 搜索到连接下的数据库或对象时，连接折叠着也列出来。
      const inside = found(c);
      if (!expanded.has(id) && !inside) return;
      if (isSearch(c)) return pushSearch(c, depth + 1, !qn || (matchConn(c) && !inside));
      if (!c.caps.databases) return pushObjects(c, "main", "", depth + 1, matchConn(c));
      const hit = hits.get(c.id)!;
      // 搜索时只列出名称匹配或里面有匹配项的数据库；连接名匹配而里面没有匹配项时全部列出。
      const showAll = !qn || (matchConn(c) && !inside);
      // 键值连接只有一行选择数据库的下拉框，下面是选中的数据库里的键。
      if (isKv(c)) {
        const database = kvDbOf(c, st.info.databases);
        out.push({ type: "db", id: nodeId(`d${c.id}`, database), depth: depth + 1, conn: c, database, group: "" });
        return pushKeys(c, database, depth + 1, showAll);
      }
      const pushDb = (database: string, group: string, depth: number, inherited: boolean) => {
        const all = inherited || matchDb(c, database);
        if (!all && !hit.has(database)) return;
        const did = nodeId(`d${c.id}`, database);
        out.push({ type: "db", id: did, depth, conn: c, database, group });
        if (!(expanded.has(did) && isDbOpen(c, database)) && (all || !qn)) return;
        if (isKv(c)) return pushKeys(c, database, depth + 1, all);
        if (!c.caps.schemas) return pushObjects(c, database, "", depth + 1, all);
        const skey = cacheKey(c.id, database);
        const schemas = db.schemas[skey];
        if (!schemas) {
          if (db.loading[skey]) out.push({ type: "loading", id: `l${skey}`, depth: depth + 1 });
          return;
        }
        for (const schema of schemas) {
          const schemaAll = all || match(schema);
          const schemaHit = !schemaAll && !!db.objects[cacheKey(c.id, database, schema)]?.some(matchObj);
          if (!schemaAll && !schemaHit) continue;
          const sid = nodeId(`s${c.id}`, database, schema);
          out.push({ type: "schema", id: sid, depth: depth + 1, conn: c, database, schema });
          if (expanded.has(sid) || schemaHit) pushObjects(c, database, schema, depth + 2, schemaAll);
        }
        pushQueries(c, database, depth + 1, all);
      };
      // 数据库分组在前，组里的数据库按服务器返回的顺序；未分组的排在后面。系统库都排在最后。
      const databases = systemLast(c.caps, st.info.databases);
      const groups = dbGroups(c);
      const groupOf = new Map<string, string>();
      for (const g of groups) for (const d of g.databases ?? []) groupOf.set(d, g.name);
      for (const g of groups) {
        const groupAll = showAll || match(g.name);
        const list = databases.filter((d) => groupOf.get(d) === g.name && (groupAll || matchDb(c, d) || hit.has(d)));
        if (!list.length && qn && !match(g.name)) continue;
        const gid = dbGroupId(c.id, g.name);
        out.push({ type: "dbgroup", id: gid, depth: depth + 1, conn: c, name: g.name, count: list.length });
        if (!expanded.has(gid) && !qn) continue;
        for (const d of list) pushDb(d, g.name, depth + 2, groupAll);
      }
      for (const d of databases) if (!groupOf.has(d)) pushDb(d, "", depth + 1, showAll);
    };

    // 搜索时连接名匹配，或者连接下有匹配的数据库、对象，都显示出来。
    const visible = conns.filter((c) => matchConn(c) || found(c));
    const groups = new Map<string, ConnView[]>();
    for (const c of visible) {
      const g = c.group ?? "";
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g)!.push(c);
    }
    // 显式新建的分组没有连接时也显示，搜索时按分组名匹配。
    for (const g of groupNames) {
      const list = groups.get(g) ?? [];
      if (!list.length && (usedGroups.has(g) || (qn && !match(g)))) continue;
      const id = `g${g}`;
      out.push({ type: "group", id, depth: 0, name: g, count: list.length });
      if (!expanded.has(id) && !qn) continue;
      for (const c of list) pushConn(c, 1);
    }
    for (const c of groups.get("") ?? []) pushConn(c, 0);
    return out;
  }, [conns, groupNames, usedGroups, db.states, db.openDbs, db.objects, db.schemas, db.loading, kv.scans, saved, expanded, folded, qn, words, kvList, kvDb, search, searchHidden]);
  /** 下面紧跟着子节点的行：搜索时没展开也会列出匹配的子节点，箭头按展开显示。 */
  const shownParents = useMemo(() => new Set(rows.filter((r, i) => (rows[i + 1]?.depth ?? -1) > r.depth).map((r) => r.id)), [rows]);

  const target = (row: Row | null): TreeTarget | null => {
    if (!row || row.type === "group" || row.type === "loading" || row.type === "empty") return null;
    const info = db.states[row.conn.id]?.info;
    const database =
      row.type === "conn" && isKv(row.conn) && info
        ? kvDbOf(row.conn, info.databases)
        : row.type === "conn" || row.type === "dbgroup"
          ? (info?.database ?? row.conn.database ?? "")
          : row.database;
    return { connId: row.conn.id, database, schema: "schema" in row ? row.schema : "" };
  };
  const selectedRow = rows.find((r) => r.id === selected) ?? null;
  const queryConn =
    activeConn ?? (selectedRow && selectedRow.type !== "group" && selectedRow.type !== "loading" && selectedRow.type !== "empty" ? selectedRow.conn : null);
  const queryKv = !!queryConn && isKv(queryConn);
  const queryLabel = queryKv ? "kv.console.new" : "query.new";
  const selTarget = target(selectedRow);
  const selectRef = useRef(onSelect);
  selectRef.current = onSelect;
  useEffect(() => {
    selectRef.current(selTarget);
  }, [selTarget?.connId, selTarget?.database, selTarget?.schema]);
  /** 连接和没打开的数据库显示连接信息；数据库、模式和分类显示所在数据库（模式）的信息；没有数据库一层的连接显示它唯一的数据库。Redis 只显示连接信息。 */
  const infoTarget = (row: Row): InfoTarget | null => {
    if (row.type === "group" || row.type === "loading" || row.type === "empty") return null;
    const connId = row.conn.id;
    if (isKv(row.conn)) return row.type === "conn" || row.type === "db" ? { type: "conn", connId } : null;
    if (isSearch(row.conn)) {
      if (row.type === "sidx") return { type: "search", connId, kind: "index", name: row.index.name };
      if (row.type === "salias") return { type: "search", connId, kind: "alias", name: row.alias.name };
      if (row.type === "sstream") return { type: "search", connId, kind: "stream", name: row.stream.name };
      return row.type === "conn" ? { type: "conn", connId } : null;
    }
    if (row.type === "dbgroup" || (row.type === "db" && !isDbOpen(row.conn, row.database))) return { type: "conn", connId };
    if (row.type === "obj") return { type: "object", connId, database: row.database, schema: row.schema, obj: objRef(row.obj) };
    if (row.type === "conn") return row.conn.caps.databases ? { type: "conn", connId } : { type: "database", connId, database: "main", schema: "" };
    if (row.type === "db" || row.type === "schema" || row.type === "cat")
      return { type: "database", connId, database: row.database, schema: row.type === "db" ? "" : row.schema };
    if (row.type === "qcat" || row.type === "query") return { type: "database", connId, database: row.database, schema: "" };
    return null;
  };
  const select = (row: Row) => {
    setSelected(row.id);
    onFocus(infoTarget(row));
  };
  /** 单击打开着的数据库、模式、表和视图分类或表、视图时，像 Navicat 一样在中间的对象列表里显示所在数据库的全部表。 */
  const browse = (row: Row) => {
    if (row.type === "group" || row.type === "loading" || row.type === "empty" || isKv(row.conn)) return;
    const c = row.conn;
    if (isSearch(c)) {
      if (row.type === "scat" && row.kind === "index") onOpenSearchIndices(c);
      return;
    }
    if (row.type === "conn") {
      if (!c.caps.databases && db.states[c.id]?.status === "open") onOpenObjects(c, "main", "");
    } else if (row.type === "db") {
      if (!c.caps.schemas && isDbOpen(c, row.database)) onOpenObjects(c, row.database, "");
    } else if (row.type === "schema") onOpenObjects(c, row.database, row.schema);
    else if (row.type === "cat") {
      if (isRelation(row.kind)) onOpenObjects(c, row.database, row.schema);
    } else if (row.type === "obj") {
      if (isRelation(row.obj.kind)) onOpenObjects(c, row.database, row.schema, row.obj.name);
    }
  };

  const newQuery = (row: Row | null) => {
    const tg = target(row);
    const c = tg && conns.find((x) => x.id === tg.connId);
    if (!c || !tg) return;
    const table = row?.type === "obj" && isRelation(row.obj.kind) ? row.obj.name : null;
    onNewQuery(c, tg.database, table === null ? undefined : selectSql(c.kind, tg.database, tg.schema, table));
  };

  const refresh = (row: Row) => {
    if (row.type === "qcat" || row.type === "query") return savedQueries.load(row.conn.id, true);
    if (row.type !== "group" && row.type !== "loading" && row.type !== "empty" && isSearch(row.conn)) return loadIndices(row.conn.id, true);
    if (row.type === "dbgroup") return db.refresh(row.conn.id);
    if (row.type !== "group" && row.type !== "loading" && row.type !== "empty" && isKv(row.conn)) {
      const c = row.conn;
      kv.loadCounts(c.id);
      if (row.type !== "conn") return kv.load(c.id, Number(row.database), "first");
      for (const database of db.states[c.id]?.info?.databases ?? []) if (kv.scanOf(c.id, Number(database))) kv.load(c.id, Number(database), "first");
      return db.refresh(c.id);
    }
    if (row.type === "conn") return db.refresh(row.conn.id);
    if (row.type === "db" && row.conn.caps.schemas) return db.loadSchemas(row.conn.id, row.database, true);
    const tg = target(row);
    if (tg) db.loadObjects(tg.connId, tg.database || "main", tg.schema, true);
  };

  // ---------- 拖动排序 ----------

  const [drag, setDrag] = useState<DragItem | null>(null);
  const [dropAt, setDropAt] = useState<DropAt | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  /** 拖动结束后紧接着的 click 不处理（例如松开在展开按钮上）。 */
  const justDragged = useRef(false);

  /** 列表的滚动位置和高度，行很多时只渲染可见的部分。行高按实际渲染的行测量。 */
  const [view, setView] = useState({ top: 0, height: 0, rowH: 28 });
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const update = () => {
      const r = el.querySelector<HTMLElement>("[data-row]");
      setView((v) => {
        const next = { top: el.scrollTop, height: el.clientHeight, rowH: r?.offsetHeight || v.rowH };
        return next.top === v.top && next.height === v.height && next.rowH === v.rowH ? v : next;
      });
    };
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    el.addEventListener("scroll", update, { passive: true });
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", update);
    };
  }, []);
  const virtual = rows.length > VIRTUAL_ROWS;
  const first = virtual ? Math.max(0, Math.floor(view.top / view.rowH) - OVERSCAN) : 0;
  const last = virtual ? Math.min(rows.length, Math.ceil((view.top + (view.height || 1000)) / view.rowH) + OVERSCAN) : rows.length;

  /** 指针下方可以放下的位置；不能放时返回 null。 */
  const dropTarget = (item: DragItem, x: number, y: number): DropAt | null => {
    const el = document.elementFromPoint(x, y);
    if (!el || !listRef.current?.contains(el)) return null;
    const rowEl = el.closest<HTMLElement>("[data-row]");
    if (!rowEl) return item.type === "conn" ? { rowId: null, pos: "end" } : null;
    const row = rows.find((r) => r.id === rowEl.dataset.row);
    if (!row) return null;
    const rect = rowEl.getBoundingClientRect();
    const upper = y < rect.top + rect.height / 2;
    if (item.type === "group") {
      if (row.type !== "group" || row.name === item.name) return null;
      return { rowId: row.id, pos: upper ? "before" : "after" };
    }
    if (item.type === "dbgroup") {
      if (row.type !== "dbgroup" || row.conn.id !== item.connId || row.name === item.name) return null;
      return { rowId: row.id, pos: upper ? "before" : "after" };
    }
    // 数据库放到分组上移进去，放到连接上移出分组，放到另一个数据库上移到它所在的分组。
    if (item.type === "db") {
      if (row.type === "dbgroup" || row.type === "conn") return row.conn.id === item.connId ? { rowId: row.id, pos: "into" } : null;
      if (row.type !== "db" || row.conn.id !== item.connId) return null;
      return { rowId: row.group ? dbGroupId(row.conn.id, row.group) : `c${row.conn.id}`, pos: "into" };
    }
    if (row.type === "group") return { rowId: row.id, pos: "into" };
    if (row.type !== "conn" || row.conn.id === item.id) return null;
    return { rowId: row.id, pos: upper ? "before" : "after" };
  };

  const drop = (item: DragItem, at: DropAt) => {
    if (item.type === "db" || item.type === "dbgroup") {
      const target = rows.find((r) => r.id === at.rowId);
      if (item.type === "db") {
        if (target?.type === "dbgroup") moveDb(item.connId, item.database, target.name);
        else if (target?.type === "conn") moveDb(item.connId, item.database, "");
        return;
      }
      if (target?.type !== "dbgroup") return;
      const all = dbGroupsOf(item.connId);
      const moving = all.find((g) => g.name === item.name);
      if (!moving) return;
      const next = all.filter((g) => g !== moving);
      next.splice(next.findIndex((g) => g.name === target.name) + (at.pos === "after" ? 1 : 0), 0, moving);
      setDbGroups(item.connId, next);
      return;
    }
    const groups = groupNames;
    const groupOf = new Map(conns.map((c) => [c.id, c.group ?? ""]));
    if (item.type === "group") {
      const target = rows.find((r) => r.id === at.rowId);
      if (target?.type !== "group") return;
      const next = groups.filter((g) => g !== item.name);
      next.splice(next.indexOf(target.name) + (at.pos === "after" ? 1 : 0), 0, item.name);
      saveOrder(next);
      // 连接的保存顺序也按分组排好，导出后再导入时分组的先后不变。
      const ids = sortByGroup(conns.map((c) => c.id), (id) => groupOf.get(id)!, next);
      if (ids.some((id, i) => id !== conns[i].id)) reorder(ids);
      return;
    }
    const ids = conns.map((c) => c.id).filter((id) => id !== item.id);
    let group = "";
    if (at.rowId === null) {
      ids.push(item.id);
    } else {
      const target = rows.find((r) => r.id === at.rowId);
      if (target?.type === "group") {
        group = target.name;
        let last = ids.length - 1;
        while (last >= 0 && groupOf.get(ids[last]) !== group) last--;
        ids.splice(last < 0 ? ids.length : last + 1, 0, item.id);
      } else if (target?.type === "conn") {
        group = target.conn.group ?? "";
        ids.splice(ids.indexOf(target.conn.id) + (at.pos === "after" ? 1 : 0), 0, item.id);
      } else return;
    }
    groupOf.set(item.id, group);
    const sorted = sortByGroup(ids, (id) => groupOf.get(id)!, groups);
    if (sorted.join() === conns.map((c) => c.id).join() && group === (conns.find((c) => c.id === item.id)?.group ?? "")) return;
    move(item.id, group, sorted);
  };

  /** 能拖动的行：连接、分组、可以分组的数据库和数据库分组。 */
  const dragItem = (row: Row): DragItem | null => {
    if (row.type === "conn") return { type: "conn", id: row.conn.id };
    if (row.type === "group") return { type: "group", name: row.name };
    if (row.type === "dbgroup") return { type: "dbgroup", connId: row.conn.id, name: row.name };
    if (row.type === "db" && hasDatabases(row.conn)) return { type: "db", connId: row.conn.id, database: row.database };
    return null;
  };
  const isDragged = (row: Row) => {
    if (!drag) return false;
    if (drag.type === "conn") return row.type === "conn" && row.conn.id === drag.id;
    if (drag.type === "group") return row.type === "group" && row.name === drag.name;
    if (drag.type === "dbgroup") return row.type === "dbgroup" && row.conn.id === drag.connId && row.name === drag.name;
    return row.type === "db" && row.conn.id === drag.connId && row.database === drag.database;
  };

  /** 在可以拖动的行上按下鼠标：移动超过阈值后开始拖动，松开时放下。搜索时不能拖动。 */
  const startDrag = (row: Row, e: React.PointerEvent) => {
    const item = e.button === 0 && !qn ? dragItem(row) : null;
    if (!item) return;
    const sx = e.clientX;
    const sy = e.clientY;
    let active = false;
    let at: DropAt | null = null;
    const onMove = (ev: PointerEvent) => {
      if (!active) {
        if (Math.abs(ev.clientX - sx) + Math.abs(ev.clientY - sy) < DRAG_THRESHOLD) return;
        active = true;
        setDrag(item);
      }
      at = dropTarget(item, ev.clientX, ev.clientY);
      setDropAt(at);
    };
    const end = (commit: boolean) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("keydown", onKey);
      if (active) {
        justDragged.current = true;
        setTimeout(() => (justDragged.current = false));
        if (commit && at) drop(item, at);
      }
      setDrag(null);
      setDropAt(null);
    };
    const onUp = () => end(true);
    const onKey = (ev: KeyboardEvent) => ev.key === "Escape" && end(false);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("keydown", onKey);
  };

  const dropClass = (row: Row) => {
    if (!dropAt || dropAt.rowId !== row.id) return undefined;
    if (dropAt.pos === "into") return "bg-accent/15 ring-1 ring-accent/50 ring-inset";
    return dropAt.pos === "before" ? "shadow-[inset_0_2px_0_var(--color-accent)]" : "shadow-[inset_0_-2px_0_var(--color-accent)]";
  };

  const importBackup = async () => {
    try {
      const path = await connFileApi.pickImport();
      if (path) setBackup({ mode: "import", path });
    } catch (e) {
      setImportResult({ error: e });
    }
  };

  const connFileItems: MenuItem[] = [
    { label: t("backup.exportAll"), icon: <Upload size={14} />, disabled: !conns.length, onClick: () => setBackup({ mode: "export", ids: [] }) },
    { label: t("backup.importMenu"), icon: <Download size={14} />, onClick: importBackup },
    { label: t("backup.importOthersMenu"), icon: <Import size={14} />, onClick: () => setImportOpen(true) },
  ];

  const newConn: MenuItem = { label: t("conn.new"), icon: <Plus size={14} />, onClick: () => setEditor({ open: true, conn: null }) };
  const newGroup: MenuItem = { label: t("conn.newGroup"), icon: <FolderPlus size={14} />, onClick: () => askGroup() };

  const rowMenu = (row: Row | null): MenuItem[] => {
    if (!row) return [newConn, newGroup, ...grouped(connFileItems)];
    if (row.type === "group")
      return [
        { label: t("conn.newInGroup"), icon: <Plus size={14} />, onClick: () => setEditor({ open: true, conn: null, group: row.name }) },
        newGroup,
        ...(usedGroups.has(row.name)
          ? []
          : [{ label: t("conn.deleteGroup"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => removeGroup(row.name) }]),
      ];
    if (row.type === "loading" || row.type === "empty") return [];
    const c = row.conn;
    const newDbGroup: MenuItem = { label: t(c.caps.databasesAreSchemas ? "dbgroup.newSchema" : "dbgroup.new"), icon: <FolderPlus size={14} />, onClick: () => askGroup({ type: "db", connId: c.id }) };
    if (row.type === "dbgroup")
      return [
        newDbGroup,
        { label: t("dbgroup.rename"), icon: <Pencil size={14} />, onClick: () => askGroup({ type: "db", connId: c.id, rename: row.name }) },
        {
          label: t("dbgroup.delete"),
          icon: <Trash2 size={14} />,
          danger: true,
          divider: true,
          onClick: () => (row.count ? setDroppingGroup({ connId: c.id, name: row.name, count: row.count }) : removeDbGroup(c.id, row.name)),
        },
      ];
    const open = db.states[c.id]?.status === "open";
    const ro = !!c.readOnly;
    const query: MenuItem = isKv(c)
      ? { label: t("kv.console.new"), icon: <SquareTerminal size={14} />, onClick: () => newQuery(row) }
      : { label: t("query.new"), icon: <FileCode2 size={14} />, onClick: () => newQuery(row) };
    const reload: MenuItem = { label: t("common.refresh"), icon: <RefreshCw size={14} />, onClick: () => refresh(row) };
    if (isKv(c) && row.type !== "conn") return kvMenu(row, query, reload);
    if (isSearch(c)) return searchMenu(row, reload);
    const objects = (database: string, schema: string): MenuItem => ({
      label: t("objects.open"),
      icon: <LayoutList size={14} />,
      onClick: () => onOpenObjects(c, database, schema),
    });
    const createDatabase: MenuItem = {
      label: t("obj.createDatabase"),
      icon: <DatabaseZap size={14} />,
      divider: true,
      disabled: ro,
      onClick: () => actions.open({ type: "op", target: { conn: c, database: "", schema: "" }, op: { type: "createDatabase", name: "" } }),
    };
    if (row.type === "conn")
      return [
        open
          ? { label: t("conn.close"), icon: <Unplug size={14} />, onClick: () => db.close(c.id) }
          : { label: t("conn.open"), icon: <Plug size={14} />, onClick: () => openConn(c) },
        query,
        ...(open && !c.caps.databases ? [objects("main", "")] : []),
        ...(open ? [reload] : []),
        ...(open && c.caps.databases && !c.caps.databasesAreSchemas && !isKv(c) ? [createDatabase] : []),
        ...(open && hasDatabases(c) ? [newDbGroup] : []),
        ...(open && isKv(c)
          ? [
              { label: t("server.open"), icon: <Activity size={14} />, divider: true, onClick: () => onOpenServer(c) },
              { label: t("kv.pubsub.open"), icon: <Radio size={14} />, onClick: () => onOpenPubSub(c) },
              {
                label: t("kv.flush.allMenu"),
                icon: <Eraser size={14} />,
                divider: true,
                danger: true,
                disabled: ro,
                onClick: () => setKvTask({ type: "flush", conn: c, db: null }),
              },
            ]
          : []),
        ...(open && !isKv(c)
          ? grouped([
              ...(c.caps.users ? [{ label: t("users.open"), icon: <UserCog size={14} />, onClick: () => onOpenUsers(c) }] : []),
              ...((db.states[c.id]?.info?.caps ?? c.caps).jobs ? [{ label: t("jobs.open"), icon: <CalendarClock size={14} />, onClick: () => onOpenJobs(c) }] : []),
              ...(c.caps.containers ? [{ label: t("pdb.menu"), icon: <Boxes size={14} />, onClick: () => setPdbConn(c) }] : []),
              ...actions.transferMenu({ conn: c, database: c.caps.databases ? "" : "main", schema: "" }, !c.caps.databases),
              ...(c.caps.monitor ? [{ label: t("server.open"), icon: <Activity size={14} />, onClick: () => onOpenServer(c) }] : []),
            ])
          : []),
        { label: t("conn.edit"), icon: <Pencil size={14} />, divider: true, onClick: () => setEditor({ open: true, conn: c }) },
        { label: t("conn.duplicate"), icon: <CopyPlus size={14} />, onClick: () => run(() => connApi.duplicate(c.id), t("conn.duplicated")) },
        { label: t("backup.exportOne"), icon: <Upload size={14} />, onClick: () => setBackup({ mode: "export", ids: [c.id] }) },
        { label: t("conn.delete"), icon: <Trash2 size={14} />, danger: true, onClick: () => setDeleting(c) },
        { ...newConn, divider: true },
      ];
    if (row.type === "db") {
      const target = { conn: c, database: row.database, schema: "" };
      const groups = dbGroupsOf(c.id);
      const moveTo: MenuItem = {
        label: t("dbgroup.moveTo"),
        icon: <FolderInput size={14} />,
        divider: true,
        items: [
          ...groups.map((g) => ({ label: g.name, checked: g.name === row.group, onClick: () => moveDb(c.id, row.database, g.name) })),
          {
            label: t("dbgroup.newAndMove"),
            icon: <FolderPlus size={14} />,
            divider: groups.length > 0,
            onClick: () => askGroup({ type: "db", connId: c.id, move: row.database }),
          },
          ...(row.group ? [{ label: t("dbgroup.ungroup"), onClick: () => moveDb(c.id, row.database, "") }] : []),
        ],
      };
      const opened = isDbOpen(c, row.database);
      return [
        ...(!hasDatabases(c)
          ? []
          : [
              opened
                ? { label: t(c.caps.databasesAreSchemas ? "obj.closeSchema" : "obj.closeDatabase"), icon: <Unplug size={14} />, onClick: () => void db.closeDatabase(c.id, row.database) }
                : { label: t(c.caps.databasesAreSchemas ? "obj.openSchema" : "obj.openDatabase"), icon: <Plug size={14} />, onClick: () => void openDb(c, row.database, true) },
            ]),
        query,
        ...(opened && !c.caps.schemas ? [objects(row.database, "")] : []),
        ...(opened ? [reload] : []),
        ...(hasDatabases(c) ? [moveTo] : []),
        ...(opened && c.caps.schemas
          ? [
              {
                label: t("obj.createSchema"),
                icon: <FolderPlus size={14} />,
                divider: true,
                disabled: ro,
                onClick: () => actions.open({ type: "op", target, op: { type: "createSchema", name: "" } }),
              },
            ]
          : []),
        ...grouped(actions.transferMenu(target, !c.caps.schemas, false)),
        ...(c.caps.databasesAreSchemas
          ? []
          : [
              createDatabase,
              {
                label: t("obj.dropDatabase"),
                icon: <Trash2 size={14} />,
                danger: true,
                disabled: ro,
                onClick: () => actions.open({ type: "op", target, op: { type: "dropDatabase", name: row.database } }),
              },
            ]),
      ];
    }
    if (row.type === "schema") {
      const target = { conn: c, database: row.database, schema: row.schema };
      return [
        query,
        objects(row.database, row.schema),
        reload,
        ...grouped(actions.transferMenu(target, true)),
        {
          label: t("obj.createSchema"),
          icon: <FolderPlus size={14} />,
          divider: true,
          disabled: ro,
          onClick: () => actions.open({ type: "op", target, op: { type: "createSchema", name: "" } }),
        },
        {
          label: t("obj.dropSchema"),
          icon: <Trash2 size={14} />,
          danger: true,
          disabled: ro,
          onClick: () => actions.open({ type: "op", target, op: { type: "dropSchema", name: row.schema, cascade: false } }),
        },
      ];
    }
    if (row.type === "cat")
      return [
        query,
        ...(isRelation(row.kind) ? [objects(row.database, row.schema)] : []),
        ...actions.newMenu({ conn: c, database: row.database, schema: row.schema }, row.kind),
        reload,
      ];
    if (row.type === "qcat") return [query, reload];
    if (row.type === "query") {
      const q = row.query;
      return [
        { label: t("savedQuery.open"), icon: <FileCode2 size={14} />, onClick: () => onOpenSaved(c, q) },
        { ...query, icon: <Plus size={14} /> },
        {
          label: t("savedQuery.rename"),
          icon: <Pencil size={14} />,
          divider: true,
          onClick: () => setQueryTask({ title: t("savedQuery.renameTitle"), name: q.name, submit: (name) => savedQueries.rename(q.id, name) }),
        },
        { label: t("savedQuery.delete"), icon: <Trash2 size={14} />, danger: true, onClick: () => setDroppingQuery(q) },
        { ...reload, divider: true },
      ];
    }
    if (row.type === "obj") {
      const target = { conn: c, database: row.database, schema: row.schema };
      const items = actions.objectMenu(target, objRef(row.obj), () => onOpenTable(c, row.database, row.schema, row.obj.name), row.obj.disabled);
      const at = isRelation(row.obj.kind) ? 1 : 0;
      return [...items.slice(0, at), query, ...items.slice(at), { ...reload, divider: true }];
    }
    return [query, reload];
  };

  const searchMenu = (row: Row & { conn: ConnView }, reload: MenuItem): MenuItem[] => {
    const c = row.conn;
    const ro = !!c.readOnly;
    const open = db.states[c.id]?.status === "open";
    const newQueryItem: MenuItem = { label: t("query.new"), icon: <FileCode2 size={14} />, onClick: () => onNewQuery(c, "") };
    const overview: MenuItem = { label: t("search.indices.open"), icon: <LayoutList size={14} />, onClick: () => onOpenSearchIndices(c) };
    const showHidden: MenuItem = { label: t("search.tree.showHidden"), checked: searchHidden.has(c.id), divider: true, onClick: () => toggleSearchHidden(c.id) };
    const named = (name: string): MenuItem[] => [
      { label: t("search.docs.open"), icon: <Table2 size={14} />, onClick: () => onOpenSearchDocs(c, name) },
      { label: t("search.tree.queryInConsole"), icon: <SquareTerminal size={14} />, onClick: () => onOpenSearchConsole(c, searchRequestText(name)) },
      { label: t("search.tree.copyName"), icon: <Copy size={14} />, onClick: () => run(() => writeText(name)) },
    ];
    switch (row.type) {
      case "conn":
        return [
          open
            ? { label: t("conn.close"), icon: <Unplug size={14} />, onClick: () => db.close(c.id) }
            : { label: t("conn.open"), icon: <Plug size={14} />, onClick: () => openConn(c) },
          newQueryItem,
          ...(open ? [overview, reload, { label: t("server.open"), icon: <Activity size={14} />, divider: true, onClick: () => onOpenServer(c) }] : []),
          { label: t("conn.edit"), icon: <Pencil size={14} />, divider: true, onClick: () => setEditor({ open: true, conn: c }) },
          { label: t("conn.duplicate"), icon: <CopyPlus size={14} />, onClick: () => run(() => connApi.duplicate(c.id), t("conn.duplicated")) },
          { label: t("backup.exportOne"), icon: <Upload size={14} />, onClick: () => setBackup({ mode: "export", ids: [c.id] }) },
          { label: t("conn.delete"), icon: <Trash2 size={14} />, danger: true, onClick: () => setDeleting(c) },
          { ...newConn, divider: true },
        ];
      case "scat":
        if (row.kind === "index")
          return [
            overview,
            { label: t("search.index.create"), icon: <Plus size={14} />, disabled: ro, onClick: () => setSearchTask({ type: "createIndex", conn: c }) },
            { label: t("search.transfer.import"), icon: <FileUp size={14} />, disabled: ro, onClick: () => setSearchTask({ type: "importDocs", conn: c }) },
            showHidden,
            { ...reload, divider: true },
          ];
        if (row.kind === "alias")
          return [{ label: t("search.alias.add"), icon: <Plus size={14} />, disabled: ro, onClick: () => setSearchTask({ type: "addAlias", conn: c }) }, reload];
        return [showHidden, { ...reload, divider: true }];
      case "sidx": {
        return [...named(row.index.name), ...indexMenu(t, c, row.index, setSearchTask), { ...reload, divider: true }];
      }
      case "salias":
        return [
          ...named(row.alias.name),
          {
            label: t("search.alias.delete"),
            icon: <Trash2 size={14} />,
            divider: true,
            danger: true,
            disabled: ro,
            onClick: () => setSearchTask({ type: "deleteAlias", conn: c, alias: row.alias }),
          },
          { ...reload, divider: true },
        ];
      case "sstream":
        return [...named(row.stream.name), { ...reload, divider: true }];
      case "qcat":
        return [newQueryItem, reload];
      case "query": {
        const q = row.query;
        return [
          { label: t("savedQuery.open"), icon: <FileCode2 size={14} />, onClick: () => onOpenSaved(c, q) },
          { ...newQueryItem, icon: <Plus size={14} /> },
          {
            label: t("savedQuery.rename"),
            icon: <Pencil size={14} />,
            divider: true,
            onClick: () => setQueryTask({ title: t("savedQuery.renameTitle"), name: q.name, submit: (name) => savedQueries.rename(q.id, name) }),
          },
          { label: t("savedQuery.delete"), icon: <Trash2 size={14} />, danger: true, onClick: () => setDroppingQuery(q) },
          { ...reload, divider: true },
        ];
      }
      default:
        return [reload];
    }
  };

  const kvMenu = (row: Row & { conn: ConnView; database: string }, cli: MenuItem, reload: MenuItem): MenuItem[] => {
    const c = row.conn;
    const n = Number(row.database);
    const ro = !!c.readOnly;
    const scan = kv.scanOf(c.id, n);
    const filtered = !!(scan?.pattern || scan?.type);
    const filter: MenuItem[] = [
      { label: t("kv.filter.menu"), icon: <Filter size={14} />, divider: true, onClick: () => setKvTask({ type: "filter", conn: c, db: n }) },
      ...(filtered ? [{ label: t("kv.filter.clear"), icon: <FilterX size={14} />, onClick: () => kv.setFilter(c.id, n, "", "") }] : []),
    ];
    const newKey: MenuItem = { label: t("kv.newKey.menu"), icon: <Plus size={14} />, disabled: ro, onClick: () => setKvTask({ type: "newKey", conn: c, db: n }) };
    const batch = (action: "delete" | "expire", pattern: string, label: string): MenuItem => ({
      label,
      icon: action === "delete" ? <Trash2 size={14} /> : <Timer size={14} />,
      danger: action === "delete",
      disabled: ro,
      onClick: () => setKvTask({ type: "batch", conn: c, db: n, action, pattern, keyType: scan?.type ?? "" }),
    });
    if (row.type === "db")
      return [
        cli,
        { label: t("kv.lua.new"), icon: <ScrollText size={14} />, onClick: () => onOpenLua(c, n) },
        newKey,
        ...filter,
        { ...batch("expire", scan?.pattern ?? "", t("kv.batch.expireMenu")), divider: true },
        batch("delete", scan?.pattern ?? "", t("kv.batch.deleteMenu")),
        {
          label: t("kv.flush.menu"),
          icon: <Eraser size={14} />,
          danger: true,
          disabled: ro,
          onClick: () => setKvTask({ type: "flush", conn: c, db: n }),
        },
        { label: t("kv.analyze.menu"), icon: <ChartColumnBig size={14} />, divider: true, onClick: () => onOpenAnalysis(c, n) },
        { label: t("kv.listView"), icon: <List size={14} />, checked: kvList.has(c.id), divider: true, onClick: () => toggleKvList(c.id) },
        reload,
      ];
    if (row.type === "kvfolder") {
      const prefix = globEscape(row.prefix) + "*";
      return [
        cli,
        { label: t("kv.copyPrefix"), icon: <Copy size={14} />, onClick: () => run(() => writeText(row.prefix)) },
        newKey,
        {
          label: t("kv.filter.prefix"),
          icon: <Filter size={14} />,
          divider: true,
          onClick: () => kv.setFilter(c.id, n, prefix, scan?.type ?? ""),
        },
        ...(filtered ? [{ label: t("kv.filter.clear"), icon: <FilterX size={14} />, onClick: () => kv.setFilter(c.id, n, "", "") }] : []),
        { ...batch("expire", prefix, t("kv.batch.expirePrefix")), divider: true },
        batch("delete", prefix, t("kv.batch.deletePrefix")),
        { ...reload, divider: true },
      ];
    }
    if (row.type === "kvkey") {
      const { key, type } = row.entry;
      return [
        { label: t("kv.openKey"), icon: <KeyTypeIcon type={type} size={14} />, onClick: () => onOpenKey(c, n, key, type) },
        { label: t("kv.openInConsole"), icon: <SquareTerminal size={14} />, onClick: () => onOpenConsole(c, n, keyCommand(type, key)) },
        { label: t("kv.copyName"), icon: <Copy size={14} />, onClick: () => run(() => writeText(bytesLabel(key))) },
        { label: t("kv.rename.menu"), icon: <Pencil size={14} />, divider: true, disabled: ro, onClick: () => setKvTask({ type: "rename", conn: c, db: n, key }) },
        { label: t("kv.copy.menu"), icon: <CopyPlus size={14} />, disabled: ro, onClick: () => setKvTask({ type: "copy", conn: c, db: n, key, keyType: type }) },
        ...((db.states[c.id]?.info?.databases.length ?? 0) > 1
          ? [{ label: t("kv.move.menu"), icon: <ArrowRightLeft size={14} />, disabled: ro, onClick: () => setKvTask({ type: "move", conn: c, db: n, key, keyType: type }) }]
          : []),
        {
          label: t("kv.ttl.menu"),
          icon: <Timer size={14} />,
          disabled: ro,
          onClick: () =>
            run(async () => {
              const info = await kvApi.keyInfo(c.id, n, key);
              setKvTask({ type: "ttl", conn: c, db: n, key, ttl: info.ttl });
            }),
        },
        { label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, disabled: ro, onClick: () => setKvTask({ type: "delete", conn: c, db: n, keys: [key] }) },
        { ...reload, divider: true },
      ];
    }
    return [cli, newKey, ...filter, { ...reload, divider: true }];
  };

  const icon = (row: Row): ReactNode => {
    switch (row.type) {
      case "group":
      case "dbgroup":
        return <Folder size={14} className="shrink-0 text-muted" />;
      case "conn":
        return <KindIcon kind={row.conn.kind} />;
      case "db":
        return isKv(row.conn) ? null : (
          <Database size={14} className={cx("shrink-0", isDbOpen(row.conn, row.database) ? "text-amber-600 dark:text-amber-400" : "text-muted opacity-60")} />
        );
      case "schema":
        return <FolderTree size={14} className="shrink-0 text-muted" />;
      case "cat":
        return <ObjectIcon kind={row.kind} muted />;
      case "obj":
        return <ObjectIcon kind={row.obj.kind} />;
      case "qcat":
        return <FileCode2 size={14} className="shrink-0 text-muted" />;
      case "query":
        return <FileCode2 size={14} className="shrink-0 text-indigo-600 dark:text-indigo-400" />;
      case "kvfolder":
        return <Folder size={14} className="shrink-0 text-amber-600/80 dark:text-amber-400/80" />;
      case "kvkey":
        return <KeyTypeIcon type={row.entry.type} />;
      case "scat":
        return row.kind === "index" ? (
          <Layers size={14} className="shrink-0 text-muted" />
        ) : row.kind === "alias" ? (
          <Link2 size={14} className="shrink-0 text-muted" />
        ) : (
          <Waves size={14} className="shrink-0 text-muted" />
        );
      case "sidx":
        return <Layers size={14} className={cx("shrink-0 text-teal-600 dark:text-teal-400", row.index.status === "close" && "opacity-50")} />;
      case "salias":
        return <Link2 size={14} className="shrink-0 text-indigo-600 dark:text-indigo-400" />;
      case "sstream":
        return <Waves size={14} className="shrink-0 text-sky-600 dark:text-sky-400" />;
      default:
        return null;
    }
  };

  const expandable = (row: Row) =>
    row.type !== "obj" &&
    row.type !== "query" &&
    row.type !== "loading" &&
    row.type !== "empty" &&
    row.type !== "kvkey" &&
    !(row.type === "db" && isKv(row.conn)) &&
    row.type !== "kvsearch" &&
    row.type !== "kvmore" &&
    row.type !== "kvlimit" &&
    row.type !== "sidx" &&
    row.type !== "salias" &&
    row.type !== "sstream";
  /** 键值数据库的工具栏行（选择数据库、搜索框、扫描状态）不留展开箭头的位置，和下面的文件夹左侧对齐。 */
  const isKvBar = (row: Row) => (row.type === "db" && isKv(row.conn)) || row.type === "kvsearch" || row.type === "kvmore";
  const isOpen = (row: Row) => {
    if (qn && shownParents.has(row.id)) return true;
    if (row.type === "cat" || row.type === "qcat" || row.type === "scat") return !folded.has(row.id) || !!qn;
    if (row.type === "conn") return db.states[row.conn.id]?.status === "open" && expanded.has(row.id);
    if (row.type === "group" || row.type === "dbgroup") return expanded.has(row.id) || !!qn;
    if (row.type === "db") return expanded.has(row.id) && isDbOpen(row.conn, row.database);
    return expanded.has(row.id);
  };

  const label = (row: Row): ReactNode => {
    switch (row.type) {
      case "group": {
        const action = (title: string, onClick: () => void, children: ReactNode) => (
          <button
            className="flex size-5 shrink-0 items-center justify-center rounded text-muted opacity-0 group-hover/row:opacity-100 hover:bg-surface hover:text-ink"
            title={title}
            onPointerDown={(e) => e.stopPropagation()}
            onMouseDown={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
            onClick={onClick}
          >
            {children}
          </button>
        );
        return (
          <>
            <span className="truncate text-[11px] font-semibold tracking-wide text-muted">{hl(row.name)}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
            {!drag && action(t("conn.newInGroup"), () => setEditor({ open: true, conn: null, group: row.name }), <Plus size={12} />)}
            {!drag && !usedGroups.has(row.name) && action(t("conn.deleteGroup"), () => removeGroup(row.name), <X size={12} />)}
          </>
        );
      }
      case "conn": {
        const color = colorClass(row.conn.color);
        const st = db.states[row.conn.id];
        return (
          <>
            {color && <span className={cx("size-2 shrink-0 rounded-full", color)} />}
            <span className={cx("min-w-0 truncate", st?.status === "open" && "font-medium", row.conn.production && "text-red-600 dark:text-red-400")}>
              {hl(row.conn.name)}
            </span>
            {row.conn.production && (
              <span title={t("conn.production")}>
                <ShieldAlert size={12} className="shrink-0 text-red-500" />
              </span>
            )}
            {row.conn.readOnly && (
              <span title={t("conn.readOnly")}>
                <Lock size={11} className="shrink-0 text-muted" />
              </span>
            )}
            {st?.status === "opening" && <Loader2 size={12} className="shrink-0 animate-spin text-muted" />}
            {st?.status === "open" && (
              <span
                title={t("info.status.open")}
                className="ml-auto flex size-4 shrink-0 items-center justify-center rounded-full bg-emerald-500 text-white"
              >
                <Plug size={11} />
              </span>
            )}
          </>
        );
      }
      case "db": {
        if (!isKv(row.conn)) {
          const opened = isDbOpen(row.conn, row.database);
          const system = row.conn.caps.systemDatabases.includes(row.database);
          return (
            <>
              <span className={cx("truncate", opened ? "font-medium" : "text-muted")}>{hl(row.database)}</span>
              {system && (
                <Tag outline className="ml-auto">
                  {t("common.system")}
                </Tag>
              )}
              {/* 和连接行右侧的已连接标记对齐。 */}
              {opened && (
                <span className={cx("flex size-4 shrink-0 items-center justify-center", !system && "ml-auto")}>
                  <span className="size-2 rounded-full bg-emerald-500" />
                </span>
              )}
            </>
          );
        }
        const c = row.conn;
        const counts = kv.counts[c.id] ?? {};
        const stop = (e: React.SyntheticEvent) => e.stopPropagation();
        return (
          <span className="flex min-w-0 flex-1 items-center gap-1.5" onPointerDown={stop} onMouseDown={stop} onDoubleClick={stop}>
            <Select
              size="xs"
              className="min-w-0 flex-1"
              value={row.database}
              options={(db.states[c.id]?.info?.databases ?? []).map((d) => ({
                value: d,
                label: t("kv.dbName", { n: d }),
                sub: counts[Number(d)] !== undefined ? String(counts[Number(d)]) : undefined,
              }))}
              onChange={(d) => pickKvDb(c, d)}
            />
            <button
              type="button"
              className="flex h-6 min-w-0 flex-1 items-center justify-center gap-1 rounded-md border border-line bg-surface px-2 text-xs text-ink transition-colors hover:bg-subtle disabled:pointer-events-none disabled:opacity-40"
              disabled={!!c.readOnly}
              onClick={() => setKvTask({ type: "newKey", conn: c, db: Number(row.database) })}
            >
              <Plus size={13} className="shrink-0" />
              <span className="truncate">{t("kv.newKey.button")}</span>
            </button>
          </span>
        );
      }
      case "dbgroup":
        return (
          <>
            <span className="truncate">{hl(row.name)}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
          </>
        );
      case "kvfolder":
        return (
          <>
            <span className="truncate">{row.name ? hl(row.name) : t("kv.emptySegment")}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
          </>
        );
      case "kvsearch":
        return <KeySearch row={row} />;
      case "kvkey":
        return (
          <span className="truncate" title={bytesLabel(row.entry.key)}>
            {row.name ? hl(row.name) : t("kv.emptySegment")}
          </span>
        );
      case "kvlimit":
        return <span className="truncate text-xs text-muted">{t("kv.moreInFolder", { count: row.count })}</span>;
      case "kvmore":
        return <ScanStatus row={row} />;
      case "schema":
        return <span className="truncate">{hl(row.schema)}</span>;
      case "cat":
        return (
          <>
            <span className="truncate">{t(`tree.kind.${row.kind}`)}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
          </>
        );
      case "qcat":
        return (
          <>
            <span className="truncate">{t("tree.kind.query")}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
          </>
        );
      case "query":
        return (
          <span className="truncate" title={row.query.name}>
            {hl(row.query.name)}
          </span>
        );
      case "obj": {
        const comment =
          row.obj.comment || (row.obj.kind === "table" ? db.comments[cacheKey(row.conn.id, row.database, row.schema)]?.[row.obj.name] : "");
        return (
          <>
            <span className={cx("truncate", row.obj.disabled && "text-muted line-through")} title={comment || (row.obj.disabled ? t("obj.disabled") : undefined)}>
              {hl(objLabel(row.obj))}
            </span>
            {row.obj.invalid && (
              <span className="shrink-0 text-amber-600 dark:text-amber-400" title={t("obj.invalid")}>
                <TriangleAlert size={12} />
              </span>
            )}
            {isPublicSynonym(row.obj) && <Tag outline>{t("synonym.publicTag")}</Tag>}
            {row.obj.table && <span className="truncate text-[11px] text-muted">{row.obj.kind === "synonym" ? `→ ${row.obj.table}` : row.obj.table}</span>}
          </>
        );
      }
      case "scat":
        return (
          <>
            <span className="truncate">{t(`search.tree.${row.kind}`)}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.count}</span>
          </>
        );
      case "sidx": {
        const ix = row.index;
        const closed = ix.status === "close";
        return (
          <>
            <span className={cx("size-1.5 shrink-0 rounded-full", healthClass(ix.health))} title={ix.health || undefined} />
            <span className={cx("truncate", closed && "text-muted line-through")} title={closed ? t("search.index.closed") : undefined}>
              {hl(ix.name)}
            </span>
            {ix.hidden && <Tag outline>{t("search.index.hidden")}</Tag>}
            {ix.docs !== null && <span className="ml-auto text-[11px] text-muted tabular-nums">{ix.docs.toLocaleString()}</span>}
          </>
        );
      }
      case "salias":
        return (
          <>
            <span className="truncate">{hl(row.alias.name)}</span>
            <span className="ml-auto min-w-0 truncate text-[11px] text-muted" title={row.alias.indices.join(", ")}>
              {row.alias.indices.length === 1 ? row.alias.indices[0] : row.alias.indices.length}
            </span>
          </>
        );
      case "sstream":
        return (
          <>
            <span className="truncate">{hl(row.stream.name)}</span>
            <span className="ml-auto text-[11px] text-muted tabular-nums">{row.stream.indices.length}</span>
          </>
        );
      case "loading":
        return (
          <span className="flex items-center gap-1.5 text-xs text-muted">
            <Loader2 size={12} className="animate-spin" />
            {t("common.loading")}
          </span>
        );
      default:
        return null;
    }
  };

  return (
    <aside
      className={cx("relative flex min-w-0 shrink-0 flex-col border-r border-line bg-surface/60", hidden && "hidden")}
      style={{ width: `${width * 100}%` }}
    >
      <ResizeHandle spec={TREE_WIDTH} side="right" size={width} onChange={setWidth} onCommit={commitWidth} />
      <div className="shrink-0 px-3 pt-2.5">
        <Input
          className="h-8 text-[13px]"
          placeholder={t("tree.search")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={13} className="mr-1.5 text-muted" />}
        />
      </div>
      <div className="flex h-11 shrink-0 items-center gap-1 pr-2 pl-3">
        <Button
          size="sm"
          variant="ghost"
          className="min-w-0 overflow-hidden px-2 text-muted hover:text-ink"
          icon={<Plus size={15} />}
          title={t("conn.new")}
          onClick={() => setEditor({ open: true, conn: null })}
        >
          <span className="truncate">{t("conn.new")}</span>
        </Button>
        <span className="flex-1" />
        <Button
          size="sm"
          variant="ghost"
          className="px-2 text-muted hover:text-ink"
          icon={queryKv ? <SquareTerminal size={15} /> : <FileCode2 size={15} />}
          disabled={!activeConn && !target(selectedRow)}
          onClick={() => (activeConn ? onNewQueryActive() : newQuery(selectedRow))}
        >
          {t(queryLabel)}
        </Button>
        <Menu
          trigger={(open) => (
            <IconButton label={t("tree.more")} size="sm" onClick={open}>
              <Ellipsis size={16} />
            </IconButton>
          )}
          items={connFileItems}
        />
      </div>

      <div
        ref={listRef}
        className={cx("min-h-0 flex-1 overflow-y-auto px-2 pb-3", drag && "cursor-grabbing")}
        onContextMenu={(e) => {
          if (e.defaultPrevented) return;
          e.preventDefault();
          setMenu({ at: { x: e.clientX, y: e.clientY }, row: null });
        }}
      >
        {first > 0 && <div style={{ height: first * view.rowH }} />}
        {loaded && conns.length === 0 && storedGroups.length === 0 ? (
          <div className="flex flex-col items-center px-3 pt-10 text-center">
            <div className="text-[13px] font-medium">{t("conn.empty")}</div>
            <div className="mt-1 text-xs text-muted">{t("conn.emptyDesc")}</div>
            <Button className="mt-4" size="sm" variant="primary" icon={<Plus size={14} />} onClick={() => setEditor({ open: true, conn: null })}>
              {t("conn.new")}
            </Button>
          </div>
        ) : rows.length === 0 && qn ? (
          <div className="px-3 pt-10 text-center text-xs text-muted">{t("tree.noMatch")}</div>
        ) : (
          rows.slice(first, last).map((row) => (
            <div
              key={row.id}
              data-row={row.id}
              title={row.type === "conn" ? connAddress(row.conn) : undefined}
              onPointerDown={(e) => startDrag(row, e)}
              onMouseDown={(e) => {
                if (e.button !== 0) return;
                select(row);
                browse(row);
              }}
              onDoubleClick={() => {
                if (row.type === "obj") {
                  if (isRelation(row.obj.kind)) onOpenTable(row.conn, row.database, row.schema, row.obj.name);
                  else actions.open({ type: "ddl", target: { conn: row.conn, database: row.database, schema: row.schema }, obj: objRef(row.obj) });
                } else if (row.type === "query") onOpenSaved(row.conn, row.query);
                else if (row.type === "kvkey") onOpenKey(row.conn, Number(row.database), row.entry.key, row.entry.type);
                else if (row.type === "sidx") onOpenSearchDocs(row.conn, row.index.name);
                else if (row.type === "salias") onOpenSearchDocs(row.conn, row.alias.name);
                else if (row.type === "sstream") onOpenSearchDocs(row.conn, row.stream.name);
                else if (row.type === "db" && !isDbOpen(row.conn, row.database)) void openDb(row.conn, row.database, true);
                else if (expandable(row)) toggle(row);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                select(row);
                setMenu({ at: { x: e.clientX, y: e.clientY }, row });
              }}
              style={{ paddingLeft: 4 + row.depth * 14 }}
              className={cx(
                "group/row flex h-7 items-center gap-1.5 rounded-md pr-2 text-[13px] select-none",
                selected === row.id ? "bg-accent/10" : !drag && "hover:bg-subtle",
                isDragged(row) && "opacity-50",
                dropClass(row),
              )}
            >
              {expandable(row) ? (
                <button
                  className="flex size-4 shrink-0 items-center justify-center rounded text-muted hover:text-ink"
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => !justDragged.current && toggle(row)}
                >
                  <ChevronRight size={13} className={cx("transition-transform", isOpen(row) && "rotate-90")} />
                </button>
              ) : (
                !isKvBar(row) && <span className="w-4 shrink-0" />
              )}
              {icon(row)}
              {label(row)}
            </div>
          ))
        )}
        {last < rows.length && <div style={{ height: (rows.length - last) * view.rowH }} />}
        {dropAt?.pos === "end" && <div className="mx-1 mt-0.5 h-0.5 rounded bg-accent" />}
      </div>

      <ContextMenu at={menu?.at ?? null} items={menu ? rowMenu(menu.row) : []} onClose={() => setMenu(null)} />

      {pdbConn && <PdbDialog conn={pdbConn} onOpen={openPdb} onClose={() => setPdbConn(null)} />}
      <ConnEditor
        open={editor.open}
        conn={editor.conn}
        group={editor.group}
        onClose={() => setEditor((s) => ({ ...s, open: false }))}
        onSaved={(c) => {
          // 修改后后端已关闭这个连接的会话。
          if (editor.conn) db.forget(c.id);
        }}
      />

      <Confirm
        open={!!deleting}
        title={t("conn.deleteTitle")}
        message={tx("conn.deleteMessage", { name: <span className="font-medium text-ink">{deleting?.name}</span> })}
        confirmText={t("common.delete")}
        danger
        onConfirm={() =>
          deleting &&
          run(async () => {
            await connApi.remove(deleting.id);
            db.forget(deleting.id);
            savedQueries.forget(deleting.id);
          }, t("conn.deleted"))
        }
        onClose={() => setDeleting(null)}
      />
      <BackupDialog task={backup} onClose={() => setBackup(null)} onImported={setImportResult} />
      <ImportOthersDialog open={importOpen} onClose={() => setImportOpen(false)} onImported={setImportResult} />
      <ImportResultDialog result={importResult} onClose={() => setImportResult(null)} />
      <Confirm
        open={!!droppingGroup}
        title={t("dbgroup.delete")}
        message={t(conns.find((c) => c.id === droppingGroup?.connId)?.caps.databasesAreSchemas ? "dbgroup.deleteSchemaMessage" : "dbgroup.deleteMessage", { name: droppingGroup?.name ?? "", count: droppingGroup?.count ?? 0 })}
        confirmText={t("common.delete")}
        danger
        onConfirm={() => droppingGroup && removeDbGroup(droppingGroup.connId, droppingGroup.name)}
        onClose={() => setDroppingGroup(null)}
      />
      <Dialog
        open={!!naming}
        onClose={() => setNaming(null)}
        title={t(naming?.type !== "db" ? "conn.newGroup" : naming.rename !== undefined ? "dbgroup.rename" : conns.find((c) => c.id === naming.connId)?.caps.databasesAreSchemas ? "dbgroup.newSchema" : "dbgroup.new")}
        width="max-w-sm"
        footer={
          <>
            <Button onClick={() => setNaming(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" onClick={submitGroup}>
              {t("common.confirm")}
            </Button>
          </>
        }
      >
        <Field label={t("conn.groupName")} error={groupError}>
          <Input
            autoFocus
            placeholder={t(naming?.type === "db" ? "dbgroup.namePlaceholder" : "conn.groupNamePlaceholder")}
            value={groupName}
            invalid={!!groupError}
            onChange={(e) => {
              setGroupName(e.target.value);
              if (groupError) setGroupError("");
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") submitGroup();
            }}
          />
        </Field>
      </Dialog>
      <SavedQueryDialog task={queryTask} onClose={() => setQueryTask(null)} />
      <Confirm
        open={!!droppingQuery}
        title={t("savedQuery.delete")}
        message={t("savedQuery.deleteMessage", { name: droppingQuery?.name ?? "" })}
        confirmText={t("common.delete")}
        danger
        onConfirm={() => droppingQuery && run(() => savedQueries.remove(droppingQuery))}
        onClose={() => setDroppingQuery(null)}
      />
      <KvDialog
        task={kvTask}
        onClose={() => setKvTask(null)}
        onCreated={(key, type) => kvTask && kvTask.db !== null && onOpenKey(kvTask.conn, kvTask.db, key, type)}
      />
      <SearchDialog task={searchTask} onClose={() => setSearchTask(null)} />
    </aside>
  );
}

/** 键列表末尾的一行：已加载的键数、筛选条件，以及加载更多、全部加载、停止。 */
function ScanStatus({ row }: { row: Extract<Row, { type: "kvmore" }> }) {
  const { t } = useI18n();
  const kv = useKv();
  const { scan } = row;
  const n = Number(row.database);
  const link = (label: string, onClick: () => void) => (
    <button
      type="button"
      className="shrink-0 text-accent hover:underline"
      onMouseDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onClick={onClick}
    >
      {label}
    </button>
  );
  const filter = [
    scan.exact ? t("kv.search.exactFilter", { key: searchText(scan) }) : scan.pattern,
    scan.type,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <span className="flex min-w-0 flex-1 items-center gap-2 text-xs text-muted">
      {scan.running && <Loader2 size={12} className="shrink-0 animate-spin" />}
      <span className="truncate">
        {!scan.started
          ? t("common.loading")
          : scan.done
            ? scan.keys.length
              ? t("kv.scan.total", { count: scan.keys.length })
              : t("kv.scan.none")
            : t("kv.scan.loaded", { count: scan.keys.length })}
      </span>
      {filter && (
        <span className="truncate rounded bg-subtle px-1 font-mono text-[11px]" title={t("kv.filter.active")}>
          {filter}
        </span>
      )}
      <span className="ml-auto flex shrink-0 items-center gap-2">
        {scan.running
          ? link(t("kv.scan.stop"), () => kv.stop(row.conn.id, n))
          : scan.started &&
            !scan.done && (
              <>
                {link(t("kv.scan.more"), () => kv.load(row.conn.id, n, "more"))}
                {link(t("kv.scan.all"), () => kv.load(row.conn.id, n, "all"))}
              </>
            )}
      </span>
    </span>
  );
}

/** 键搜索框：按回车在服务器上查找名称里含有输入文字的键；勾选“精确”时只查找名称完全相同的那一个键。 */
function KeySearch({ row }: { row: Extract<Row, { type: "kvsearch" }> }) {
  const { t } = useI18n();
  const kv = useKv();
  const { scan } = row;
  const n = Number(row.database);
  const [text, setText] = useState(() => searchText(scan));
  const [exact, setExact] = useState(scan.exact);
  // 右键菜单或筛选对话框改了条件时跟着变。
  useEffect(() => {
    setText(searchText(scan));
    setExact(scan.exact);
  }, [scan.pattern, scan.exact]);
  const apply = (value: string, isExact: boolean) => {
    const v = isExact ? value : value.trim();
    kv.setFilter(row.conn.id, n, searchPattern(v, isExact), scan.type, isExact);
  };
  const stop = (e: React.SyntheticEvent) => e.stopPropagation();
  return (
    <span
      className="flex min-w-0 flex-1 items-center gap-2 select-text"
      onPointerDown={stop}
      onMouseDown={stop}
      onDoubleClick={stop}
      onContextMenu={stop}
    >
      <span className="relative min-w-0 flex-1">
        <input
          spellCheck={false}
          autoComplete="off"
          value={text}
          placeholder={t(exact ? "kv.search.exactPlaceholder" : "kv.search.placeholder")}
          className="h-6 w-full rounded-md border border-line bg-surface pr-6 pl-2 font-mono text-xs text-ink outline-none transition-colors placeholder:font-sans placeholder:text-muted/60 focus:border-accent"
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") apply(text, exact);
            else if (e.key === "Escape" && text) {
              setText("");
              apply("", exact);
            }
          }}
        />
        <span className="absolute inset-y-0 right-1 flex items-center">
          {text || scan.pattern ? (
            <button
              type="button"
              className="flex size-4 items-center justify-center rounded text-muted hover:text-ink"
              title={t("kv.search.clear")}
              onClick={() => {
                setText("");
                apply("", exact);
              }}
            >
              <X size={12} />
            </button>
          ) : (
            <Search size={12} className="text-muted" />
          )}
        </span>
      </span>
      <label className="flex shrink-0 cursor-pointer items-center gap-1 text-xs text-muted" title={t("kv.search.exactHint")}>
        <input
          type="checkbox"
          className="size-3.5 accent-accent"
          checked={exact}
          onChange={(e) => {
            setExact(e.target.checked);
            if (text) apply(text, e.target.checked);
          }}
        />
        {t("kv.search.exact")}
      </label>
    </span>
  );
}
