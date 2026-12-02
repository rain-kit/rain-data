import { useCallback, useEffect, useRef, useState } from "react";
import { ErrorCode, errorCode } from "./api";
import { useDb } from "./db";
import { kvApi } from "./kv";
import { Cancelled } from "./session";

/**
 * 命令行标签独占的连接：第一次执行时打开（必要时询问密码），卸载时关闭。
 * 连接被关闭、修改或取消阻塞命令时断开后会话失效，call 遇到“会话不存在”时重新建立再试一次。
 */
export function useKvSession(connId: string, initialDb: number) {
  const db = useDb();
  const id = useRef<string | null>(null);
  const opening = useRef<Promise<string> | null>(null);
  const disposed = useRef(false);
  const [database, setDatabase] = useState(initialDb);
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
          tab = await kvApi.tabOpen(connId, databaseRef.current);
        } catch (e) {
          if (retried || errorCode(e) !== ErrorCode.sessionNotFound) throw e;
          dbRef.current.forget(connId);
          continue;
        }
        if (disposed.current) {
          kvApi.tabClose(tab.id).catch(() => {});
          throw new Cancelled();
        }
        id.current = tab.id;
        setDatabase(tab.db);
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
    async (n: number) => {
      if (id.current) await call((sid) => kvApi.tabUse(sid, n));
      setDatabase(n);
    },
    [call],
  );

  useEffect(() => {
    disposed.current = false;
    return () => {
      disposed.current = true;
      const sid = id.current;
      id.current = null;
      if (sid) kvApi.tabClose(sid).catch(() => {});
    };
  }, []);

  return { call, database, setDatabase, switchDatabase, currentId: () => id.current };
}
