import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from "react";
import { dbApi, ErrorCode, errorCode, errorMessage } from "./api";
import { searchStore } from "./search";
import { useConns, useToast } from "./store";
import type { Capabilities, ConnView, DbObject, OpenInfo } from "./types";

/** 打开着的连接。 */
export interface ConnState {
  status: "opening" | "open";
  info?: OpenInfo;
}

/** 不保存密码的连接打开时询问密码。error 是上一次输入的密码失败的原因。 */
export interface PasswordPrompt {
  conn: ConnView;
  error?: string;
  answer: (password: string | null) => void;
}

interface DbCtx {
  states: Record<string, ConnState>;
  /** 打开连接，已打开时直接返回；取消输入密码或失败时返回 null（失败已提示）。 */
  open: (connId: string) => Promise<OpenInfo | null>;
  /** 有标签正在执行或有未提交的修改时先由 onClosing 确认；force 时直接关闭。 */
  close: (connId: string, force?: boolean) => Promise<void>;
  /** 连接被修改或删除后，后端已经关闭了它的会话，这里清掉界面上的状态；标签保留，下次使用时重新连接。 */
  forget: (connId: string) => void;
  /** 打开着的数据库，键是 cacheKey(连接, 数据库)；只记录有多个数据库的关系型连接（hasDatabases）。 */
  openDbs: ReadonlySet<string>;
  /** 打开数据库并读取它的模式或对象列表；读取失败（已提示）或期间被关闭时返回 false。 */
  openDatabase: (connId: string, database: string) => Promise<boolean>;
  /** 只记为打开，不读取：打开了这个数据库的标签时用。 */
  markDatabase: (connId: string, database: string) => void;
  /** 关闭数据库，连接保持打开。有标签正在执行或有未提交的修改时先由 onDatabaseClosing 确认；force 时直接关闭。 */
  closeDatabase: (connId: string, database: string, force?: boolean) => Promise<void>;
  /** 重新读取数据库列表，清掉对象缓存。 */
  refresh: (connId: string) => Promise<void>;
  schemas: Record<string, string[]>;
  /** 失败时返回 false。 */
  loadSchemas: (connId: string, database: string, force?: boolean) => Promise<boolean>;
  objects: Record<string, DbObject[]>;
  /** objects 里没有带上、在后台补读的表注释：表名 → 注释，键和 objects 相同。 */
  comments: Record<string, Record<string, string>>;
  /** 失败时返回 false；quiet 时失败不提示（用于补全这类后台读取）。 */
  loadObjects: (connId: string, database: string, schema: string, force?: boolean, quiet?: boolean) => Promise<boolean>;
  /** 执行 DDL 后重新读取这个连接已经读取过的模式和对象列表。 */
  reloadObjects: (connId: string) => void;
  loading: Record<string, boolean>;
  /** 用户关闭连接时通知，用来关掉它的标签。 */
  onClosed: (fn: (connId: string) => void) => () => void;
  /** 用户关闭连接前询问，返回 false 时不关闭，由它确认后再强制关闭。 */
  onClosing: (fn: (connId: string) => boolean) => () => void;
  /** 同 onClosed、onClosing，关闭的是一个数据库。 */
  onDatabaseClosed: (fn: (connId: string, database: string) => void) => () => void;
  onDatabaseClosing: (fn: (connId: string, database: string) => boolean) => () => void;
  /** 最近一次打开这个连接失败的错误；成功或取消后为空。 */
  openError: (connId: string) => unknown;
  prompt: PasswordPrompt | null;
}

const DbContext = createContext<DbCtx>(null!);
export const useDb = () => useContext(DbContext);

/** 缓存的键：连接、数据库、模式。 */
export const cacheKey = (...parts: string[]) => parts.join("\u0000");

/** 有多个数据库的关系型连接：数据库可以单独打开、关闭和分组。 */
export const hasDatabases = (c: ConnView) => c.caps.model === "sql" && c.caps.databases;

/** 系统库排到最后，其余保持原来的顺序。 */
export const systemLast = (caps: Capabilities, databases: string[]) =>
  [...databases].sort((a, b) => +caps.systemDatabases.includes(a) - +caps.systemDatabases.includes(b));

