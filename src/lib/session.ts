import { useCallback, useEffect, useRef, useState } from "react";
import { ErrorCode, errorCode, tabApi } from "./api";
import { useDb } from "./db";

/** 取消输入密码时抛出，调用方不用提示。 */
export class Cancelled extends Error {}

export const isCancelled = (e: unknown) => e instanceof Cancelled;

/**
 * 标签独占的会话：第一次使用时打开连接（必要时询问密码）并新建会话，卸载时关闭。
 * 连接被关闭或修改后会话会失效，call 遇到“会话不存在”时重新建立再试一次。
 */
export function useTabSession(connId: string, initialDatabase: string) {
  const db = useDb();
  const id = useRef<string | null>(null);
  const opening = useRef<Promise<string> | null>(null);
  const disposed = useRef(false);
  const [database, setDatabase] = useState(initialDatabase);
  const databaseRef = useRef(database);
  databaseRef.current = database;
  const dbRef = useRef(db);
  dbRef.current = db;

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
        if (disposed.current) {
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
      opening.current = null;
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

  return { ensure, call, database, setDatabase, switchDatabase, currentId: () => id.current };
}
