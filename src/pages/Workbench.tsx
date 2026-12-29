import { Activity, CalendarClock, ChartColumnBig, FileCode2, Layers, LayoutList, PencilRuler, Radio, Rows3, ScrollText, SquareTerminal, Table2, UserCog } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import KeyTypeIcon from "../components/KeyTypeIcon";
import InfoPanel, { INFO_WIDTH, type InfoTarget } from "../components/InfoPanel";
import { asQueryMode, searchStore, type QueryMode } from "../lib/search";
import { NEW_ROUTINE_TITLE, ObjectActionsProvider, isRoutine, type ObjTarget, type RoutineKind } from "../components/ObjectActions";
import ObjectIcon from "../components/ObjectIcon";
import ObjectTree, { TREE_WIDTH, type TreeTarget } from "../components/ObjectTree";
import QuickOpen from "../components/QuickOpen";
import { useStoredSize } from "../components/Resizer";
import StatusBar from "../components/StatusBar";
import TabBar, { type TabItem } from "../components/TabBar";
import type { View } from "../components/TopBar";
import { Confirm, cx } from "../components/ui";
import { fileApi } from "../lib/api";
import { cacheKey, hasDatabases, useDb } from "../lib/db";
import { fileName, qualified, selectSql } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, isHotkey, useKeymap, type CommandId } from "../lib/keys";
import { bytesEq, bytesLabel, type Bytes } from "../lib/kv";
import { useKv } from "../lib/kvStore";
import { isRelation, objId, objLabel } from "../lib/objects";
import { addRecentFile, removeRecentFile, type RecentFile } from "../lib/recent";
import { setRunStatus, setSelStats, setTabFacts, TabKeyContext } from "../lib/runStatus";
import { savedQueries, type SavedRef } from "../lib/savedQueries";
import { useConns, useSettings, useToast } from "../lib/store";
import type { ConnView, ObjectOp, ObjRef, SavedQueryInfo } from "../lib/types";
import DataManage, { type DataPage } from "./DataManage";
import KeyAnalysisTab from "./KeyAnalysisTab";
import KeyTab from "./KeyTab";
import JobsTab from "./JobsTab";
import KvConsole from "./KvConsole";
import LuaTab, { type LuaDraft } from "./LuaTab";
import ObjectsTab from "./ObjectsTab";
import PubSubTab from "./PubSubTab";
import QueryTab from "./QueryTab";
import RoutineEditor from "./RoutineEditor";
import SearchConsole from "./SearchConsole";
import SearchDocsTab from "./SearchDocsTab";
import SearchIndicesTab from "./SearchIndicesTab";
import ServerTab from "./ServerTab";
import type { SettingsSection } from "./Settings";
import TableDesigner from "./TableDesigner";
import TableTab from "./TableTab";
import UsersTab from "./UsersTab";
import ViewEditor from "./ViewEditor";

type Tab =
  /** run：打开后立即执行，不保存。path（SQL 文件）和 saved（保存的查询）最多有一个。 */
  | {
      key: string;
      type: "query";
      connId: string;
      database: string;
      n: number;
      sql?: string;
      path?: string;
      saved?: SavedRef;
      dirty?: boolean;
      run?: boolean;
    }
  /** filter：要应用的过滤条件，n 每次设置时递增。 */
  | { key: string; type: "table"; connId: string; database: string; schema: string; table: string; filter?: { text: string; n: number } }
  /** focus：要选中的表或视图，n 每次设置时递增。 */
  | { key: string; type: "objects"; connId: string; database: string; schema: string; focus?: { name: string; n: number } }
  /** 表设计器，table 为空时是新建表。reload 每次要求重新读取表结构时递增。 */
  | { key: string; type: "design"; connId: string; database: string; schema: string; table: string; reload?: number }
  /** 视图编辑器，view 为空时是新建视图。 */
  | { key: string; type: "view"; connId: string; database: string; schema: string; view: string }
  /** 函数、存储过程编辑器，obj 为 null 时是新建。 */
  | { key: string; type: "routine"; connId: string; database: string; schema: string; kind: RoutineKind; obj: ObjRef | null; table?: string }
  /** 服务器监控，database 总是空的。 */
  | { key: string; type: "server"; connId: string; database: string }
  /** 用户和权限，database 总是空的。 */
  | { key: string; type: "users"; connId: string; database: string }
  /** 定时作业，database 总是空的。 */
  | { key: string; type: "jobs"; connId: string; database: string }
  /** 键值数据库的发布订阅和 MONITOR，database 总是空的。 */
  | { key: string; type: "kvpubsub"; connId: string; database: string }
  /** 键值数据库的 Lua 脚本，draft 是恢复的脚本和参数。 */
  | { key: string; type: "kvlua"; connId: string; database: string; n: number; draft?: LuaDraft }
  /** 键值数据库的大键分析，database 是打开时的数据库编号，页面里可以换。 */
  | { key: string; type: "kvanalyze"; connId: string; database: string }
  /** 键值数据库的命令行，database 是数据库编号。 */
  | { key: string; type: "kvcli"; connId: string; database: string; n: number; text?: string; run?: boolean }
  /** 键值数据库的一个键。 */
  | { key: string; type: "kvkey"; connId: string; database: string; name: Bytes; keyType: string }
  /** 搜索引擎的索引列表，database 总是空的。 */
  | { key: string; type: "searchindices"; connId: string; database: string }
  /** 搜索引擎的文档：index 是索引、别名、数据流或通配符。 */
  | { key: string; type: "searchdocs"; connId: string; database: string; index: string }
  /** 搜索引擎的控制台；append 是要追加到末尾的请求，n 每次设置时递增；saved 是关联的保存的查询。 */
  | {
      key: string;
      type: "searchconsole";
      connId: string;
      database: string;
      n: number;
      text?: string;
      mode?: QueryMode;
      saved?: SavedRef;
      dirty?: boolean;
      append?: { text: string; n: number };
    };

let seq = 0;
const newKey = () => `t${++seq}`;
let filterSeq = 0;
let focusSeq = 0;

/** 上次打开的标签，启动时恢复。 */
const STORE = "workbench.tabs";
/** 太长的查询内容不保存。 */
const MAX_DRAFT = 512 * 1024;