export function DbProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const { conns } = useConns();
  const connsRef = useRef(conns);
  connsRef.current = conns;
  const [states, setStates] = useState<Record<string, ConnState>>({});
  const statesRef = useRef(states);
  statesRef.current = states;
  const [schemas, setSchemas] = useState<Record<string, string[]>>({});
  const [objects, setObjects] = useState<Record<string, DbObject[]>>({});
  const [comments, setComments] = useState<Record<string, Record<string, string>>>({});
  const [loading, setLoading] = useState<Record<string, boolean>>({});
  /** 几个连接同时要输入密码时依次询问。 */
  const [prompts, setPrompts] = useState<PasswordPrompt[]>([]);
  const prompt = prompts[0] ?? null;
  const pending = useRef(new Map<string, Promise<OpenInfo | null>>());
  /** 打开失败时留给调用方判断原因（例如数据库已被删除）；成功或取消后清掉。 */
  const openErrors = useRef(new Map<string, unknown>());
  const closedListeners = useRef(new Set<(id: string) => void>());
  const closingListeners = useRef(new Set<(id: string) => boolean>());
  const dbClosedListeners = useRef(new Set<(id: string, database: string) => void>());
  const dbClosingListeners = useRef(new Set<(id: string, database: string) => boolean>());
  const [openDbs, setOpenDbs] = useState<ReadonlySet<string>>(new Set());
  /** 和 openDbs 一致，更新后立即可读。 */
  const openDbsRef = useRef(openDbs);
  const updateDbs = (next: ReadonlySet<string>) => {
    openDbsRef.current = next;
    setOpenDbs(next);
  };
  const dropDbs = (gone: (key: string) => boolean) => {
    const next = new Set([...openDbsRef.current].filter((k) => !gone(k)));
    if (next.size !== openDbsRef.current.size) updateDbs(next);
  };

  /** 同时更新 ref，紧接着调用 open 时能看到最新状态。 */
  const setState = (id: string, s: ConnState | null) => {
    const apply = (cur: Record<string, ConnState>) => {
      const next = { ...cur };
      if (s) next[id] = s;
      else delete next[id];
      return next;
    };
    statesRef.current = apply(statesRef.current);
    setStates(apply);
  };

  /** 清掉连接的缓存；传了 database 时只清这个数据库的。 */
  const dropCaches = (id: string, database?: string) => {
    const prefix = database === undefined ? cacheKey(id, "") : cacheKey(id, database, "");
    const keep = <T,>(m: Record<string, T>) => Object.fromEntries(Object.entries(m).filter(([k]) => !(k + "\u0000").startsWith(prefix)));
    setSchemas(keep);
    setObjects(keep);
    setComments(keep);
    if (database === undefined) searchStore.forget(id);
  };

  const ask = (conn: ConnView, error?: string) =>
    new Promise<string | null>((resolve) => {
      const p: PasswordPrompt = {
        conn,
        error,
        answer: (pw) => {
          setPrompts((l) => l.filter((x) => x !== p));
          resolve(pw);
        },
      };
      setPrompts((l) => [...l, p]);
    });

  const open = useCallback(async (id: string) => {
    const cur = statesRef.current[id];
    if (cur?.status === "open" && cur.info) return cur.info;
    const running = pending.current.get(id);
    if (running) return running;
    const conn = connsRef.current.find((c) => c.id === id);
    if (!conn) return null;
    const task = (async () => {
      setState(id, { status: "opening" });
      let password: string | undefined;
      for (;;) {
        try {
          const info = await dbApi.open(id, password);
          openErrors.current.delete(id);
          setState(id, { status: "open", info });
          return info;
        } catch (e) {
          const code = errorCode(e);
          const retry = code === ErrorCode.connPasswordRequired || (password !== undefined && code === ErrorCode.dbConnectFailed);
          if (!retry) {
            setState(id, null);
            openErrors.current.set(id, e);
            toast.error(e);
            return null;
          }
          const pw = await ask(conn, password !== undefined ? errorMessage(e) : undefined);
          if (pw === null) {
            setState(id, null);
            openErrors.current.delete(id);
            return null;
          }
          password = pw;
        }
      }
    })();
    pending.current.set(id, task);
    try {
      return await task;
    } finally {
      pending.current.delete(id);
    }
  }, []);

  const forget = useCallback((id: string) => {
    setState(id, null);
    dropCaches(id);
  }, []);

  const close = useCallback(
    async (id: string, force?: boolean) => {
      if (!force && ![...closingListeners.current].every((f) => f(id))) return;
      forget(id);
      dropDbs((k) => k.startsWith(cacheKey(id, "")));
      closedListeners.current.forEach((f) => f(id));
      await dbApi.close(id).catch(toast.error);
    },
    [forget],
  );

  /** 后端已经关闭了这个连接（例如在别处修改了连接）时，界面上也当作关闭，不提示。失败时返回 false。 */
  const track = async (id: string, key: string, fn: () => Promise<void>, quiet?: boolean) => {
    setLoading((l) => ({ ...l, [key]: true }));
    try {
      await fn();
      return true;
    } catch (e) {
      if (errorCode(e) === ErrorCode.sessionNotFound) forget(id);
      else if (!quiet) toast.error(e);
      return false;
    } finally {
      setLoading((l) => {
        const next = { ...l };
        delete next[key];
        return next;
      });
    }
  };

  const refresh = useCallback(async (id: string) => {
    const cur = statesRef.current[id];
    if (cur?.status !== "open" || !cur.info) return;
    const info = cur.info;
    await track(id, id, async () => {
      const databases = await dbApi.databases(id);
      const read = (m: Record<string, unknown>) =>
        Object.keys(m)
          .filter((k) => k.startsWith(id + "\u0000"))
          .map((k) => k.split("\u0000"))
          .filter(([, d]) => d === "main" || databases.includes(d));
      const [schemas, objects] = [read(schemasRef.current), read(objectsRef.current)];
      dropCaches(id);
      setState(id, { status: "open", info: { ...info, databases } });
      const alive = new Set(databases.map((d) => cacheKey(id, d)));
      dropDbs((k) => k.startsWith(cacheKey(id, "")) && !alive.has(k));
      // 展开着的数据库重新读取，不然下面是空的。
      for (const [, d] of schemas) void loadSchemas(id, d, true);
      for (const [, d, s] of objects) void loadObjects(id, d, s, true, true);
    });
  }, []);

  const schemasRef = useRef(schemas);
  schemasRef.current = schemas;
  const loadSchemas = useCallback(async (id: string, database: string, force?: boolean) => {
    const key = cacheKey(id, database);
    if (!force && (schemasRef.current[key] || loadingRef.current[key])) return true;
    return track(id, key, async () => {
      const list = await dbApi.schemas(id, database);
      setSchemas((m) => ({ ...m, [key]: list }));
    });
  }, []);

  const objectsRef = useRef(objects);
  objectsRef.current = objects;
  const loadingRef = useRef(loading);
  loadingRef.current = loading;
  const loadObjects = useCallback(async (id: string, database: string, schema: string, force?: boolean, quiet?: boolean) => {
    const key = cacheKey(id, database, schema);
    if (!force && (objectsRef.current[key] || loadingRef.current[key])) return true;
    return track(
      id,
      key,
      async () => {
        const list = await dbApi.objects(id, database, schema);
        setObjects((m) => ({ ...m, [key]: list }));
        dbApi
          .tableComments(id, database, schema)
          .then((pairs) => setComments((m) => (pairs.length || m[key] ? { ...m, [key]: Object.fromEntries(pairs) } : m)))
          .catch(() => {});
      },
      quiet,
    );
  }, []);

  const reloadObjects = useCallback((id: string) => {
    const mine = (m: Record<string, unknown>) =>
      Object.keys(m)
        .filter((k) => k.startsWith(id + "\u0000"))
        .map((k) => k.split("\u0000"));
    for (const [, database] of mine(schemasRef.current)) loadSchemas(id, database, true);
    for (const [, database, schema] of mine(objectsRef.current)) loadObjects(id, database, schema, true, true);
  }, []);

  const markDatabase = useCallback((id: string, database: string) => {
    const key = cacheKey(id, database);
    if (!openDbsRef.current.has(key)) updateDbs(new Set(openDbsRef.current).add(key));
  }, []);

  const openDatabase = useCallback(async (id: string, database: string) => {
    const conn = connsRef.current.find((c) => c.id === id);
    if (!conn) return false;
    const key = cacheKey(id, database);
    const was = openDbsRef.current.has(key);
    markDatabase(id, database);
    const ok = await (conn.caps.schemas ? loadSchemas(id, database) : loadObjects(id, database, ""));
    // 读不出来就不算打开；原来已经打开的（例如有它的标签）不变。
    if (!ok && !was) dropDbs((k) => k === key);
    return ok && openDbsRef.current.has(key);
  }, []);

  const closeDatabase = useCallback(async (id: string, database: string, force?: boolean) => {
    if (!force && ![...dbClosingListeners.current].every((f) => f(id, database))) return;
    const key = cacheKey(id, database);
    dropDbs((k) => k === key);
    dropCaches(id, database);
    dbClosedListeners.current.forEach((f) => f(id, database));
    await dbApi.closeDatabase(id, database).catch(toast.error);
  }, []);

  const onDatabaseClosed = useCallback((fn: (id: string, database: string) => void) => {
    dbClosedListeners.current.add(fn);
    return () => {
      dbClosedListeners.current.delete(fn);
    };
  }, []);

  const onDatabaseClosing = useCallback((fn: (id: string, database: string) => boolean) => {
    dbClosingListeners.current.add(fn);
    return () => {
      dbClosingListeners.current.delete(fn);
    };
  }, []);

  const onClosed = useCallback((fn: (id: string) => void) => {
    closedListeners.current.add(fn);
    return () => {
      closedListeners.current.delete(fn);
    };
  }, []);

  const onClosing = useCallback((fn: (id: string) => boolean) => {
    closingListeners.current.add(fn);
    return () => {
      closingListeners.current.delete(fn);
    };
  }, []);

  const value = useMemo(
    () => ({
      states,
      open,
      close,
      forget,
      openDbs,
      openDatabase,
      markDatabase,
      closeDatabase,
      refresh,
      schemas,
      loadSchemas,
      objects,
      comments,
      loadObjects,
      reloadObjects,
      loading,
      onClosed,
      onClosing,
      onDatabaseClosed,
      onDatabaseClosing,
      openError: (id: string) => openErrors.current.get(id),
      prompt,
    }),
    [states, open, close, forget, openDbs, refresh, schemas, loadSchemas, objects, comments, loadObjects, reloadObjects, loading, onClosed, onClosing, prompt],
  );
  return <DbContext.Provider value={value}>{children}</DbContext.Provider>;
}
