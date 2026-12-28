import { useEffect, useMemo, useState } from "react";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { useI18n } from "../lib/i18n";
import { useConns } from "../lib/store";
import { useConnOptions, useDbOptions } from "./ConnOptions";
import { Button, Dialog, Field, Input, Select } from "./ui";

/** 查询保存到的连接和数据库，没有数据库一层的连接是 main。 */
export interface QueryLocation {
  connId: string;
  database: string;
}

/** 填写查询名称；新建时传 location，可以改保存到的连接和数据库，database 为空时要选择。submit 失败时把错误显示在名称下方。 */
export interface SavedQueryTask {
  title: string;
  name: string;
  location?: QueryLocation;
  submit: (name: string, location?: QueryLocation) => Promise<unknown>;
}

export default function SavedQueryDialog({ task, onClose }: { task: SavedQueryTask | null; onClose: () => void }) {
  const { t } = useI18n();
  const db = useDb();
  const { conns } = useConns();
  const [name, setName] = useState("");
  const [error, setError] = useState("");
  const [connId, setConnId] = useState("");
  const [database, setDatabase] = useState("");
  const [dbError, setDbError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!task) return;
    setName(task.name);
    setError("");
    setConnId(task.location?.connId ?? "");
    setDatabase(task.location?.database ?? "");
    setDbError("");
    setBusy(false);
  }, [task]);

  const conn = conns.find((c) => c.id === connId);
  const pickDatabase = !!conn?.caps.databases;
  const asSchema = !!conn?.caps.databasesAreSchemas;
  const databases = db.states[connId]?.info?.databases ?? [];
  /** 只能保存到同一类连接：关系型数据库之间，或搜索引擎之间。 */
  const model = conns.find((c) => c.id === task?.location?.connId)?.caps.model ?? "sql";
  const sameConns = useMemo(() => conns.filter((c) => c.caps.model === model || c.id === connId), [conns, connId, model]);
  const connOptions = useConnOptions(sameConns);
  const dbOptions = useDbOptions(conn, databases);

  /** 换连接时先打开它取数据库列表，数据库换成它的默认数据库。 */
  const changeConn = async (id: string) => {
    if (id === connId) return;
    const next = conns.find((c) => c.id === id);
    setConnId(id);
    setDatabase(next?.caps.databases ? "" : "main");
    setDbError("");
    const info = await db.open(id);
    if (info && next?.caps.databases) setDatabase((cur) => cur || info.database);
  };

  const submit = async () => {
    if (!task || busy) return;
    const v = name.trim();
    if (!v) return setError(t("err.objectNameEmpty"));
    const location = task.location && { connId, database: pickDatabase ? database : "main" };
    if (location && !location.database) return setDbError(t(asSchema ? "savedQuery.needSchema" : "savedQuery.needDatabase"));
    setBusy(true);
    try {
      await task.submit(v, location);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={!!task}
      onClose={onClose}
      title={task?.title ?? ""}
      width={task?.location ? "max-w-md" : "max-w-sm"}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={busy} onClick={submit}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Field label={t("savedQuery.name")} error={error} hint={task?.location ? t(model === "search" ? "savedQuery.hintConn" : asSchema ? "savedQuery.hintSchema" : "savedQuery.hint") : undefined}>
          <Input
            autoFocus
            value={name}
            invalid={!!error}
            onFocus={(e) => e.currentTarget.select()}
            onChange={(e) => {
              setName(e.target.value);
              if (error) setError("");
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") submit();
            }}
          />
        </Field>
        {task?.location && (
          <>
            <Field label={t("query.connection")}>
              <Select value={connId} options={connOptions} onChange={changeConn} />
            </Field>
            {pickDatabase && (
              <Field label={t(asSchema ? "query.schema" : "query.database")} error={dbError}>
                <Select
                  value={database}
                  options={dbOptions}
                  invalid={!!dbError}
                  placeholder={t(asSchema ? "query.noSchema" : "query.noDatabase")}
                  searchPlaceholder={databases.length > 10 ? t(asSchema ? "savedQuery.searchSchema" : "savedQuery.searchDatabase") : undefined}
                  onChange={(d) => {
                    setDatabase(d);
                    setDbError("");
                  }}
                />
              </Field>
            )}
          </>
        )}
      </div>
    </Dialog>
  );
}
