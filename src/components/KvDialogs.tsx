import { Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { ErrorCode, errorCode, transferApi } from "../lib/api";
import { useDb } from "../lib/db";
import { formatTtl } from "../lib/format";
import { useI18n } from "../lib/i18n";
import {
  bytesId,
  bytesLabel,
  isBinary,
  KEY_TYPES,
  kvApi,
  labelToBytes,
  type BatchAction,
  type BatchProgress,
  type BatchResult,
  type Bytes,
  type KeyType,
  type NewValue,
} from "../lib/kv";
import { searchPattern, searchText, useKv } from "../lib/kvStore";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";
import { Button, Confirm, cx, Dialog, Field, Input, Select, Switch } from "./ui";

export type KvTask =
  | { type: "filter"; conn: ConnView; db: number }
  | { type: "newKey"; conn: ConnView; db: number }
  | { type: "rename"; conn: ConnView; db: number; key: Bytes }
  | { type: "copy"; conn: ConnView; db: number; key: Bytes; keyType: string }
  | { type: "move"; conn: ConnView; db: number; key: Bytes; keyType: string }
  | { type: "ttl"; conn: ConnView; db: number; key: Bytes; ttl: number | null }
  | { type: "delete"; conn: ConnView; db: number; keys: Bytes[] }
  | { type: "batch"; conn: ConnView; db: number; action: "delete" | "expire"; pattern: string; keyType: string }
  | { type: "flush"; conn: ConnView; db: number | null };

export const textareaClass =
  "w-full resize-none rounded-lg border border-line bg-surface px-2.5 py-1.5 font-mono text-[13px] text-ink outline-none transition-colors placeholder:text-muted/60 focus:border-accent focus:ring-3 focus:ring-accent/15 disabled:opacity-60";

/** 生产环境连接上修改数据前的提示。 */
export function ProductionNote({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  if (!conn.production) return null;
  return <div className="mb-3 rounded-lg bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-300">{t("kv.productionNote")}</div>;
}

/** 对象树和键标签里修改键的对话框。完成后更新对象树里的键列表；onCreated 在新建键后调用。 */
export default function KvDialog({ task, onClose, onCreated }: { task: KvTask | null; onClose: () => void; onCreated?: (key: Bytes, type: KeyType) => void }) {
  if (!task) return null;
  switch (task.type) {
    case "filter":
      return <FilterDialog task={task} onClose={onClose} />;
    case "newKey":
      return <NewKeyDialog task={task} onClose={onClose} onCreated={onCreated} />;
    case "rename":
      return <RenameDialog task={task} onClose={onClose} />;
    case "copy":
      return <CopyDialog task={task} onClose={onClose} />;
    case "move":
      return <MoveDialog task={task} onClose={onClose} />;
    case "ttl":
      return <TtlDialog task={task} onClose={onClose} />;
    case "delete":
      return <DeleteDialog task={task} onClose={onClose} />;
    case "batch":
      return <BatchDialog task={task} onClose={onClose} />;
    case "flush":
      return <FlushDialog task={task} onClose={onClose} />;
  }
}

function useSubmit(onClose: () => void) {
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const submit = async (fn: () => Promise<boolean | void>) => {
    if (busy) return;
    setBusy(true);
    try {
      if ((await fn()) !== false) onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };
  return { busy, submit };
}

function Footer({ busy, onClose, onOk, okText, disabled, danger }: { busy: boolean; onClose: () => void; onOk: () => void; okText?: string; disabled?: boolean; danger?: boolean }) {
  const { t } = useI18n();
  return (
    <>
      <Button onClick={onClose}>{t("common.cancel")}</Button>
      <Button variant={danger ? "danger" : "primary"} disabled={busy || disabled} onClick={onOk}>
        {okText ?? t("common.confirm")}
      </Button>
    </>
  );
}

function FilterDialog({ task, onClose }: { task: Extract<KvTask, { type: "filter" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const cur = kv.scanOf(task.conn.id, task.db);
  const [text, setText] = useState(cur ? searchText(cur) : "");
  const [exact, setExact] = useState(cur?.exact ?? false);
  const [type, setType] = useState(cur?.type ?? "");
  const apply = () => {
    kv.setFilter(task.conn.id, task.db, searchPattern(exact ? text : text.trim(), exact), type, exact);
    onClose();
  };
  return (
    <Dialog open onClose={onClose} title={t("kv.filter.title")} width="max-w-sm" footer={<Footer busy={false} onClose={onClose} onOk={apply} />}>
      <div className="flex flex-col gap-3 pb-1">
        <Field label={t("kv.filter.pattern")} hint={t(exact ? "kv.search.exactHint" : "kv.filter.patternHint")}>
          <Input autoFocus mono value={text} placeholder="user" onChange={(e) => setText(e.target.value)} onKeyDown={(e) => e.key === "Enter" && apply()} />
        </Field>
        <label className="flex cursor-pointer items-center justify-between gap-3 text-[13px]">
          {t("kv.search.exactLabel")}
          <Switch checked={exact} onChange={setExact} label={t("kv.search.exactLabel")} />
        </label>
        <Field label={t("kv.filter.type")}>
          <Select
            value={type}
            options={[{ value: "", label: t("kv.filter.allTypes") }, ...KEY_TYPES.map((k) => ({ value: k, label: t(`kv.type.${k}`) }))]}
            onChange={setType}
          />
        </Field>
      </div>
    </Dialog>
  );
}

/** 过期时间输入框：秒，空表示不过期。 */
function parseTtl(text: string): number | null | undefined {
  const s = text.trim();
  if (!s) return null;
  if (!/^\d+$/.test(s) || Number(s) <= 0) return undefined;
  return Number(s) * 1000;
}

function NewKeyDialog({
  task,
  onClose,
  onCreated,
}: {
  task: Extract<KvTask, { type: "newKey" }>;
  onClose: () => void;
  onCreated?: (key: Bytes, type: KeyType) => void;
}) {
  const { t } = useI18n();
  const kv = useKv();
  const { busy, submit } = useSubmit(onClose);
  const [type, setType] = useState<KeyType>("string");
  const [key, setKey] = useState("");
  const [field, setField] = useState("");
  const [value, setValue] = useState("");
  const [score, setScore] = useState("0");
  const [id, setId] = useState("*");
  const [ttl, setTtl] = useState("");
  const [error, setError] = useState("");
  useEffect(() => setError(""), [key]);

  const ttlMs = parseTtl(ttl);
  const scoreOk = type !== "zset" || (score.trim() !== "" && !Number.isNaN(Number(score)));
  const needField = type === "hash" || type === "stream";
  const ok = key !== "" && ttlMs !== undefined && scoreOk && (!needField || field !== "") && (type !== "stream" || id.trim() !== "");

  const create = () =>
    submit(async () => {
      if (!ok) return false;
      const v: NewValue =
        type === "string"
          ? { type, value }
          : type === "hash"
            ? { type, field, value }
            : type === "list"
              ? { type, value }
              : type === "set"
                ? { type, member: value }
                : type === "zset"
                  ? { type, member: value, score: score.trim() }
                  : { type, id: id.trim(), fields: [[field, value]] };
      try {
        await kvApi.create(task.conn.id, task.db, key, v, ttlMs ?? null);
      } catch (e) {
        if (errorCode(e) !== ErrorCode.kvKeyExists) throw e;
        setError(t("err.kvKeyExists"));
        return false;
      }
      kv.addKey(task.conn.id, task.db, { key, type });
      kv.loadCounts(task.conn.id);
      onCreated?.(key, type);
    });

  const valueLabel = type === "set" || type === "zset" ? t("kv.member") : t("kv.value");
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("kv.newKey.title")}
      width="max-w-lg"
      footer={<Footer busy={busy} onClose={onClose} onOk={create} disabled={!ok} okText={t("kv.newKey.create")} />}
    >
      <ProductionNote conn={task.conn} />
      <div className="flex flex-col gap-3 pb-1">
        <div className="grid grid-cols-[1fr_9rem] gap-3">
          <Field label={t("kv.keyName")} error={error}>
            <Input autoFocus mono value={key} invalid={!!error} onChange={(e) => setKey(e.target.value)} />
          </Field>
          <Field label={t("kv.keyType")}>
            <Select value={type} options={KEY_TYPES.map((k) => ({ value: k, label: t(`kv.type.${k}`) }))} onChange={setType} />
          </Field>
        </div>
        {type === "stream" && (
          <Field label={t("kv.streamId")} hint={t("kv.streamIdHint")}>
            <Input mono value={id} onChange={(e) => setId(e.target.value)} />
          </Field>
        )}
        {needField && (
          <Field label={t("kv.field")}>
            <Input mono value={field} onChange={(e) => setField(e.target.value)} />
          </Field>
        )}
        {type === "zset" && (
          <Field label={t("kv.score")}>
            <Input mono value={score} invalid={!scoreOk} onChange={(e) => setScore(e.target.value)} />
          </Field>
        )}
        <Field label={type === "string" ? t("kv.value") : valueLabel}>
          <textarea className={cx(textareaClass, "h-28")} spellCheck={false} value={value} onChange={(e) => setValue(e.target.value)} />
        </Field>
        <Field label={t("kv.ttlSeconds")} hint={t("kv.ttlEmptyHint")}>
          <Input mono value={ttl} invalid={ttlMs === undefined} placeholder={t("kv.noExpire")} onChange={(e) => setTtl(e.target.value)} />
        </Field>
      </div>
    </Dialog>
  );
}

function RenameDialog({ task, onClose }: { task: Extract<KvTask, { type: "rename" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const { busy, submit } = useSubmit(onClose);
  const [name, setName] = useState(bytesLabel(task.key));
  const [overwrite, setOverwrite] = useState<Bytes | null>(null);
  const to = (): Bytes => (isBinary(task.key) ? labelToBytes(name) : name);
  const same = name === bytesLabel(task.key);

  const rename = (force: boolean) =>
    submit(async () => {
      const target = to();
      try {
        await kvApi.rename(task.conn.id, task.db, task.key, target, force);
      } catch (e) {
        if (errorCode(e) !== ErrorCode.kvKeyExists) throw e;
        setOverwrite(target);
        return false;
      }
      kv.renameKey(task.conn.id, task.db, task.key, target);
    });

  return (
    <>
      <Dialog
        open
        onClose={onClose}
        title={t("kv.rename.title")}
        footer={<Footer busy={busy} onClose={onClose} onOk={() => rename(false)} disabled={!name || same} />}
      >
        <ProductionNote conn={task.conn} />
        <Field label={t("kv.keyName")} hint={isBinary(task.key) ? t("kv.rename.binaryHint") : undefined}>
          <Input autoFocus mono value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === "Enter" && name && !same && rename(false)} />
        </Field>
      </Dialog>
      <Confirm
        open={!!overwrite}
        title={t("kv.rename.overwriteTitle")}
        message={t("kv.rename.overwriteMessage", { name: overwrite ? bytesLabel(overwrite) : "" })}
        confirmText={t("kv.rename.overwrite")}
        danger
        onConfirm={() => rename(true)}
        onClose={() => setOverwrite(null)}
      />
    </>
  );
}

/** 连接上列出的数据库编号。 */
function useDatabases(conn: ConnView, current: number) {
  const db = useDb();
  return db.states[conn.id]?.info?.databases ?? [String(current)];
}

function CopyDialog({ task, onClose }: { task: Extract<KvTask, { type: "copy" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const { busy, submit } = useSubmit(onClose);
  const dbs = useDatabases(task.conn, task.db);
  const [name, setName] = useState(bytesLabel(task.key) + "_copy");
  const [toDb, setToDb] = useState(String(task.db));
  const [overwrite, setOverwrite] = useState<Bytes | null>(null);
  const to = (): Bytes => (isBinary(task.key) ? labelToBytes(name) : name);
  const same = toDb === String(task.db) && name === bytesLabel(task.key);
  const ok = name !== "" && !same;

  const copy = (force: boolean) =>
    submit(async () => {
      if (!ok) return false;
      const target = to();
      const n = Number(toDb);
      try {
        await kvApi.copy(task.conn.id, task.db, task.key, n, target, force);
      } catch (e) {
        if (errorCode(e) !== ErrorCode.kvKeyExists) throw e;
        setOverwrite(target);
        return false;
      }
      kv.addKey(task.conn.id, n, { key: target, type: task.keyType });
      kv.loadCounts(task.conn.id);
    });

  return (
    <>
      <Dialog open onClose={onClose} title={t("kv.copy.title")} footer={<Footer busy={busy} onClose={onClose} onOk={() => copy(false)} disabled={!ok} okText={t("kv.copy.run")} />}>
        <ProductionNote conn={task.conn} />
        <div className="flex flex-col gap-3 pb-1">
          <div className="truncate font-mono text-xs text-muted">{bytesLabel(task.key)}</div>
          <div className="grid grid-cols-[1fr_7rem] gap-3">
            <Field label={t("kv.copy.target")} hint={isBinary(task.key) ? t("kv.rename.binaryHint") : undefined}>
              <Input autoFocus mono value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === "Enter" && copy(false)} />
            </Field>
            <Field label={t("kv.copy.database")}>
              <Select value={toDb} options={dbs.map((d) => ({ value: d, label: t("kv.dbName", { n: d }) }))} onChange={setToDb} />
            </Field>
          </div>
          <div className="text-xs text-muted">{t("kv.copy.hint")}</div>
        </div>
      </Dialog>
      <Confirm
        open={!!overwrite}
        title={t("kv.rename.overwriteTitle")}
        message={t("kv.rename.overwriteMessage", { name: overwrite ? bytesLabel(overwrite) : "" })}
        confirmText={t("kv.rename.overwrite")}
        danger
        onConfirm={() => copy(true)}
        onClose={() => setOverwrite(null)}
      />
    </>
  );
}

function MoveDialog({ task, onClose }: { task: Extract<KvTask, { type: "move" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const { busy, submit } = useSubmit(onClose);
  const dbs = useDatabases(task.conn, task.db).filter((d) => d !== String(task.db));
  const [toDb, setToDb] = useState(dbs[0] ?? "");
  const [error, setError] = useState("");
  useEffect(() => setError(""), [toDb]);

  const move = () =>
    submit(async () => {
      if (!toDb) return false;
      const n = Number(toDb);
      try {
        await kvApi.move(task.conn.id, task.db, task.key, n);
      } catch (e) {
        if (errorCode(e) !== ErrorCode.kvKeyExists) throw e;
        setError(t("kv.move.exists"));
        return false;
      }
      kv.removeKeys(task.conn.id, task.db, [task.key]);
      kv.addKey(task.conn.id, n, { key: task.key, type: task.keyType });
      kv.loadCounts(task.conn.id);
    });

  return (
    <Dialog open onClose={onClose} title={t("kv.move.title")} width="max-w-sm" footer={<Footer busy={busy} onClose={onClose} onOk={move} disabled={!toDb} okText={t("kv.move.run")} />}>
      <ProductionNote conn={task.conn} />
      <div className="flex flex-col gap-3 pb-1">
        <div className="truncate font-mono text-xs text-muted">{bytesLabel(task.key)}</div>
        <Field label={t("kv.copy.database")} error={error}>
          <Select value={toDb} invalid={!!error} options={dbs.map((d) => ({ value: d, label: t("kv.dbName", { n: d }) }))} onChange={setToDb} />
        </Field>
      </div>
    </Dialog>
  );
}

function TtlDialog({ task, onClose }: { task: Extract<KvTask, { type: "ttl" }>; onClose: () => void }) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const [persist, setPersist] = useState(task.ttl === null || task.ttl < 0);
  const [secs, setSecs] = useState(task.ttl && task.ttl > 0 ? String(Math.ceil(task.ttl / 1000)) : "");
  const ms = parseTtl(secs);
  const ok = persist || (ms !== undefined && ms !== null);
  const save = () =>
    submit(async () => {
      if (!ok) return false;
      await kvApi.expire(task.conn.id, task.db, task.key, persist ? null : ms!);
    });
  return (
    <Dialog open onClose={onClose} title={t("kv.ttl.title")} width="max-w-sm" footer={<Footer busy={busy} onClose={onClose} onOk={save} disabled={!ok} />}>
      <ProductionNote conn={task.conn} />
      <div className="flex flex-col gap-3 pb-1">
        <div className="truncate font-mono text-xs text-muted">{bytesLabel(task.key)}</div>
        <label className="flex items-center justify-between gap-3 text-sm">
          <span>{t("kv.noExpire")}</span>
          <Switch checked={persist} onChange={setPersist} label={t("kv.noExpire")} />
        </label>
        <Field label={t("kv.ttlSeconds")} hint={ms ? formatTtl(ms) : undefined}>
          <Input
            autoFocus
            mono
            disabled={persist}
            value={secs}
            invalid={!persist && !ok}
            onChange={(e) => setSecs(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && save()}
          />
        </Field>
      </div>
    </Dialog>
  );
}

function DeleteDialog({ task, onClose }: { task: Extract<KvTask, { type: "delete" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const { busy, submit } = useSubmit(onClose);
  const remove = () =>
    submit(async () => {
      await kvApi.remove(task.conn.id, task.db, task.keys);
      kv.removeKeys(task.conn.id, task.db, task.keys);
      kv.loadCounts(task.conn.id);
    });
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("kv.delete.title")}
      width="max-w-sm"
      footer={<Footer busy={busy} onClose={onClose} onOk={remove} okText={t("common.delete")} danger />}
    >
      <ProductionNote conn={task.conn} />
      <div className="text-sm text-muted">
        {task.keys.length === 1 ? (
          <>
            <div>{t("kv.delete.one")}</div>
            <div className="mt-1 font-mono break-all text-ink">{bytesLabel(task.keys[0])}</div>
          </>
        ) : (
          t("kv.delete.many", { count: task.keys.length })
        )}
      </div>
    </Dialog>
  );
}

/** 查找结果里列出的键数。 */
const SAMPLE_SHOWN = 20;

/** 按模式批量删除或设置过期时间：先查找匹配的键，确认后分批处理，可以中途停止。 */
function BatchDialog({ task, onClose }: { task: Extract<KvTask, { type: "batch" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const toast = useToast();
  const del = task.action === "delete";
  const [pattern, setPattern] = useState(task.pattern);
  const [type, setType] = useState(task.keyType);
  const [persist, setPersist] = useState(false);
  const [secs, setSecs] = useState("");
  const [phase, setPhase] = useState<"counting" | "idle" | "running" | "done">("counting");
  const [progress, setProgress] = useState<BatchProgress>({ matched: 0, affected: 0 });
  /** 查找的结果和当时的条件。 */
  const [found, setFound] = useState<{ result: BatchResult; filter: string } | null>(null);
  const [result, setResult] = useState<BatchResult | null>(null);
  const [confirming, setConfirming] = useState(false);
  const running = useRef<string | null>(null);
  const filter = `${pattern.trim()}\u0000${type}`;
  const ms = parseTtl(secs);
  const ttlOk = del || persist || (ms !== undefined && ms !== null);

  const stop = () => {
    if (running.current) transferApi.cancel(running.current);
  };
  useEffect(() => stop, []);

  /** 运行一次批量处理；被后来的一次取代时返回 null。 */
  const run = async (action: BatchAction) => {
    const id = transferApi.newTask();
    running.current = id;
    setProgress({ matched: 0, affected: 0 });
    const req = { pattern: pattern.trim(), type: type || null, action };
    try {
      const r = await kvApi.batch(id, task.conn.id, task.db, req, (p) => running.current === id && setProgress(p));
      return running.current === id ? r : null;
    } finally {
      if (running.current === id) running.current = null;
    }
  };

  const find = async () => {
    setPhase("counting");
    setFound(null);
    try {
      const r = await run({ kind: "count" });
      if (!r) return;
      setFound({ result: r, filter });
    } catch (e) {
      toast.error(e);
    }
    setPhase("idle");
  };
  useEffect(() => {
    find();
  }, []);

  const execute = async () => {
    setPhase("running");
    try {
      const r = await run(del ? { kind: "delete" } : { kind: "expire", ttl: persist ? null : ms! });
      if (!r) return;
      setResult(r);
      setPhase("done");
    } catch (e) {
      toast.error(e);
      setPhase("idle");
    }
    if (del) {
      if (kv.scanOf(task.conn.id, task.db)) kv.load(task.conn.id, task.db, "first");
      kv.loadCounts(task.conn.id);
    }
  };

  const stale = !!found && found.filter !== filter;
  const matched = found?.result.matched ?? 0;
  const ready = phase === "idle" && !!found && !stale && matched > 0 && ttlOk;
  const busy = phase === "counting" || phase === "running";
  const start = () => (task.conn.production ? setConfirming(true) : execute());

  const status = () => {
    if (phase === "counting") return t("kv.batch.finding", { count: progress.matched });
    if (phase === "running") return t(del ? "kv.batch.deleting" : "kv.batch.expiring", { count: progress.affected });
    if (phase === "done" && result) {
      const done = t(del ? "kv.batch.deleted" : persist ? "kv.batch.persisted" : "kv.batch.expired", { count: result.affected });
      return result.stopped ? `${t("kv.batch.stopped")} ${done}` : done;
    }
    if (!found) return "";
    if (stale) return t("kv.batch.changed");
    if (found.result.stopped) return t("kv.batch.foundStopped", { count: matched });
    return matched ? t("kv.batch.found", { count: matched }) : t("kv.batch.foundNone");
  };

  const sample = found && !stale && phase !== "done" ? found.result.sample.slice(0, SAMPLE_SHOWN) : [];
  const footer = busy ? (
    <Button onClick={stop}>{t("kv.scan.stop")}</Button>
  ) : phase === "done" ? (
    <Button variant="primary" onClick={onClose}>
      {t("common.close")}
    </Button>
  ) : (
    <>
      <Button onClick={onClose}>{t("common.cancel")}</Button>
      <Button variant={del ? "danger" : "primary"} disabled={!ready} onClick={start}>
        {t(del ? "kv.batch.deleteRun" : "kv.batch.expireRun", { count: matched })}
      </Button>
    </>
  );

  return (
    <>
      <Dialog open onClose={busy ? stop : onClose} title={t(del ? "kv.batch.deleteTitle" : "kv.batch.expireTitle")} width="max-w-lg" footer={footer}>
        <ProductionNote conn={task.conn} />
        <div className="flex flex-col gap-3 pb-1">
          <div className="grid grid-cols-[1fr_9rem] items-end gap-3">
            <Field label={t("kv.filter.pattern")} hint={pattern.trim() ? t("kv.filter.patternHint") : t("kv.batch.allKeys")}>
              <Input
                autoFocus
                mono
                value={pattern}
                disabled={busy || phase === "done"}
                placeholder="user:*"
                onChange={(e) => setPattern(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && !busy && find()}
              />
            </Field>
            <Field label={t("kv.filter.type")}>
              <Select
                value={type}
                disabled={busy || phase === "done"}
                options={[{ value: "", label: t("kv.filter.allTypes") }, ...KEY_TYPES.map((k) => ({ value: k, label: t(`kv.type.${k}`) }))]}
                onChange={setType}
              />
            </Field>
          </div>
          {!del && (
            <>
              <label className="flex items-center justify-between gap-3 text-sm">
                <span>{t("kv.batch.removeTtl")}</span>
                <Switch checked={persist} disabled={busy || phase === "done"} onChange={setPersist} label={t("kv.batch.removeTtl")} />
              </label>
              <Field label={t("kv.ttlSeconds")} hint={ms ? formatTtl(ms) : undefined}>
                <Input mono disabled={persist || busy || phase === "done"} value={secs} invalid={!persist && !ttlOk && secs !== ""} onChange={(e) => setSecs(e.target.value)} />
              </Field>
            </>
          )}
          <div className="flex items-center gap-2 text-sm">
            {busy && <Loader2 size={14} className="shrink-0 animate-spin text-muted" />}
            <span className={cx("min-w-0 flex-1", phase === "done" ? "text-ink" : "text-muted")}>{status()}</span>
            {!busy && phase !== "done" && (
              <Button size="sm" onClick={find}>
                {t("kv.batch.find")}
              </Button>
            )}
          </div>
          {sample.length > 0 && (
            <div className="max-h-48 overflow-auto rounded-lg border border-line bg-subtle/40 px-2.5 py-1.5 font-mono text-xs">
              {sample.map((k) => (
                <div key={bytesId(k)} className="truncate">
                  {bytesLabel(k)}
                </div>
              ))}
              {matched > sample.length && <div className="mt-1 font-sans text-muted">{t("kv.batch.sample", { count: sample.length })}</div>}
            </div>
          )}
          {found && !stale && phase === "idle" && matched > 0 && <div className="text-xs text-muted">{t("kv.batch.estimate")}</div>}
        </div>
      </Dialog>
      <Confirm
        open={confirming}
        title={t("kv.batch.productionTitle")}
        message={t("kv.stage.productionMessage", { name: task.conn.name })}
        confirmText={t(del ? "kv.batch.deleteRun" : "kv.batch.expireRun", { count: matched })}
        danger
        onConfirm={execute}
        onClose={() => setConfirming(false)}
      />
    </>
  );
}

/** 清空一个或全部数据库：输入数据库编号或连接名确认，生产环境再确认一次。 */
function FlushDialog({ task, onClose }: { task: Extract<KvTask, { type: "flush" }>; onClose: () => void }) {
  const { t } = useI18n();
  const kv = useKv();
  const toast = useToast();
  const { busy, submit } = useSubmit(onClose);
  const [text, setText] = useState("");
  const [confirming, setConfirming] = useState(false);
  const all = task.db === null;
  const expected = all ? task.conn.name : String(task.db);
  const ok = text.trim() === expected;

  const flush = () =>
    submit(async () => {
      await kvApi.flush(task.conn.id, task.db);
      const dbs = all ? Object.keys(kv.scans).filter((k) => k.startsWith(`${task.conn.id}\u0000`)).map((k) => Number(k.split("\u0000")[1])) : [task.db!];
      for (const n of dbs) if (kv.scanOf(task.conn.id, n)) kv.load(task.conn.id, n, "first");
      kv.loadCounts(task.conn.id);
      toast.success(t("kv.flush.done"));
    });
  const start = () => ok && (task.conn.production ? setConfirming(true) : flush());

  return (
    <>
      <Dialog
        open
        onClose={onClose}
        title={t(all ? "kv.flush.allTitle" : "kv.flush.title")}
        width="max-w-md"
        footer={<Footer busy={busy} onClose={onClose} onOk={start} okText={t("kv.flush.run")} disabled={!ok} danger />}
      >
        <ProductionNote conn={task.conn} />
        <div className="flex flex-col gap-3 pb-1">
          <div className="text-sm text-muted">{all ? t("kv.flush.allMessage", { name: task.conn.name }) : t("kv.flush.message", { n: task.db! })}</div>
          <Field label={all ? t("kv.flush.typeName", { name: expected }) : t("kv.flush.typeDb", { n: expected })}>
            <Input autoFocus mono value={text} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => e.key === "Enter" && start()} />
          </Field>
        </div>
      </Dialog>
      <Confirm
        open={confirming}
        title={t("kv.flush.productionTitle")}
        message={t("kv.flush.productionMessage", { name: task.conn.name })}
        confirmText={t("kv.flush.run")}
        danger
        onConfirm={flush}
        onClose={() => setConfirming(false)}
      />
    </>
  );
}