type WithoutKey<T> = T extends unknown ? Omit<T, "key"> : never;
type SavedTab =
  | { type: "query"; connId: string; database: string; sql?: string; path?: string; saved?: SavedRef; dirty?: boolean }
  | { type: "kvcli"; connId: string; database: string; text?: string }
  | { type: "kvlua"; connId: string; database: string; draft?: LuaDraft }
  | { type: "searchconsole"; connId: string; database: string; text?: string; mode?: QueryMode; saved?: SavedRef; dirty?: boolean }
  | WithoutKey<Exclude<Tab, { type: "query" | "kvcli" | "kvlua" | "searchconsole" }>>;

function loadSaved(): { tabs: SavedTab[]; active: number } | null {
  try {
    const v = JSON.parse(localStorage.getItem(STORE) ?? "null");
    return v && Array.isArray(v.tabs) ? v : null;
  } catch {
    return null;
  }
}

/** 主界面：左边对象树，右边查询和表数据标签。数据管理页也在这里显示，与对象树共用对象操作和向导。 */
export default function Workbench({
  view,
  dataKind,
  onView,
  onSettings,
  infoOpen,
  onInfoOpen,
  treeOpen,
  onTreeOpen,
}: {
  view: View;
  dataKind: DataPage;
  onView: (v: View) => void;
  onSettings: (section?: SettingsSection) => void;
  /** 显示右侧的信息面板。 */
  infoOpen: boolean;
  onInfoOpen: (open: boolean) => void;
  /** 显示左侧的连接树。 */
  treeOpen: boolean;
  onTreeOpen: (open: boolean) => void;
}) {
  const visible = view === "main";
  const { t } = useI18n();
  /** 对象树里选中的位置，在数据管理页新建传输或同步时作为源。 */
  const treeSel = useRef<TreeTarget | null>(null);
  /** 同 treeSel，没有打开标签时底部栏显示它的连接。 */
  const [treeTarget, setTreeTarget] = useState<TreeTarget | null>(null);
  const treeSize = useStoredSize(TREE_WIDTH);
  const infoSize = useStoredSize(INFO_WIDTH);
  const { conns, loaded } = useConns();
  const { settings } = useSettings();
  const db = useDb();
  const kv = useKv();
  const toast = useToast();
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [quickOpen, setQuickOpen] = useState(false);
  const [active, setActive] = useState<string | null>(null);
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  /** 有未提交修改的表数据标签。 */
  const [dirty, setDirty] = useState<Record<string, boolean>>({});
  const [closing, setClosing] = useState<string[] | null>(null);
  /** 要关闭的连接：它的标签正在执行或有未提交的修改，等待确认。 */
  const [closingConn, setClosingConn] = useState<string | null>(null);
  /** 同 closingConn，要关闭的是一个数据库。 */
  const [closingDb, setClosingDb] = useState<{ connId: string; database: string } | null>(null);
  /** 信息面板显示的内容：最近在对象树、对象列表里选中的，或切换到的标签里的表、数据库。 */
  const [info, setInfo] = useState<InfoTarget | null>(null);
  /** 下一次切换标签时信息面板保持不变。 */
  const keepInfo = useRef(false);
  const queryNo = useRef(0);
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const activeRef = useRef(active);
  activeRef.current = active;
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const busyRef = useRef(busy);
  busyRef.current = busy;
  /** 查询标签当前的内容，保存标签时用。 */
  const drafts = useRef<Record<string, string>>({});
  /** 显示过的标签。恢复的标签第一次切换到时才挂载，避免启动时连接全部数据库。 */
  const mounted = useRef(new Set<string>());
  if (active) mounted.current.add(active);

  const byId = new Map(conns.map((c) => [c.id, c]));

  // 恢复上次的标签：连接列表和设置都加载后只做一次。之后标签有变化就保存。
  const restored = useRef(false);
  useEffect(() => {
    if (!loaded || !settings || restored.current) return;
    restored.current = true;
    if (!settings.editor.restoreTabs) return localStorage.removeItem(STORE);
    const saved = loadSaved();
    if (!saved) return;
    const ids = new Set(conns.map((c) => c.id));
    const list = saved.tabs
      .filter((x) => ids.has(x.connId))
      .map((x): Tab =>
        x.type === "searchconsole"
          ? { ...x, key: newKey(), n: ++queryNo.current, mode: asQueryMode(x.mode) }
          : x.type === "query" || x.type === "kvcli" || x.type === "kvlua"
            ? { ...x, key: newKey(), n: ++queryNo.current }
            : { ...x, key: newKey() },
      );
    for (const x of list) {
      if (x.type === "query" && x.sql) drafts.current[x.key] = x.sql;
      if ((x.type === "kvcli" || x.type === "searchconsole") && x.text) drafts.current[x.key] = x.text;
    }
    if (!list.length) return;
    setTabs((cur) => [...list, ...cur]);
    setDirty((d) => ({ ...d, ...Object.fromEntries(list.filter((x) => (x.type === "query" || x.type === "searchconsole") && x.dirty).map((x) => [x.key, true])) }));
    setActive((a) => a ?? list[Math.min(Math.max(saved.active, 0), list.length - 1)].key);
  }, [loaded, settings]);

  const persist = () => {
    if (!restored.current || !settings?.editor.restoreTabs) return;
    const list = tabsRef.current.map(({ key, ...x }): SavedTab => {
      if (x.type === "table") {
        const { filter, ...rest } = x;
        return rest;
      }
      if (x.type === "objects") {
        const { focus, ...rest } = x;
        return rest;
      }
      if (x.type === "design") {
        const { reload, ...rest } = x;
        return rest;
      }
      if (x.type === "kvcli") {
        const text = drafts.current[key] ?? x.text ?? "";
        return { type: "kvcli", connId: x.connId, database: x.database, text: text.length <= MAX_DRAFT ? text : "" };
      }
      if (x.type === "searchconsole") {
        const text = drafts.current[key] ?? x.text ?? "";
        return {
          type: "searchconsole",
          connId: x.connId,
          database: x.database,
          text: text.length <= MAX_DRAFT ? text : "",
          mode: x.mode,
          saved: x.saved,
          dirty: dirtyRef.current[key] || undefined,
        };
      }
      if (x.type === "kvlua") {
        const raw = drafts.current[key];
        const draft = raw === undefined ? x.draft : raw.length <= MAX_DRAFT ? (JSON.parse(raw) as LuaDraft) : undefined;
        return { type: "kvlua", connId: x.connId, database: x.database, draft };
      }
      if (x.type !== "query") return x;
      const sql = drafts.current[key] ?? x.sql ?? "";
      return {
        type: "query",
        connId: x.connId,
        database: x.database,
        path: x.path,
        saved: x.saved,
        sql: sql.length <= MAX_DRAFT ? sql : "",
        dirty: dirtyRef.current[key] || undefined,
      };
    });
    try {
      localStorage.setItem(STORE, JSON.stringify({ tabs: list, active: tabsRef.current.findIndex((x) => x.key === activeRef.current) }));
    } catch {
      // 内容太多超出存储上限时保留上一次保存的标签。
    }
  };
  const persistRef = useRef(persist);
  persistRef.current = persist;
  useEffect(persist, [tabs, active, dirty]);
  const draftTimer = useRef(0);
  const setDraft = (key: string) => (sql: string) => {
    drafts.current[key] = sql;
    clearTimeout(draftTimer.current);
    draftTimer.current = window.setTimeout(() => persistRef.current(), 800);
  };
  useEffect(() => {
    const save = () => persistRef.current();
    window.addEventListener("beforeunload", save);
    return () => window.removeEventListener("beforeunload", save);
  }, []);

  const remove = (keys: string[]) => {
    const gone = new Set(keys);
    for (const k of keys) {
      delete drafts.current[k];
      mounted.current.delete(k);
      setRunStatus(k, null);
      setTabFacts(k, null);
      setSelStats(k, null);
    }
    const cur = tabsRef.current;
    const left = cur.filter((x) => !gone.has(x.key));
    setTabs(left);
    setBusy((b) => Object.fromEntries(Object.entries(b).filter(([k]) => !gone.has(k))));
    setDirty((b) => Object.fromEntries(Object.entries(b).filter(([k]) => !gone.has(k))));
    setActive((a) => {
      if (a && !gone.has(a)) return a;
      // 关掉当前标签时切到右边一个，没有就左边一个。
      const i = cur.findIndex((x) => x.key === a);
      const next = cur.slice(i + 1).find((x) => !gone.has(x.key)) ?? [...cur.slice(0, Math.max(i, 0))].reverse().find((x) => !gone.has(x.key));
      return next?.key ?? left[left.length - 1]?.key ?? null;
    });
  };

  /** 有正在执行或有未提交修改的标签时先确认。 */
  const close = (keys: string[]) => {
    if (keys.some((k) => busy[k] || dirty[k])) setClosing(keys);
    else remove(keys);
  };

  useEffect(
    () =>
      db.onClosing((id) => {
        if (!tabsRef.current.some((x) => x.connId === id && (busyRef.current[x.key] || dirtyRef.current[x.key]))) return true;
        setClosingConn(id);
        return false;
      }),
    [],
  );
  const inDb = (x: Tab, id: string, database: string) => x.connId === id && x.database === database;
  useEffect(
    () =>
      db.onDatabaseClosing((id, database) => {
        if (!tabsRef.current.some((x) => inDb(x, id, database) && (busyRef.current[x.key] || dirtyRef.current[x.key]))) return true;
        setClosingDb({ connId: id, database });
        return false;
      }),
    [],
  );
  // 关闭数据库时关掉它的全部标签，信息面板不再显示它的内容。
  useEffect(
    () =>
      db.onDatabaseClosed((id, database) => {
        const gone = tabsRef.current.filter((x) => inDb(x, id, database)).map((x) => x.key);
        if (gone.length) remove(gone);
        setInfo((cur) => (cur && "database" in cur && cur.connId === id && cur.database === database ? { type: "conn", connId: id } : cur));
      }),
    [],
  );
  // 打开了标签的数据库就算打开，包括启动时恢复的标签和在查询标签里切换过去的数据库。
  useEffect(() => {
    for (const x of tabs) {
      const c = byId.get(x.connId);
      if (x.database && c && hasDatabases(c)) db.markDatabase(c.id, x.database);
    }
  }, [tabs]);
  // 用户关闭连接时关掉它的标签；连接被删除时也一样。
  useEffect(() => db.onClosed((id) => remove(tabsRef.current.filter((x) => x.connId === id).map((x) => x.key))), []);
  useEffect(() => {
    if (!loaded) return;
    const ids = new Set(conns.map((c) => c.id));
    const gone = tabsRef.current.filter((x) => !ids.has(x.connId)).map((x) => x.key);
    if (gone.length) remove(gone);
  }, [conns, loaded]);

  const newConsole = (conn: ConnView, database: string, text?: string, run?: boolean) => {
    const tab: Tab = { key: newKey(), type: "kvcli", connId: conn.id, database, n: ++queryNo.current, text, run };
    if (text) drafts.current[tab.key] = text;
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const newLua = (conn: ConnView, db: number) => {
    const tab: Tab = { key: newKey(), type: "kvlua", connId: conn.id, database: String(db), n: ++queryNo.current };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openKey = (conn: ConnView, db: number, name: Bytes, keyType: string) => {
    const database = String(db);
    const hit = tabsRef.current.find((x) => x.type === "kvkey" && x.connId === conn.id && x.database === database && bytesEq(x.name, name));
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "kvkey", connId: conn.id, database, name, keyType };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  // 键被删除时关掉它的标签，改名时跟着改。
  useEffect(
    () =>
      kv.onKeyEvent((e) => {
        const mine = (x: Tab): x is Extract<Tab, { type: "kvkey" }> => x.type === "kvkey" && x.connId === e.connId && x.database === String(e.db);
        if (e.type === "removed") {
          const gone = tabsRef.current.filter((x) => mine(x) && e.keys.some((k) => bytesEq(k, x.name)));
          if (gone.length) remove(gone.map((x) => x.key));
        } else {
          setTabs((l) => l.map((x) => (mine(x) && bytesEq(x.name, e.from) ? { ...x, name: e.to } : x)));
        }
      }),
    [],
  );

  const newSearchConsole = (conn: ConnView, text?: string, mode?: QueryMode, saved?: SavedRef) => {
    const tab: Tab = { key: newKey(), type: "searchconsole", connId: conn.id, database: "", n: ++queryNo.current, text, mode, saved };
    if (text) drafts.current[tab.key] = text;
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  /** 打开连接的控制台：切换到当前的或没有关联保存的查询的控制台标签，text 追加到末尾；没有时新建。 */
  const openSearchConsole = (conn: ConnView, text?: string) => {
    const cur = tabsRef.current;
    const hit =
      cur.find((x) => x.type === "searchconsole" && x.connId === conn.id && x.key === activeRef.current) ??
      cur.find((x) => x.type === "searchconsole" && x.connId === conn.id && !x.saved);
    if (!hit) return newSearchConsole(conn, text);
    if (text) setTabs((l) => l.map((x) => (x.key === hit.key && x.type === "searchconsole" ? { ...x, append: { text, n: ++filterSeq } } : x)));
    setActive(hit.key);
  };

  const openSearchIndices = (conn: ConnView) => {
    const hit = tabsRef.current.find((x) => x.type === "searchindices" && x.connId === conn.id);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "searchindices", connId: conn.id, database: "" };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openSearchDocs = (conn: ConnView, index: string) => {
    const hit = tabsRef.current.find((x) => x.type === "searchdocs" && x.connId === conn.id && x.index === index);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "searchdocs", connId: conn.id, database: "", index };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const newQuery = (conn: ConnView, database: string, sql?: string, path?: string, run?: boolean, saved?: SavedRef) => {
    if (conn.caps.model === "keyValue") return newConsole(conn, database, sql, run);
    if (conn.caps.model === "search") return newSearchConsole(conn, sql);
    const tab: Tab = { key: newKey(), type: "query", connId: conn.id, database, n: ++queryNo.current, sql, path, saved, run };
    if (path) addRecentFile({ path, connId: conn.id, database });
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };
  /** 在标签所在的连接和数据库上新建查询，表数据标签预填查询这个表的语句。 */
  const newQueryAt = (conn: ConnView, tab: Tab) =>
    newQuery(conn, tab.database, tab.type === "table" ? selectSql(conn.kind, tab.database, tab.schema, tab.table) : undefined);

  /** 快速打开最近的文件：已经在标签里打开时切换过去，否则重新读取。 */
  const openRecent = async (conn: ConnView, f: RecentFile) => {
    const hit = tabsRef.current.find((x) => x.type === "query" && x.path === f.path);
    if (hit) return setActive(hit.key);
    try {
      const file = await fileApi.readSql(f.path);
      newQuery(conn, f.database, file.content, file.path);
    } catch (e) {
      removeRecentFile(f.path);
      toast.error(e);
    }
  };

  /** 打开保存的查询：已经在标签里打开时切换过去，否则读取 SQL 后在它所在的数据库上打开；搜索引擎按保存时的模式打开控制台。 */
  const openSaved = async (conn: ConnView, q: SavedQueryInfo) => {
    const hit = tabsRef.current.find((x) => (x.type === "query" || x.type === "searchconsole") && x.saved?.id === q.id);
    if (hit) return setActive(hit.key);
    try {
      const full = await savedQueries.get(q.id);
      const ref = { id: full.id, name: full.name };
      if (conn.caps.model === "search") newSearchConsole(conn, full.sql, asQueryMode(full.mode), ref);
      else newQuery(conn, full.database, full.sql, undefined, false, ref);
    } catch (e) {
      toast.error(e);
      savedQueries.load(conn.id, true);
    }
  };

  // 保存的查询改名后跟着改标签标题，删除后标签保留内容、不再关联。
  useEffect(
    () =>
      savedQueries.onEvent((e) => {
        const id = e.type === "saved" ? e.query.id : e.id;
        const next = e.type === "saved" ? { id, name: e.query.name } : undefined;
        const linked = (x: Tab): x is Extract<Tab, { type: "query" | "searchconsole" }> =>
          (x.type === "query" || x.type === "searchconsole") && x.saved?.id === id;
        if (!tabsRef.current.some((x) => linked(x) && x.saved?.name !== next?.name)) return;
        setTabs((l) => l.map((x) => (linked(x) ? { ...x, saved: next } : x)));
      }),
    [],
  );

  /** 快速打开连接：打开后在当前数据库上新建查询。 */
  const openConnQuery = async (conn: ConnView) => {
    const info = await db.open(conn.id);
    if (info) newQuery(conn, info.database);
  };

  /** 打开表数据标签，已经打开时切换过去；传了 filter 时应用这个过滤条件。 */
  const openTable = (conn: ConnView, database: string, schema: string, table: string, filter?: string) => {
    const req = filter === undefined ? undefined : { text: filter, n: ++filterSeq };
    const hit = tabsRef.current.find(
      (x) => x.type === "table" && x.connId === conn.id && x.database === database && x.schema === schema && x.table === table,
    );
    if (hit) {
      if (req) setTabs((l) => l.map((x) => (x.key === hit.key && x.type === "table" ? { ...x, filter: req } : x)));
      return setActive(hit.key);
    }
    const tab: Tab = { key: newKey(), type: "table", connId: conn.id, database, schema, table, filter: req };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  /** 打开对象列表。和 Navicat 一样只用一个对象列表标签，打开别的数据库时换成那个数据库；name 是要选中的表。 */
  const openObjects = (conn: ConnView, database: string, schema: string, name?: string) => {
    const cur = tabsRef.current;
    const focus = name === undefined ? undefined : { name, n: ++focusSeq };
    const same = cur.find((x) => x.type === "objects" && x.connId === conn.id && x.database === database && x.schema === schema);
    const hit = same ?? cur.find((x) => x.type === "objects" && x.key === activeRef.current) ?? cur.find((x) => x.type === "objects");
    const key = hit?.key ?? newKey();
    if (hit) {
      if (!same || focus) setTabs((l) => l.map((x) => (x.key === key && x.type === "objects" ? { ...x, connId: conn.id, database, schema, focus } : x)));
    } else setTabs((l) => [...l, { key, type: "objects", connId: conn.id, database, schema, focus }]);
    // 对象树已经让信息面板显示点到的对象，切换标签时不再换成数据库。
    if (activeRef.current !== key) keepInfo.current = true;
    setActive(key);
  };

  const openServer = (conn: ConnView) => {
    const hit = tabsRef.current.find((x) => x.type === "server" && x.connId === conn.id);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "server", connId: conn.id, database: "" };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openUsers = (conn: ConnView) => {
    const hit = tabsRef.current.find((x) => x.type === "users" && x.connId === conn.id);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "users", connId: conn.id, database: "" };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openJobs = (conn: ConnView) => {
    const hit = tabsRef.current.find((x) => x.type === "jobs" && x.connId === conn.id);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "jobs", connId: conn.id, database: "" };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openPubSub = (conn: ConnView) => {
    const hit = tabsRef.current.find((x) => x.type === "kvpubsub" && x.connId === conn.id);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "kvpubsub", connId: conn.id, database: "" };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openAnalysis = (conn: ConnView, db: number) => {
    const database = String(db);
    const hit = tabsRef.current.find((x) => x.type === "kvanalyze" && x.connId === conn.id && x.database === database);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "kvanalyze", connId: conn.id, database };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };

  const openDesign = (conn: ConnView, database: string, schema: string, table: string) => {
    const hit =
      table &&
      tabsRef.current.find((x) => x.type === "design" && x.connId === conn.id && x.database === database && x.schema === schema && x.table === table);
    if (hit) {
      // 再次打开时重新读取表结构；有未保存的修改时保留修改，只切换过去。
      if (!dirtyRef.current[hit.key]) setTabs((l) => l.map((x) => (x.key === hit.key && x.type === "design" ? { ...x, reload: (x.reload ?? 0) + 1 } : x)));
      return setActive(hit.key);
    }
    const tab: Tab = { key: newKey(), type: "design", connId: conn.id, database, schema, table };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };
  const setDesignTable = (key: string, table: string) => setTabs((l) => l.map((x) => (x.key === key && x.type === "design" ? { ...x, table } : x)));

  const openView = (conn: ConnView, database: string, schema: string, view: string) => {
    const hit =
      view && tabsRef.current.find((x) => x.type === "view" && x.connId === conn.id && x.database === database && x.schema === schema && x.view === view);
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "view", connId: conn.id, database, schema, view };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };
  const setViewName = (key: string, view: string) => setTabs((l) => l.map((x) => (x.key === key && x.type === "view" ? { ...x, view } : x)));

  /** 能编辑的触发器在模式里不重名，保存后返回的对象不带所属的表，比较时忽略。 */
  const sameRoutine = (a: ObjRef, b: ObjRef) => objId({ ...a, table: "" }) === objId({ ...b, table: "" });
  const openRoutine = (conn: ConnView, database: string, schema: string, kind: RoutineKind, obj: ObjRef | null, table?: string) => {
    const hit =
      obj &&
      tabsRef.current.find(
        (x) => x.type === "routine" && x.connId === conn.id && x.database === database && x.schema === schema && x.obj && sameRoutine(x.obj, obj),
      );
    if (hit) return setActive(hit.key);
    const tab: Tab = { key: newKey(), type: "routine", connId: conn.id, database, schema, kind, obj, table };
    setTabs((l) => [...l, tab]);
    setActive(tab.key);
  };
  const setRoutineObj = (key: string, obj: ObjRef) => setTabs((l) => l.map((x) => (x.key === key && x.type === "routine" ? { ...x, obj } : x)));

  /** 删除或重命名了表、删除了数据库或模式后，关掉打开着的它们的表数据和对象列表标签。 */
  const objectChanged = ({ conn, database, schema }: ObjTarget, op: ObjectOp | null) => {
    if (!op) return;
    const gone = tabsRef.current.filter((x) => {
      if (
        x.connId !== conn.id ||
        x.type === "query" ||
        x.type === "server" ||
        x.type === "users" ||
        x.type === "jobs" ||
        x.type === "kvcli" ||
        x.type === "kvkey" ||
        x.type === "kvpubsub" ||
        x.type === "kvanalyze" ||
        x.type === "kvlua" ||
        x.type === "searchindices" ||
        x.type === "searchdocs" ||
        x.type === "searchconsole"
      )
        return false;
      switch (op.type) {
        case "dropDatabase":
          return x.database === op.name;
        case "dropSchema":
          return x.database === database && x.schema === op.name;
        case "drop":
          if (x.database !== database || x.schema !== schema) return false;
          if (x.type === "view") return op.obj.kind === "view" && x.view === op.obj.name;
          if (x.type === "routine") return isRoutine(op.obj.kind) && !!x.obj && sameRoutine(x.obj, op.obj);
          return (x.type === "table" || x.type === "design") && isRelation(op.obj.kind) && x.table === op.obj.name;
        case "rename":
          // 有未提交的修改时留着，关掉就找不回来了。
          return x.type === "table" && !dirtyRef.current[x.key] && x.database === database && x.schema === schema && x.table === op.name;
        default:
          return false;
      }
    });
    if (gone.length) remove(gone.map((x) => x.key));
  };

  const activeTab = tabs.find((x) => x.key === active) ?? null;

  // 切换到表、对象列表、设计器和编辑器标签时，信息面板跟着显示它们的表或数据库。
  useEffect(() => {
    const x = activeTab;
    if (keepInfo.current) {
      keepInfo.current = false;
      return;
    }
    if (!x) return;
    if (x.type === "searchdocs") {
      const list = searchStore.get().lists[x.connId];
      const kind = list?.aliases.some((a) => a.name === x.index) ? "alias" : list?.dataStreams.some((s) => s.name === x.index) ? "stream" : "index";
      setInfo({ type: "search", connId: x.connId, kind, name: x.index });
      return;
    }
    const at = { connId: x.connId, database: x.database, schema: "schema" in x ? x.schema : "" };
    const object = (obj: ObjRef): InfoTarget => ({ type: "object", ...at, obj });
    if (x.type === "objects") setInfo({ type: "database", ...at });
    else if (x.type === "table") {
      const hit = db.objects[cacheKey(x.connId, x.database, x.schema)]?.find((o) => o.name === x.table && isRelation(o.kind));
      setInfo(object({ kind: hit?.kind ?? "table", name: x.table }));
    } else if (x.type === "design" && x.table) setInfo(object({ kind: "table", name: x.table }));
    else if (x.type === "view" && x.view) setInfo(object({ kind: "view", name: x.view }));
    else if (x.type === "routine" && x.obj) setInfo(object(x.obj));
  }, [active]);

  // 主界面的快捷键。编辑器和表格已经处理过的按键、打开着对话框时不处理。
  const km = useKeymap();
  const keys = useRef({ activeTab, close, newQueryAt, byId, km, onSettings });
  keys.current = { activeTab, close, newQueryAt, byId, km, onSettings };
  useEffect(() => {
    if (!visible) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || document.querySelector('[role="dialog"]')) return;
      const k = keys.current;
      const hit = (id: CommandId) => isHotkey(e, k.km, id);
      const cur = k.activeTab;
      if (hit("quickOpen")) setQuickOpen(true);
      else if (hit("openSettings")) k.onSettings();
      else if (hit("closeTab") && cur) k.close([cur.key]);
      else if (hit("newQuery") && cur) {
        const c = k.byId.get(cur.connId);
        if (!c) return;
        k.newQueryAt(c, cur);
      } else if ((hit("nextTab") || hit("prevTab")) && cur) {
        const list = tabsRef.current;
        const i = list.findIndex((x) => x.key === cur.key);
        setActive(list[(i + (hit("nextTab") ? 1 : list.length - 1)) % list.length].key);
      } else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [visible]);

  const baseTitle = (x: Tab) => {
    if (x.type === "table") return x.table;
    if (x.type === "design") return x.table || t("design.newTable");
    if (x.type === "view") return x.view || t("view.newView");
    if (x.type === "routine") return x.obj ? objLabel(x.obj) : t(NEW_ROUTINE_TITLE[x.kind]);
    if (x.type === "objects") {
      const c = byId.get(x.connId);
      return t("objects.title", { name: x.schema || (c?.caps.databases ? x.database : (c?.name ?? "")) });
    }
    if (x.type === "server") return t("server.title", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "users") return t("users.title", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "jobs") return t("jobs.title", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "kvcli") return t("kv.console.title", { n: x.n });
    if (x.type === "kvlua") return t("kv.lua.title", { n: x.n });
    if (x.type === "kvpubsub") return t("kv.pubsub.title", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "kvanalyze") return t("kv.analyze.tabTitle", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "kvkey") return bytesLabel(x.name);
    if (x.type === "searchindices") return t("search.indices.title", { name: byId.get(x.connId)?.name ?? "" });
    if (x.type === "searchdocs") return x.index;
    if (x.type === "searchconsole") return x.saved ? x.saved.name : t("query.title", { n: x.n });
    return x.saved ? x.saved.name : x.path ? fileName(x.path) : t("query.title", { n: x.n });
  };
  const title = (x: Tab) => (dirty[x.key] ? `${baseTitle(x)} *` : baseTitle(x));
  const setSaved = (key: string, saved: SavedRef) =>
    setTabs((l) =>
      l.map((x) => (x.key !== key ? x : x.type === "query" ? { ...x, saved, path: undefined } : x.type === "searchconsole" ? { ...x, saved } : x)),
    );
  /** 查询标签换了连接或数据库。 */
  const setQueryTarget = (key: string, connId: string, database: string) => {
    const tab = tabsRef.current.find((x) => x.key === key);
    if (tab?.type !== "query" || (tab.connId === connId && tab.database === database)) return;
    if (tab.path && tab.connId !== connId) addRecentFile({ path: tab.path, connId, database });
    setTabs((l) => l.map((x) => (x.key === key && x.type === "query" ? { ...x, connId, database } : x)));
  };
  const items: TabItem[] = tabs.map((x) => {
    const c = byId.get(x.connId);
    const dbName = c?.caps.model === "keyValue" ? t("kv.dbName", { n: x.database }) : x.database;
    const where = [c?.name, x.database && c?.caps.databases ? dbName : "", x.type === "objects" ? x.schema : ""].filter(Boolean).join(" · ");
    return {
      key: x.key,
      title: title(x),
      tooltip:
        x.type === "table" && c ? `${where} · ${qualified(c.kind, x.database, x.schema, x.table)}` : `${x.type === "query" && x.path ? x.path : title(x)} · ${where}`,
      icon:
        x.type === "query" ? (
          <FileCode2 size={13} className="shrink-0 text-muted" />
        ) : x.type === "objects" ? (
          <LayoutList size={13} className="shrink-0 text-muted" />
        ) : x.type === "server" ? (
          <Activity size={13} className="shrink-0 text-emerald-600 dark:text-emerald-400" />
        ) : x.type === "users" ? (
          <UserCog size={13} className="shrink-0 text-violet-600 dark:text-violet-400" />
        ) : x.type === "jobs" ? (
          <CalendarClock size={13} className="shrink-0 text-amber-600 dark:text-amber-400" />
        ) : x.type === "design" ? (
          <PencilRuler size={13} className="shrink-0 text-sky-600 dark:text-sky-400" />
        ) : x.type === "view" ? (
          <ObjectIcon kind="view" size={13} />
        ) : x.type === "routine" ? (
          <ObjectIcon kind={x.kind} size={13} />
        ) : x.type === "kvcli" ? (
          <SquareTerminal size={13} className="shrink-0 text-muted" />
        ) : x.type === "kvpubsub" ? (
          <Radio size={13} className="shrink-0 text-violet-600 dark:text-violet-400" />
        ) : x.type === "kvlua" ? (
          <ScrollText size={13} className="shrink-0 text-sky-600 dark:text-sky-400" />
        ) : x.type === "kvanalyze" ? (
          <ChartColumnBig size={13} className="shrink-0 text-amber-600 dark:text-amber-400" />
        ) : x.type === "kvkey" ? (
          <KeyTypeIcon type={x.keyType} size={13} />
        ) : x.type === "searchindices" ? (
          <Layers size={13} className="shrink-0 text-teal-600 dark:text-teal-400" />
        ) : x.type === "searchdocs" ? (
          <Rows3 size={13} className="shrink-0 text-teal-600 dark:text-teal-400" />
        ) : x.type === "searchconsole" ? (
          <SquareTerminal size={13} className="shrink-0 text-muted" />
        ) : (
          <Table2 size={13} className="shrink-0 text-sky-600 dark:text-sky-400" />
        ),
      busy: busy[x.key],
      danger: c?.production,
    };
  });

  const setTabBusy = (key: string) => (v: boolean) => setBusy((b) => (!!b[key] === v ? b : { ...b, [key]: v }));
  const setTabDirty = (key: string) => (v: boolean) => setDirty((b) => (!!b[key] === v ? b : { ...b, [key]: v }));

  return (
    <ObjectActionsProvider
      onOpenQuery={(c, d, sql, run) => newQuery(c, d, sql, undefined, run)}
      onOpenDesign={openDesign}
      onOpenView={openView}
      onOpenRoutine={openRoutine}
      onChanged={objectChanged}
    >
    <div className={cx("flex min-h-0 flex-1 flex-col", !visible && "hidden")}>
    <div className="flex min-h-0 flex-1">
      <ObjectTree
        size={treeSize}
        hidden={!treeOpen}
        onOpenTable={openTable}
        onNewQuery={(c, d, sql) => {
          // 树里没选中表时，按当前打开的同一数据库的表数据标签预填。
          const cur = activeTab;
          if (!sql && cur?.type === "table" && cur.connId === c.id && cur.database === d) newQueryAt(c, cur);
          else newQuery(c, d, sql);
        }}
        activeConn={activeTab ? (byId.get(activeTab.connId) ?? null) : null}
        onNewQueryActive={() => {
          const c = activeTab && byId.get(activeTab.connId);
          if (c && activeTab) newQueryAt(c, activeTab);
        }}
        onOpenSaved={openSaved}
        onOpenObjects={openObjects}
        onOpenServer={openServer}
        onOpenUsers={openUsers}
        onOpenJobs={openJobs}
        onOpenPubSub={openPubSub}
        onOpenAnalysis={openAnalysis}
        onOpenLua={newLua}
        onOpenKey={openKey}
        onOpenConsole={(c, d, text) => newConsole(c, String(d), text)}
        onOpenSearchIndices={openSearchIndices}
        onOpenSearchDocs={openSearchDocs}
        onOpenSearchConsole={openSearchConsole}
        onSelect={(tg) => {
          treeSel.current = tg;
          setTreeTarget(tg);
        }}
        onFocus={setInfo}
      />
      <main className="flex min-w-0 flex-1 flex-col">
        {tabs.length > 0 && (
          <TabBar
            tabs={items}
            active={active}
            onSelect={setActive}
            onClose={(k) => close([k])}
            onReorder={(order) => setTabs((l) => order.map((k) => l.find((x) => x.key === k)!).filter(Boolean))}
            menu={(k) => {
              const i = tabs.findIndex((x) => x.key === k);
              const tab = tabs[i];
              const c = tab && byId.get(tab.connId);
              return [
                ...(c
                  ? [
                      {
                        label: t(c.caps.model === "keyValue" ? "kv.console.new" : "query.new"),
                        onClick: () => newQueryAt(c, tab),
                      },
                    ]
                  : []),
                { label: t("tab.close"), divider: !!c, onClick: () => close([k]) },
                { label: t("tab.closeOthers"), disabled: tabs.length < 2, onClick: () => close(tabs.filter((x) => x.key !== k).map((x) => x.key)) },
                { label: t("tab.closeRight"), disabled: i === tabs.length - 1, onClick: () => close(tabs.slice(i + 1).map((x) => x.key)) },
                { label: t("tab.closeAll"), onClick: () => close(tabs.map((x) => x.key)) },
              ];
            }}
          />
        )}
        <div className="relative min-h-0 flex-1 overflow-hidden">
          {tabs.map((x) => {
            const c = byId.get(x.connId);
            if (!c || !mounted.current.has(x.key)) return null;
            return (
              <div key={x.key} className={cx("absolute inset-0 flex flex-col", x.key !== active && "invisible")}>
                <TabKeyContext.Provider value={x.key}>
                  {x.type === "query" ? (
                    <QueryTab
                      conn={c}
                      database={x.database}
                      initialSql={x.sql}
                      initialDirty={x.dirty}
                      path={x.path}
                      saved={x.saved}
                      name={baseTitle(x)}
                      active={visible && x.key === active}
                      onBusy={setTabBusy(x.key)}
                      onDirty={setTabDirty(x.key)}
                      onDraft={setDraft(x.key)}
                      onSaved={(ref) => setSaved(x.key, ref)}
                      autoRun={x.run}
                      onOpenTable={(d, s, tbl, f) => openTable(c, d, s, tbl, f)}
                      onConn={(id, d) => setQueryTarget(x.key, id, d)}
                      onDatabase={(d) => setQueryTarget(x.key, x.connId, d)}
                      onStatus={(s) => setRunStatus(x.key, s)}
                    />
                  ) : x.type === "view" ? (
                    <ViewEditor
                      conn={c}
                      database={x.database}
                      schema={x.schema}
                      view={x.view}
                      onDirty={setTabDirty(x.key)}
                      onSaved={(name) => setViewName(x.key, name)}
                    />
                  ) : x.type === "routine" ? (
                    <RoutineEditor
                      conn={c}
                      database={x.database}
                      schema={x.schema}
                      kind={x.kind}
                      obj={x.obj}
                      table={x.table}
                      onDirty={setTabDirty(x.key)}
                      onSaved={(obj) => setRoutineObj(x.key, obj)}
                    />
                  ) : x.type === "kvcli" ? (
                    <KvConsole
                      conn={c}
                      database={Number(x.database)}
                      initialText={x.text}
                      autoRun={x.run}
                      active={visible && x.key === active}
                      onBusy={setTabBusy(x.key)}
                      onDirty={setTabDirty(x.key)}
                      onDraft={setDraft(x.key)}
                      onOpenPubSub={() => openPubSub(c)}
                    />
                  ) : x.type === "kvpubsub" ? (
                    <PubSubTab conn={c} />
                  ) : x.type === "kvlua" ? (
                    <LuaTab
                      conn={c}
                      database={Number(x.database)}
                      initial={x.draft}
                      active={visible && x.key === active}
                      onBusy={setTabBusy(x.key)}
                      onDraft={(d) => setDraft(x.key)(JSON.stringify(d))}
                    />
                  ) : x.type === "kvanalyze" ? (
                    <KeyAnalysisTab conn={c} database={Number(x.database)} onOpenKey={(d, k, ty) => openKey(c, d, k, ty)} />
                  ) : x.type === "kvkey" ? (
                    <KeyTab
                      conn={c}
                      db={Number(x.database)}
                      name={x.name}
                      keyType={x.keyType}
                      onDirty={setTabDirty(x.key)}
                      onType={(keyType) => setTabs((l) => l.map((y) => (y.key === x.key && y.type === "kvkey" ? { ...y, keyType } : y)))}
                      onOpenConsole={(text) => newConsole(c, x.database, text)}
                      onFacts={(f) => setTabFacts(x.key, f)}
                    />
                  ) : x.type === "searchindices" ? (
                    <SearchIndicesTab
                      conn={c}
                      active={visible && x.key === active}
                      onOpenDocs={(index) => openSearchDocs(c, index)}
                      onOpenConsole={(text) => openSearchConsole(c, text)}
                    />
                  ) : x.type === "searchdocs" ? (
                    <SearchDocsTab
                      conn={c}
                      index={x.index}
                      active={visible && x.key === active}
                      onBusy={setTabBusy(x.key)}
                      onDirty={setTabDirty(x.key)}
                      onStatus={(s) => setRunStatus(x.key, s)}
                    />
                  ) : x.type === "searchconsole" ? (
                    <SearchConsole
                      conn={c}
                      initialText={x.text}
                      initialMode={x.mode}
                      initialDirty={x.dirty}
                      saved={x.saved}
                      name={baseTitle(x)}
                      append={x.append}
                      active={visible && x.key === active}
                      onBusy={setTabBusy(x.key)}
                      onDirty={setTabDirty(x.key)}
                      onDraft={setDraft(x.key)}
                      onMode={(mode) => setTabs((l) => l.map((y) => (y.key === x.key && y.type === "searchconsole" ? { ...y, mode } : y)))}
                      onSaved={(ref) => setSaved(x.key, ref)}
                    />
                  ) : x.type === "server" ? (
                    <ServerTab conn={c} active={visible && x.key === active} />
                  ) : x.type === "users" ? (
                    <UsersTab conn={c} onDirty={setTabDirty(x.key)} />
                  ) : x.type === "jobs" ? (
                    <JobsTab conn={c} active={visible && x.key === active} onDirty={setTabDirty(x.key)} />
                  ) : x.type === "objects" ? (
                    <ObjectsTab
                      conn={c}
                      database={x.database}
                      schema={x.schema}
                      focus={x.focus}
                      onOpenTable={openTable}
                      onNewQuery={(cn, d, sql) => newQuery(cn, d, sql)}
                      onFocus={setInfo}
                    />
                  ) : x.type === "design" ? (
                    <TableDesigner
                      conn={c}
                      database={x.database}
                      schema={x.schema}
                      table={x.table}
                      reload={x.reload}
                      onDirty={setTabDirty(x.key)}
                      onSaved={(name) => setDesignTable(x.key, name)}
                    />
                  ) : (
                    <TableTab
                      conn={c}
                      database={x.database}
                      schema={x.schema}
                      table={x.table}
                      active={visible && x.key === active}
                      filterRequest={x.filter}
                      onBusy={setTabBusy(x.key)}
                      onDirty={setTabDirty(x.key)}
                      onOpenTable={(d, s, tbl, f) => openTable(c, d, s, tbl, f)}
                      onStatus={(s) => setRunStatus(x.key, s)}
                      onClose={() => remove([x.key])}
                    />
                  )}
                </TabKeyContext.Provider>
              </div>
            );
          })}
          {tabs.length === 0 && (
            <div className="flex h-full flex-col items-center justify-center text-center">
              <img src="/logo.svg" alt="" className="pointer-events-none size-14 opacity-80" />
              <div className="mt-4 text-[15px] font-semibold">{t("workbench.welcome")}</div>
              <div className="mt-1.5 max-w-sm text-xs leading-relaxed text-muted">{t("workbench.hint")}</div>
              <div className="mt-5 grid grid-cols-[auto_auto] gap-x-6 gap-y-1.5 text-xs text-muted">
                {(
                  [
                    ["run", "workbench.keyRun"],
                    ["runAll", "workbench.keyRunAll"],
                    ["newQuery", "workbench.keyNewQuery"],
                    ["closeTab", "workbench.keyClose"],
                    ["quickOpen", "workbench.keyQuickOpen"],
                  ] as const
                )
                  .filter(([id]) => hotkey(km, id))
                  .map(([id, label]) => (
                    <div key={id} className="contents">
                      <kbd className="justify-self-end rounded border border-line bg-surface px-1.5 font-mono text-[11px]">{hotkey(km, id)}</kbd>
                      <span className="justify-self-start">{t(label)}</span>
                    </div>
                  ))}
              </div>
              <button type="button" className="mt-4 text-xs text-accent hover:underline" onClick={() => onSettings("keys")}>
                {t("workbench.allKeys")}
              </button>
            </div>
          )}
        </div>
      </main>
      {infoOpen && <InfoPanel size={infoSize} target={info} onClose={() => onInfoOpen(false)} onOpenQuery={(c, d, sql) => newQuery(c, d, sql)} />}
    </div>
      <StatusBar
        conn={(activeTab ? byId.get(activeTab.connId) : treeTarget && byId.get(treeTarget.connId)) ?? null}
        database={activeTab?.database ?? treeTarget?.database ?? ""}
        tabKey={active}
        active={visible}
        treeWidth={treeSize[0]}
        treeOpen={treeOpen}
        onTreeOpen={onTreeOpen}
        infoWidth={infoSize[0]}
        infoOpen={infoOpen}
        onInfoOpen={onInfoOpen}
      />

      <QuickOpen
        open={quickOpen}
        onClose={() => setQuickOpen(false)}
        onOpenConn={openConnQuery}
        onOpenTable={(c, r) => openTable(c, r.database, r.schema, r.name)}
        onOpenFile={openRecent}
      />
      <Confirm
        open={!!closing}
        title={t("tab.busyTitle")}
        message={closing?.some((k) => busy[k]) ? t("tab.busyMessage") : t("tab.dirtyMessage")}
        confirmText={t("tab.close")}
        danger
        onConfirm={() => closing && remove(closing)}
        onClose={() => setClosing(null)}
      />
      <Confirm
        open={!!closingConn}
        title={t("conn.close")}
        message={tabs.some((x) => x.connId === closingConn && busy[x.key]) ? t("tab.busyMessage") : t("tab.dirtyMessage")}
        confirmText={t("conn.close")}
        danger
        onConfirm={() => closingConn && void db.close(closingConn, true)}
        onClose={() => setClosingConn(null)}
      />
      <Confirm
        open={!!closingDb}
        title={t("obj.closeDatabase")}
        message={closingDb && tabs.some((x) => inDb(x, closingDb.connId, closingDb.database) && busy[x.key]) ? t("tab.busyMessage") : t("tab.dirtyMessage")}
        confirmText={t("obj.closeDatabase")}
        danger
        onConfirm={() => closingDb && void db.closeDatabase(closingDb.connId, closingDb.database, true)}
        onClose={() => setClosingDb(null)}
      />
    </div>
    {view === "data" && (
      <main className="flex min-h-0 flex-1 flex-col">
        <DataManage
          kind={dataKind}
          source={() => {
            const tg = treeSel.current;
            const c = tg && byId.get(tg.connId);
            return c && tg && c.caps.model === "sql" ? { conn: c, database: tg.database, schema: tg.schema } : null;
          }}
          onBack={() => onView("main")}
        />
      </main>
    )}
    </ObjectActionsProvider>
  );
}
