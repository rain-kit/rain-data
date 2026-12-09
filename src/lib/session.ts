import { useCallback, useEffect, useRef, useState } from "react";
import { ErrorCode, errorCode, tabApi } from "./api";
import { useDb } from "./db";

/** 取消输入密码时抛出，调用方不用提示。 */
export class Cancelled extends Error {}

export const isCancelled = (e: unknown) => e instanceof Cancelled;

/**
 * 标签独占的会话：第一次使用时打开连接（必要时询问密码）并新建会话，卸载时关闭。
 * 连接被关闭或修改后会话会失效，call 遇到“会话不存在”时重新建立再试一次。
 * connId 变化（查询标签换了连接）时关闭旧会话，数据库换成 initialDatabase，下次使用时在新连接上建立。
 */
export function useTabSession(connId: string, initialDatabase: string) {
  const db = useDb();
  const id = useRef<string | null>(null);
  const opening = useRef<Promise<string> | null>(null);
  const disposed = useRef(false);
  const [current, setCurrent] = useState({ connId, database: initialDatabase });
  if (current.connId !== connId) setCurrent({ connId, database: initialDatabase });
  const database = current.connId === connId ? current.database : initialDatabase;
  const databaseRef = useRef(database);
  databaseRef.current = database;
  const dbRef = useRef(db);
  dbRef.current = db;
  /** 会话所在的连接。 */
  const connRef = useRef(connId);
  const setDatabase = useCallback((name: string) => setCurrent({ connId: connRef.current, database: name }), []);

  useEffect(() => {
    if (connRef.current === connId) return;
    connRef.current = connId;
    const sid = id.current;
    id.current = null;
    opening.current = null;
    if (sid) tabApi.close(sid).catch(() => {});
  }, [connId]);

  const ensure = useCallback(async (): Promise<string> => {
    if (id.current) return id.current;
    if (opening.current) return opening.current;
    const task = (async () => {
      for (let retried = false; ; retried = true) {
        const info = await dbRef.current.open(connId);
        if (!info) throw new Cancelled();
        let tab;
        try {
          tab = await tabApi.open(connId, databaseRef.current);
        } catch (e) {
          // 界面上是打开的，后端已经关闭了这个连接（例如在别处修改了连接）：重新打开一次。
          if (retried || errorCode(e) !== ErrorCode.sessionNotFound) throw e;
          dbRef.current.forget(connId);
          continue;
        }
        if (disposed.current || connRef.current !== connId) {
          tabApi.close(tab.id).catch(() => {});
          throw new Cancelled();
        }
        id.current = tab.id;
        setDatabase(tab.database);
        return tab.id;
      }
    })();
    opening.current = task;
    try {
      return await task;
    } finally {
      if (opening.current === task) opening.current = null;
    }
  }, [connId]);

  const call = useCallback(
    async <T>(fn: (sessionId: string) => Promise<T>): Promise<T> => {
      const sid = await ensure();
      try {
        return await fn(sid);
      } catch (e) {
        if (errorCode(e) !== ErrorCode.sessionNotFound) throw e;
        id.current = null;
        return fn(await ensure());
      }
    },
    [ensure],
  );

  /** 丢掉当前会话，下次 call 重新连接。连接已经在后端关掉时用。 */
  const reset = useCallback(() => {
    const sid = id.current;
    id.current = null;
    opening.current = null;
    if (sid) tabApi.close(sid).catch(() => {});
  }, []);

  /** 切换数据库；还没有会话时只记下来，建立会话时使用。 */
  const switchDatabase = useCallback(
    async (name: string) => {
      if (id.current) await call((sid) => tabApi.use(sid, name));
      setDatabase(name);
    },
    [call],
  );

  useEffect(() => {
    disposed.current = false;
    return () => {
      disposed.current = true;
      const sid = id.current;
      id.current = null;
      if (sid) tabApi.close(sid).catch(() => {});
    };
  }, []);

  return { ensure, call, reset, database, setDatabase, switchDatabase, currentId: () => id.current };
}
