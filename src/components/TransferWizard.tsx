import {
  ArrowLeft,
  ArrowRight,
  Ban,
  Bookmark,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleX,
  Download,
  Info,
  Loader2,
  Minus,
  Play,
  Save,
  Square,
  Trash2,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { dbApi, errorMessage, profileApi, runLogApi, syncApi, transferApi } from "../lib/api";
import { roundProgress, useRunSlot } from "../lib/runs";
import { useDb } from "../lib/db";
import { fileName, fileStamp, formatClock, formatDuration, formatNumber, upperNames } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { objId, objLabel, objRef } from "../lib/objects";
import { useSqlConns, useToast } from "../lib/store";
import type {
  ConnView,
  DbKind,
  DbObject,
  NameCase,
  ObjRef,
  Profile,
  TableMap,
  TransferEndpoint,
  TransferLog,
  TransferOptions,
  TransferReq,
  TransferResult,
  RunStatus,
  TransferTableOpt,
  TransferTableState,
  TransferTarget,
} from "../lib/types";
import { useConnOptions, useDbOptions } from "./ConnOptions";
import type { ObjTarget } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import { ProductionWarning, ProgressBar, Steps } from "./TransferDialogs";
import { Button, Confirm, ContextMenu, cx, Dialog, Field, Input, Menu, Segmented, Select, SwitchRow, Tag, type SelectOption } from "./ui";

/** 与后端 TransferOptions 的默认值一致。 */
const DEFAULT_OPTIONS: TransferOptions = {
  content: "both",
  create: true,
  drop: false,
  empty: false,
  indexes: true,
  foreignKeys: true,
  nameCase: "keep",
  batchRows: 10000,
  transaction: true,
  continueOnError: false,
  disableFkChecks: true,
  indexesAfterData: true,
};

/** 一次预览字段映射的表数，超过时只在选中某张表时读取。 */
const MAP_ALL_LIMIT = 200;

interface RunRow {
  name: string;
  target: string;
  state: TransferTableState;
  rows: number;
  total: number | null;
  errors: number;
  elapsedMs: number;
}

const emptyOpt = (name: string): TransferTableOpt => ({ name, target: "", filter: "", types: {} });

/** 有自定义内容的表设置才需要传给后端和保存。 */
const customized = (o: TransferTableOpt) => !!(o.target.trim() || o.filter.trim() || Object.keys(o.types).length);

const withValue = (list: string[], v: string) => (v && !list.includes(v) ? [v, ...list] : list);

/** 预选的连接、数据库和模式，没有时为空，由用户选择。 */
export const endpointOf = (t: ObjTarget | null): TransferEndpoint => (t ? { connId: t.conn.id, database: t.database, schema: t.schema } : { connId: "", database: "", schema: "" });

/** 载入配置时连接已被删除的一端清空，让用户重新选择。 */
export function keepConn<T extends TransferEndpoint>(e: T, conns: ConnView[]): T {
  return !e.connId || conns.some((c) => c.id === e.connId) ? e : { ...e, connId: "", database: "", schema: "" };
}

/** 一端的说明：连接名 · 数据库 · 模式。连接不存在时为空。 */
export function endpointText(e: TransferEndpoint, conns: ConnView[]): string {
  const c = conns.find((x) => x.id === e.connId);
  if (!c) return "";
  return [c.name, c.caps.databases ? e.database : "", e.schema].filter(Boolean).join(" · ");
}

/** 按已完成的行或表估算传输进度，0–1。还没开始时返回 null。 */
function transferProgress(running: boolean, rows: RunRow[] | null): number | null {
  if (!running) return null;
  if (!rows?.length) return 0;
  if (rows.every((r) => r.total)) {
    const done = rows.reduce((n, r) => n + r.rows, 0);
    const total = rows.reduce((n, r) => n + (r.total ?? 0), 0);
    return total ? done / total : 0;
  }
  const finished = rows.filter((r) => r.state === "done" || r.state === "failed" || r.state === "skipped").length;
  return finished / rows.length;
}

/** 数据库下拉：还没选时给出空项。源已选的库在目标里标成同名，排在最前面；其余的按对象树的顺序和分组。 */
function databaseOptions(options: SelectOption[], current: string, sameName: string, labels: { idle: string; same: string }): SelectOption[] {
  const same = options.find((o) => o.value === sameName);
  return [
    ...(current ? [] : [{ value: "", label: labels.idle }]),
    ...(same ? [{ ...same, sub: labels.same, group: undefined }] : []),
    ...options.filter((o) => o !== same),
  ];
}

/** 选择连接、数据库和模式。连接没有数据库一层时数据库固定为 main。 */
export function EndPicker({
  value,
  conns,
  onChange,
  peer,
  follow = false,
}: {
  value: TransferEndpoint;
  conns: ConnView[];
  onChange: (patch: Partial<TransferEndpoint>) => void;
  /** 另一端。 */
  peer: TransferEndpoint;
  /** 目标端：源已选数据库时标出同名；还没选、且不是同一个连接时默认选中。源还没选则不标记。 */
  follow?: boolean;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const conn = conns.find((c) => c.id === value.connId);
  const opened = conn ? db.states[conn.id]?.status === "open" : false;
  const databases = (conn && db.states[conn.id]?.info?.databases) ?? [];
  const [schemas, setSchemas] = useState<string[]>([]);
  const databaseRef = useRef(value.database);
  databaseRef.current = value.database;
  const sameName = follow && peer.database && databases.includes(peer.database) ? peer.database : "";
  const connOptions = useConnOptions(conns);
  const dbOptions = useDbOptions(conn, withValue(databases, value.database));

  useEffect(() => {
    if (!conn) return;
    let stale = false;
    db.open(conn.id).then((info) => {
      if (stale || !info) return;
      if (!conn.caps.databases) {
        if (databaseRef.current !== "main") onChange({ database: "main", schema: "" });
        return;
      }
      // 只跟随源已选的库。源没选、这一端已经选了，或两边是同一个连接时，不自动选。
      if (!follow || !peer.database || peer.connId === conn.id || databaseRef.current) return;
      if (info.databases.includes(peer.database)) onChange({ database: peer.database, schema: "" });
    });
    return () => {
      stale = true;
    };
  }, [conn?.id, peer.connId, peer.database, follow]);

  useEffect(() => {
    if (!conn?.caps.schemas || !value.database) return setSchemas([]);
    let stale = false;
    db.open(conn.id)
      .then((info) => (info ? dbApi.schemas(conn.id, value.database) : null))
      .then((list) => {
        if (stale || !list) return;
        setSchemas(list);
        if (!list.includes(value.schema)) onChange({ schema: list.includes("public") ? "public" : (list[0] ?? "") });
      })
      .catch((e) => !stale && toast.error(e));
    return () => {
      stale = true;
    };
  }, [conn?.id, value.database]);

  return (
    <div className="flex flex-col gap-3">
      <Field label={t("transfer.connection")}>
        <Select
          value={conn ? value.connId : ""}
          options={[
            ...(conn ? [] : [{ value: "", label: t(conns.length ? "transfer.pickConn" : "transfer.noConn") }]),
            ...connOptions,
          ]}
          onChange={(connId) => onChange({ connId, database: "", schema: "" })}
        />
      </Field>
      {conn?.caps.databases && (
        <Field label={t(conn.caps.databasesAreSchemas ? "transfer.schema" : "transfer.database")}>
          <Select
            value={value.database}
            searchPlaceholder={dbOptions.length > 8 ? t("choice.search") : undefined}
            emptyText={t("choice.none")}
            options={databaseOptions(dbOptions, value.database, sameName, {
              idle: conn.caps.databasesAreSchemas
                ? t(opened && !databases.length ? "transfer.noSchema" : "transfer.pickSchema")
                : t(opened && !databases.length ? "transfer.noDb" : "transfer.pickDb"),
              same: t("transfer.sameDb"),
            })}
            onChange={(database) => onChange({ database, schema: "" })}
          />
        </Field>
      )}
      {conn?.caps.schemas && (!conn.caps.databases || value.database) && (
        <Field label={t("transfer.schema")}>
          <Select
            value={value.schema}
            searchPlaceholder={schemas.length > 8 ? t("choice.search") : undefined}
            emptyText={t("choice.none")}
            options={withValue(schemas, value.schema).map((s) => ({ value: s, label: s }))}
            onChange={(schema) => onChange({ schema })}
          />
        </Field>
      )}
    </div>
  );
}

const STATE_ICON: Record<TransferTableState, ReactNode> = {
  pending: <CircleDashed size={13} className="text-muted" />,
  running: <Loader2 size={13} className="animate-spin text-accent" />,
  done: <CircleCheck size={13} className="text-emerald-600 dark:text-emerald-400" />,
  failed: <CircleX size={13} className="text-red-600 dark:text-red-400" />,
  skipped: <Ban size={13} className="text-muted" />,
};

const LEVEL_ICON: Record<TransferLog["level"], ReactNode> = {
  info: <Info size={12} className="mt-0.5 shrink-0 text-muted" />,
  warn: <TriangleAlert size={12} className="mt-0.5 shrink-0 text-amber-500" />,
  error: <CircleAlert size={12} className="mt-0.5 shrink-0 text-red-600 dark:text-red-400" />,
};

/** 数据传输向导：选择源和目标、对象和字段映射、选项，然后运行并查看日志。 */
export function TransferWizard({
  target: initial,
  objects: preselect,
  profile: initialProfile,
  direct = false,
  sessionId,
  hidden = false,
  onMinimize,
  onRestore,
  onClose,
  onDone,
}: {
  /** 预选的源，为空时源和目标都由用户选择。 */
  target: ObjTarget | null;
  /** 预先勾选的对象，为空时全选。 */
  objects?: ObjRef[];
  /** 打开后载入的配置。 */
  profile?: Profile<TransferReq>;
  /** 载入配置后跳过选择步骤，读出对象后停在确认执行的那一步。 */
  direct?: boolean;
  /** 登记到顶栏任务列表的 ID，向导收起后靠它回到这里。 */
  sessionId: string;
  /** 收到后台时向导不显示，运行继续。 */
  hidden?: boolean;
  onMinimize?: () => void;
  onRestore?: () => void;
  onClose: () => void;
  /** 写入了目标数据库后调用，用来刷新目标的对象树。 */
  onDone: (target: ObjTarget) => void;
}) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const db = useDb();
  const conns = useSqlConns();
  const writable = useMemo(() => conns.filter((c) => !c.readOnly), [conns]);

  const [step, setStep] = useState(0);
  const [source, setSource] = useState<TransferEndpoint>(() => endpointOf(initial));
  const [dest, setDest] = useState<TransferTarget>(() => ({
    connId: "",
    database: "",
    schema: "",
    path: "",
    kind: null,
  }));
  const [list, setList] = useState<DbObject[] | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  /** 读到对象列表后要勾选的对象：预选或载入的配置。 */
  const wanted = useRef<ObjRef[] | null>(preselect?.length ? preselect : null);
  const [tableOpts, setTableOpts] = useState<Record<string, TransferTableOpt>>({});
  const [options, setOptions] = useState<TransferOptions>(DEFAULT_OPTIONS);
  const [search, setSearch] = useState("");
  const [listMenu, setListMenu] = useState<{ x: number; y: number } | null>(null);
  const [focus, setFocus] = useState("");
  const [maps, setMaps] = useState<Record<string, TableMap>>({});
  const [mapError, setMapError] = useState("");
  const [rows, setRows] = useState<RunRow[] | null>(null);
  const [log, setLog] = useState<TransferLog[]>([]);
  const [result, setResult] = useState<TransferResult | null>(null);
  const [running, setRunning] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const task = useRef<string | null>(null);
  const [profile, setProfile] = useState<Profile<TransferReq> | null>(null);
  const [profiles, setProfiles] = useState<Profile<TransferReq>[]>([]);
  const [naming, setNaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const logEnd = useRef<HTMLDivElement>(null);
  /** 直接运行：下一次对象列表读完后跳到确认执行。从菜单载入配置时清掉。 */
  const pendingDirect = useRef(false);
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;

  const srcConn = conns.find((c) => c.id === source.connId);
  const dstConn = conns.find((c) => c.id === dest.connId);
  const targetKind: DbKind | null = dstConn?.kind ?? null;
  const crossKind = !!srcConn && !!targetKind && srcConn.kind !== targetKind;
  const endReady = (c: ConnView | undefined, e: TransferEndpoint) => !!c && !!e.database && (!c.caps.schemas || !!e.schema);
  const srcReady = endReady(srcConn, source);
  const dstReady = endReady(dstConn, dest);
  const dstTarget: ObjTarget | null = dstConn ? { conn: dstConn, database: dest.database, schema: dest.schema } : null;
  const structure = options.content !== "data";
  const data = options.content !== "structure";

  const available = (o: DbObject) => o.kind === "table" || !crossKind;
  const selected = useMemo(() => (list ?? []).filter((o) => checked.has(objId(o)) && available(o)), [list, checked, crossKind]);
  const tables = useMemo(() => (list ?? []).filter((o) => o.kind === "table").map((o) => o.name), [list]);
  const shown = useMemo(() => {
    const q = search.trim().toLowerCase();
    return (list ?? []).filter((o) => !q || o.name.toLowerCase().includes(q));
  }, [list, search]);

  const reloadProfiles = () =>
    profileApi
      .list<TransferReq>("transfer")
      .then(setProfiles)
      .catch(toast.error);
  useEffect(() => {
    reloadProfiles();
  }, []);

  const applyChecked = (l: DbObject[], want: ObjRef[] | null) => {
    const ids = want ? new Set(want.map(objId)) : null;
    setChecked(new Set(l.filter((o) => (ids ? ids.has(objId(o)) : true)).map(objId)));
  };

  useEffect(() => {
    setList(null);
    setFocus("");
    if (!srcReady) return;
    let stale = false;
    (async () => {
      if (!(await db.open(source.connId))) {
        if (!stale) pendingDirect.current = false;
        return;
      }
      const l = await dbApi.objects(source.connId, source.database, source.schema);
      if (stale) return;
      const want = wanted.current;
      setList(l);
      applyChecked(l, want);
      wanted.current = null;
      if (!pendingDirect.current) return;
      pendingDirect.current = false;
      const ids = want ? new Set(want.map(objId)) : null;
      const selectable = l.filter((o) => (ids ? ids.has(objId(o)) : true) && (o.kind === "table" || !crossKind));
      setStep(selectable.length ? 3 : 1);
    })().catch((e) => {
      if (stale) return;
      pendingDirect.current = false;
      toast.error(e);
    });
    return () => {
      stale = true;
    };
  }, [source.connId, source.database, source.schema, srcReady]);

  // 字段映射取决于源、目标类型和影响转换的选项，这些变化后重新读取。
  const mapKey =
    step >= 1 && srcReady && targetKind
      ? JSON.stringify([source, targetKind, dest.connId, dest.schema, options.nameCase, options.indexes, options.foreignKeys])
      : "";
  const mapKeyRef = useRef(mapKey);
  mapKeyRef.current = mapKey;
  const requested = useRef(new Set<string>());
  useEffect(() => {
    setMaps({});
    setMapError("");
    requested.current = new Set();
  }, [mapKey]);

  const requestMaps = (names: string[]) => {
    const key = mapKey;
    const todo = names.filter((n) => !requested.current.has(n));
    if (!key || !targetKind || !todo.length) return;
    todo.forEach((n) => requested.current.add(n));
    syncApi
      .map({ source, targetKind, targetConnId: dest.connId, targetSchema: dest.schema, tables: todo.map(emptyOpt), options })
      .then((l) => mapKeyRef.current === key && setMaps((m) => ({ ...m, ...Object.fromEntries(l.map((x) => [x.name, x])) })))
      .catch((e) => mapKeyRef.current === key && setMapError(errorMessage(e)));
  };
  useEffect(() => {
    if (step === 1 && list && tables.length <= MAP_ALL_LIMIT) requestMaps(tables);
  }, [step, mapKey, list]);
  useEffect(() => {
    if (step === 1 && focus) requestMaps([focus]);
  }, [step, mapKey, focus]);

  useEffect(() => {
    logEnd.current?.scrollIntoView({ block: "nearest" });
  }, [log.length]);

  const opt = (name: string) => tableOpts[name] ?? emptyOpt(name);
  const patchOpt = (name: string, patch: Partial<TransferTableOpt>) => setTableOpts((m) => ({ ...m, [name]: { ...(m[name] ?? emptyOpt(name)), ...patch } }));
  // 换了源之后，同名的表不一定是同一张，原来填的条件和字段类型不再适用；换到另一种数据库时字段类型也一样。
  const changeSource = (p: Partial<TransferEndpoint>) => {
    if ((["connId", "database", "schema"] as const).some((k) => source[k] && p[k] !== undefined && p[k] !== source[k])) setTableOpts({});
    setSource((s) => ({ ...s, ...p }));
  };
  const changeDest = (p: Partial<TransferTarget>) => {
    if (dest.connId && p.connId !== undefined && conns.find((c) => c.id === p.connId)?.kind !== conns.find((c) => c.id === dest.connId)?.kind)
      setTableOpts((m) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, { ...v, types: {} }])));
    setDest((d) => ({ ...d, ...p }));
    // Oracle 和达梦里没加引号的名称按大写查找，从其他数据库传过去时默认转成大写。
    const next = p.connId === undefined ? null : conns.find((c) => c.id === p.connId)?.kind;
    if (next && upperNames(next) !== upperNames(targetKind))
      setOptions((o) => {
        const from = upperNames(targetKind) ? "upper" : DEFAULT_OPTIONS.nameCase;
        return o.nameCase === from ? { ...o, nameCase: upperNames(next) && !upperNames(srcConn?.kind) ? "upper" : DEFAULT_OPTIONS.nameCase } : o;
      });
  };
  const setType = (table: string, column: string, type: string) => {
    const types = { ...opt(table).types };
    if (type.trim()) types[column] = type;
    else delete types[column];
    patchOpt(table, { types });
  };
  const setOpt = <K extends keyof TransferOptions>(k: K, v: TransferOptions[K]) => setOptions((o) => ({ ...o, [k]: v }));

  const buildReq = (): TransferReq => ({
    source,
    target: { connId: dest.connId, database: dest.database, schema: dest.schema, path: "", kind: null },
    objects: selected.map(objRef),
    tables: selected.filter((o) => o.kind === "table").map((o) => opt(o.name)).filter(customized),
    options: { ...options, batchRows: Math.min(100_000, Math.max(1, Math.round(options.batchRows) || DEFAULT_OPTIONS.batchRows)) },
  });

  const formatLog = (entries: TransferLog[]) =>
    entries
      .map((e) => {
        const lines = [`${formatClock(e.time)} [${t(`transfer.level.${e.level}`)}] ${tm(e.msg)}`];
        if (e.error) lines.push(`    ${errorMessage(e.error)}`);
        if (e.sql) lines.push(...e.sql.split("\n").map((l) => `    ${l}`));
        return lines.join("\n");
      })
      .join("\n") + (entries.length ? "\n" : "");

  const remember = (startedAt: number, status: RunStatus, rowsN: number, errors: number, elapsedMs: number, text: string, thrown: boolean) => {
    const name = profile?.name || t("transfer.dataTransfer");
    void runLogApi
      .add({
        startedAt,
        elapsedMs,
        kind: "transfer",
        profileName: profile?.name ?? "",
        source: endpointText(source, conns),
        target: endpointText(dest, conns),
        result: status,
        rows: rowsN,
        errors,
        log: text,
      })
      .catch(toast.error);
    if (!hiddenRef.current || thrown) return;
    if (status === "success") toast.success(t("run.finished", { name }));
    else if (status === "stopped") toast.info(t("run.finishedStopped", { name }));
    else toast.error(t("run.finishedFailed", { name }));
  };

  const run = async () => {
    setConfirm(false);
    if (!(await db.open(source.connId))) return;
    if (!(await db.open(dest.connId))) return;
    const id = transferApi.newTask();
    task.current = id;
    const startedAt = Date.now();
    setRunning(true);
    setResult(null);
    setRows(null);
    setLog([]);
    try {
      const r = await syncApi.run(id, buildReq(), (e) => {
        if (e.type === "plan") setRows(e.tables.map((x) => ({ ...x, state: "pending", rows: 0, total: null, errors: 0, elapsedMs: 0 })));
        else if (e.type === "table")
          setRows((l) => l && l.map((x, i) => (i === e.index ? { ...x, state: e.state, rows: e.rows, total: e.total, errors: e.errors, elapsedMs: e.elapsedMs } : x)));
        else setLog((l) => [...l, e.entry]);
      });
      setResult(r);
      setLog(r.log);
      remember(startedAt, r.cancelled ? "stopped" : r.errors > 0 ? "failed" : "success", r.rows, r.errors, r.elapsedMs, formatLog(r.log), false);
      if (dstTarget) onDone(dstTarget);
    } catch (e) {
      toast.error(e);
      remember(startedAt, "failed", 0, 1, Date.now() - startedAt, errorMessage(e), true);
    } finally {
      task.current = null;
      setRunning(false);
    }
  };

  const logText = () => formatLog(log);

  const exportLog = async () => {
    try {
      const path = await syncApi.saveLog(`transfer-${fileStamp(Date.now())}`, logText());
      if (path) toast.success(t("transfer.logSaved", { file: fileName(path) }));
    } catch (e) {
      toast.error(e);
    }
  };

  const loadProfile = (p: Profile<TransferReq>, quiet = false) => {
    const c = p.config;
    const src = keepConn(c.source, conns);
    const dst = c.target.connId ? keepConn(c.target, conns) : { connId: "", database: "", schema: "", path: "", kind: null };
    const same = src.connId === source.connId && src.database === source.database && src.schema === source.schema;
    if (same && list) applyChecked(list, c.objects);
    else wanted.current = c.objects;
    setSource(src);
    setDest(dst);
    setTableOpts(Object.fromEntries(c.tables.map((x) => [x.name, { ...emptyOpt(x.name), ...x }])));
    setOptions({ ...DEFAULT_OPTIONS, ...c.options });
    setProfile(p);
    setResult(null);
    setRows(null);
    setLog([]);
    setStep(0);
    const missing = src !== c.source || dst !== c.target;
    if (missing) toast.error(t("profile.connMissing"));
    else if (!quiet) toast.success(t("profile.loaded", { name: p.name }));
    pendingDirect.current = direct && quiet && !missing;
  };
  useEffect(() => {
    if (initialProfile) loadProfile(initialProfile, true);
  }, []);

  const saveProfile = async (name: string, id: string) => {
    setNaming(null);
    try {
      const p = await profileApi.save<TransferReq>({ id, name, kind: "transfer", updatedAt: 0, config: buildReq() });
      setProfile(p);
      toast.success(t("profile.saved", { name: p.name }));
      reloadProfiles();
    } catch (e) {
      toast.error(e);
    }
  };

  const deleteProfile = async () => {
    setDeleting(false);
    if (!profile) return;
    try {
      await profileApi.remove(profile.id);
      setProfile(null);
      reloadProfiles();
    } catch (e) {
      toast.error(e);
    }
  };

  const steps = [t("transfer.stepEnds"), t("transfer.stepObjects"), t("transfer.stepOptions"), t("transfer.stepTransfer")];
  const title = profile ? `${t("transfer.dataTransfer")} · ${profile.name}` : t("transfer.dataTransfer");
  const rawProgress = transferProgress(running, rows);
  useRunSlot({
    id: sessionId,
    kind: "transfer",
    title,
    hidden,
    progress: rawProgress === null ? null : roundProgress(rawProgress),
    restore: onRestore ?? (() => {}),
  });
  const canNext = step === 0 ? srcReady && dstReady : step === 1 ? selected.length > 0 : true;

  let body: ReactNode;
  if (step === 0) {
    body = (
      <div className="grid grid-cols-[1fr_auto_1fr] gap-4">
        <section className="flex flex-col gap-3">
          <div className="flex h-[30px] items-center text-sm font-medium">{t("transfer.source")}</div>
          <EndPicker value={source} conns={conns} peer={dest} onChange={changeSource} />
        </section>
        <ArrowRight size={16} className="mt-9 text-muted" />
        <section className="flex flex-col gap-3">
          <div className="flex h-[30px] items-center text-sm font-medium">{t("transfer.target")}</div>
          {writable.length ? (
            <EndPicker value={dest} conns={writable} peer={source} follow onChange={changeDest} />
          ) : (
            <div className="text-xs text-muted">{t("transfer.noWritable")}</div>
          )}
        </section>
      </div>
    );
  } else if (step === 1) {
    const focusMap = focus ? maps[focus] : undefined;
    const focusOpt = focus ? opt(focus) : null;
    const selectShown = () => setChecked((c) => new Set([...c, ...shown.filter(available).map(objId)]));
    const clearShown = () => {
      const ids = new Set(shown.map(objId));
      setChecked((c) => new Set([...c].filter((id) => !ids.has(id))));
    };
    const shownOn = shown.filter((o) => available(o) && checked.has(objId(o))).length;
    body = (
      <div className="grid h-[26rem] grid-cols-[17rem_1fr] gap-4">
        <div className="flex min-h-0 flex-col gap-2">
          <Input value={search} placeholder={t("transfer.searchObjects")} onChange={(e) => setSearch(e.target.value)} />
          <div className="flex items-center gap-1 text-xs">
            <span className="flex-1 text-muted">{t("transfer.objects", { n: selected.length, total: list?.length ?? 0 })}</span>
            <Button size="sm" variant="ghost" onClick={selectShown}>
              {t("transfer.selectAll")}
            </Button>
            <Button size="sm" variant="ghost" onClick={clearShown}>
              {t("transfer.selectNone")}
            </Button>
          </div>
          <ContextMenu
            at={listMenu}
            onClose={() => setListMenu(null)}
            items={[
              { label: t("transfer.selectAll"), disabled: shownOn === shown.filter(available).length, onClick: selectShown },
              { label: t("transfer.selectNone"), disabled: shownOn === 0, onClick: clearShown },
            ]}
          />
          <div
            className="min-h-0 flex-1 overflow-y-auto rounded-lg border border-line py-1"
            onContextMenu={(e) => {
              if (!shown.length) return;
              e.preventDefault();
              setListMenu({ x: e.clientX, y: e.clientY });
            }}
          >
            {!list ? (
              <div className="flex items-center gap-2 px-3 py-2 text-xs text-muted">
                <Loader2 size={12} className="animate-spin" />
                {t("common.loading")}
              </div>
            ) : (
              shown.map((o) => {
                const id = objId(o);
                const ok = available(o);
                const m = o.kind === "table" ? maps[o.name] : undefined;
                const warn = !!m && (m.warnings.length > 0 || m.columns.some((c) => !c.exact && !opt(o.name).types[c.name]));
                return (
                  <div
                    key={id}
                    title={ok ? undefined : t("transfer.sameKindOnly")}
                    className={cx(
                      "flex h-7 items-center gap-2 px-2.5 text-[13px]",
                      o.kind === "table" && "cursor-pointer hover:bg-subtle",
                      focus === o.name && o.kind === "table" && "bg-accent/10",
                      !ok && "opacity-50",
                    )}
                    onClick={() => o.kind === "table" && setFocus(o.name)}
                  >
                    <input
                      type="checkbox"
                      className="accent-[var(--color-accent)]"
                      checked={ok && checked.has(id)}
                      disabled={!ok}
                      onClick={(e) => e.stopPropagation()}
                      onChange={() =>
                        setChecked((c) => {
                          const next = new Set(c);
                          if (next.has(id)) next.delete(id);
                          else next.add(id);
                          return next;
                        })
                      }
                    />
                    <ObjectIcon kind={o.kind} />
                    <span className="min-w-0 flex-1 truncate">{objLabel(o)}</span>
                    {o.table && <span className="truncate text-[11px] text-muted">{o.table}</span>}
                    {customized(opt(o.name)) && o.kind === "table" && <Tag>{t("transfer.custom")}</Tag>}
                    {warn && <TriangleAlert size={12} className="shrink-0 text-amber-500" />}
                  </div>
                );
              })
            )}
          </div>
        </div>
        <div className="flex min-h-0 flex-col gap-3">
          {!focusOpt ? (
            <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">
              {t("transfer.pickTable")}
            </div>
          ) : (
            <>
              <div className="grid grid-cols-2 gap-3">
                <Field label={t("transfer.targetName")}>
                  <Input mono value={focusOpt.target} placeholder={focusMap?.target ?? focus} onChange={(e) => patchOpt(focus, { target: e.target.value })} />
                </Field>
                <Field label={t("transfer.filter")}>
                  <Input mono value={focusOpt.filter} placeholder={t("transfer.filterHint")} disabled={!data} onChange={(e) => patchOpt(focus, { filter: e.target.value })} />
                </Field>
              </div>
              <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-line">
                {mapError ? (
                  <div className="px-3 py-2 text-xs text-red-600 select-text dark:text-red-400">{mapError}</div>
                ) : !focusMap ? (
                  <div className="flex items-center gap-2 px-3 py-2 text-xs text-muted">
                    <Loader2 size={12} className="animate-spin" />
                    {t("common.loading")}
                  </div>
                ) : (
                  <table className="w-full text-xs">
                    <thead className="sticky top-0 z-10 bg-subtle">
                      <tr className="text-left text-muted">
                        <th className="px-2.5 py-1.5 font-medium">{t("transfer.sourceColumn")}</th>
                        <th className="px-2.5 py-1.5 font-medium">{t("transfer.sourceType")}</th>
                        <th className="px-2.5 py-1.5 font-medium">{t("transfer.targetColumn")}</th>
                        <th className="px-2.5 py-1.5 font-medium">{t("transfer.targetType")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {focusMap.columns.map((c) => {
                        const custom = focusOpt.types[c.name] ?? "";
                        return (
                          <tr key={c.name} className="border-t border-line">
                            <td className="px-2.5 py-1 font-mono">{c.name}</td>
                            <td className="px-2.5 py-1 font-mono text-muted">{c.sourceType}</td>
                            <td className="px-2.5 py-1 font-mono">
                              <span className="flex items-center gap-1.5">
                                {c.target}
                                {!c.copy && <Tag>{t("transfer.notCopied")}</Tag>}
                              </span>
                            </td>
                            <td className="px-1.5 py-1">
                              <div className="flex items-center gap-1.5">
                                <Input mono className="h-7" value={custom} placeholder={c.targetType} onChange={(e) => setType(focus, c.name, e.target.value)} />
                                <span className="w-3 shrink-0" title={!c.exact && !custom ? t("transfer.inexact") : undefined}>
                                  {!c.exact && !custom && <TriangleAlert size={12} className="text-amber-500" />}
                                </span>
                              </div>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                )}
              </div>
              {!!focusMap?.warnings.length && (
                <div className="flex max-h-24 flex-col gap-1 overflow-y-auto rounded-lg border border-amber-500/30 bg-amber-500/5 px-3 py-2 text-xs text-amber-700 dark:text-amber-400">
                  {focusMap.warnings.map((w, i) => (
                    <div key={i} className="flex items-start gap-1.5">
                      <TriangleAlert size={12} className="mt-0.5 shrink-0" />
                      <span className="select-text">{tm(w)}</span>
                    </div>
                  ))}
                </div>
              )}
            </>
          )}
        </div>
      </div>
    );
  } else if (step === 2) {
    body = (
      <div className="flex flex-col gap-4">
        <div className="grid grid-cols-[auto_auto_1fr] items-end gap-4">
          <Field label={t("transfer.content")}>
            <Segmented
              value={options.content}
              onChange={(v) => setOpt("content", v)}
              options={[
                { value: "both", label: t("transfer.contentBoth") },
                { value: "structure", label: t("transfer.contentStructure") },
                { value: "data", label: t("transfer.contentData") },
              ]}
            />
          </Field>
          <Field label={t("transfer.nameCase")}>
            <Segmented
              value={options.nameCase}
              onChange={(v: NameCase) => setOpt("nameCase", v)}
              options={(["keep", "lower", "upper"] as const).map((v) => ({ value: v, label: t(`transfer.nameCase.${v}`) }))}
            />
          </Field>
          <Field label={t("transfer.batchRows")}>
            <Input type="number" min={1} max={100000} value={options.batchRows} disabled={!data} onChange={(e) => setOpt("batchRows", Number(e.target.value))} />
          </Field>
        </div>
        <div className="grid grid-cols-2 gap-x-8 gap-y-4">
          <SwitchRow title={t("transfer.createTables")} desc={t("transfer.createTablesDesc")} checked={options.create} disabled={!structure} onChange={(v) => setOpt("create", v)} />
          <SwitchRow title={t("transfer.dropTarget")} desc={t("transfer.dropTargetDesc")} checked={options.drop} disabled={!structure} onChange={(v) => setOpt("drop", v)} />
          <SwitchRow title={t("transfer.indexes")} checked={options.indexes} disabled={!structure} onChange={(v) => setOpt("indexes", v)} />
          <SwitchRow title={t("transfer.foreignKeys")} checked={options.foreignKeys} disabled={!structure} onChange={(v) => setOpt("foreignKeys", v)} />
          <SwitchRow
            title={t("transfer.indexesAfterData")}
            desc={t("transfer.indexesAfterDataDesc")}
            checked={options.indexesAfterData}
            disabled={!structure || !data}
            onChange={(v) => setOpt("indexesAfterData", v)}
          />
          <SwitchRow title={t("transfer.emptyTarget")} desc={t("transfer.emptyTargetDesc")} checked={options.empty} disabled={!data} onChange={(v) => setOpt("empty", v)} />
          <SwitchRow title={t("transfer.transaction")} desc={t("transfer.transactionDesc")} checked={options.transaction} disabled={!data} onChange={(v) => setOpt("transaction", v)} />
          <SwitchRow
            title={t("transfer.disableFkChecks")}
            desc={t("transfer.disableFkChecksDesc")}
            checked={options.disableFkChecks}
            disabled={!data}
            onChange={(v) => setOpt("disableFkChecks", v)}
          />
          <SwitchRow
            title={t("transfer.continueOnError")}
            desc={t("transfer.continueTransferDesc")}
            checked={options.continueOnError}
            onChange={(v) => setOpt("continueOnError", v)}
          />
        </div>
      </div>
    );
  } else {
    const done = rows?.filter((r) => r.state !== "pending" && r.state !== "running").length ?? 0;
    body = (
      <div className="flex flex-col gap-3">
        <div className="text-xs text-muted">
          {t("transfer.summary", {
            n: selected.length,
            source: [srcConn?.name, srcConn?.caps.databases ? source.database : "", source.schema].filter(Boolean).join(" · "),
            target: [dstConn?.name, dstConn?.caps.databases ? dest.database : "", dest.schema].filter(Boolean).join(" · "),
          })}
        </div>
        {dstTarget && <ProductionWarning target={dstTarget} />}
        {rows && (
          <>
            {running && <ProgressBar value={rows.length ? done / rows.length : null} />}
            <div className="max-h-52 overflow-auto rounded-lg border border-line">
              <table className="w-full text-xs">
                <thead className="sticky top-0 z-10 bg-subtle">
                  <tr className="text-left text-muted">
                    <th className="w-8 px-2.5 py-1.5" />
                    <th className="px-2.5 py-1.5 font-medium">{t("transfer.sourceTable")}</th>
                    <th className="px-2.5 py-1.5 font-medium">{t("transfer.targetTable")}</th>
                    <th className="px-2.5 py-1.5 text-right font-medium">{t("transfer.rowsCol")}</th>
                    <th className="px-2.5 py-1.5 text-right font-medium">{t("transfer.errorsCol")}</th>
                    <th className="px-2.5 py-1.5 text-right font-medium">{t("transfer.speedCol")}</th>
                    <th className="px-2.5 py-1.5 text-right font-medium">{t("transfer.elapsed")}</th>
                  </tr>
                </thead>
                <tbody>
                  {rows.map((r, i) => (
                    <tr key={i} className="border-t border-line">
                      <td className="px-2.5 py-1" title={t(`transfer.state.${r.state}`)}>
                        {STATE_ICON[r.state]}
                      </td>
                      <td className="max-w-48 truncate px-2.5 py-1 font-mono">{r.name}</td>
                      <td className="max-w-48 truncate px-2.5 py-1 font-mono">{r.target}</td>
                      <td className="px-2.5 py-1 text-right tabular-nums">
                        {r.total !== null ? `${formatNumber(r.rows)} / ${formatNumber(r.total)}` : r.rows ? formatNumber(r.rows) : ""}
                      </td>
                      <td className={cx("px-2.5 py-1 text-right tabular-nums", r.errors > 0 && "text-red-600 dark:text-red-400")}>{r.errors || ""}</td>
                      <td className="px-2.5 py-1 text-right text-muted tabular-nums">
                        {r.rows && r.elapsedMs >= 500 ? t("transfer.speed", { n: formatNumber(Math.round((r.rows * 1000) / r.elapsedMs)) }) : ""}
                      </td>
                      <td className="px-2.5 py-1 text-right text-muted tabular-nums">{r.elapsedMs ? formatDuration(r.elapsedMs) : ""}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}
        {result && (
          <div className={cx("text-xs", result.errors ? "text-red-600 dark:text-red-400" : "text-muted")}>
            {result.cancelled
              ? t("transfer.cancelled")
              : t("transfer.transferDone", {
                  tables: formatNumber(result.tables),
                  objects: formatNumber(result.objects),
                  rows: formatNumber(result.rows),
                  errors: formatNumber(result.errors),
                  warnings: formatNumber(result.warnings),
                  time: formatDuration(result.elapsedMs),
                })}
          </div>
        )}
        {log.length > 0 && (
          <Field
            label={t("transfer.log")}
            extra={
              !running && (
                <Button size="sm" variant="ghost" icon={<Download size={13} />} onClick={exportLog}>
                  {t("transfer.exportLog")}
                </Button>
              )
            }
          >
            <div className="max-h-56 overflow-auto rounded-lg border border-line py-1 text-xs">
              {log.map((e, i) => (
                <div key={i} className="flex w-max min-w-full gap-2 px-3 py-0.5">
                  <span className="shrink-0 text-muted tabular-nums">{formatClock(e.time)}</span>
                  {LEVEL_ICON[e.level]}
                  <div className="select-text">
                    <div className={cx("whitespace-nowrap", e.level === "error" && "text-red-600 dark:text-red-400")}>{tm(e.msg)}</div>
                    {e.error && <div className="whitespace-nowrap text-red-600 dark:text-red-400">{errorMessage(e.error)}</div>}
                    {e.sql && <pre className="font-mono text-[11px] whitespace-nowrap text-muted">{e.sql}</pre>}
                  </div>
                </div>
              ))}
              <div ref={logEnd} />
            </div>
          </Field>
        )}
      </div>
    );
  }

  return (
    <Dialog
      open={!hidden}
      onClose={running ? undefined : onClose}
      title={title}
      width="max-w-4xl"
      divided
      footer={
        running ? (
          <>
            {onMinimize && (
              <Button className="mr-auto" icon={<Minus size={14} />} onClick={onMinimize}>
                {t("run.background")}
              </Button>
            )}
            <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
              {t("query.stop")}
            </Button>
          </>
        ) : (
          <>
            <div className="mr-auto">
              <Menu
                trigger={(open) => (
                  <Button icon={<Bookmark size={14} />} onClick={open}>
                    {t("profile.title")}
                  </Button>
                )}
                items={[
                  ...(profiles.length
                    ? profiles.map((p) => ({ label: p.name, checked: p.id === profile?.id, onClick: () => loadProfile(p) }))
                    : [{ label: t("profile.none"), disabled: true, onClick: () => {} }]),
                  {
                    label: t("profile.save"),
                    icon: <Save size={14} />,
                    divider: true,
                    disabled: !srcReady || !list,
                    onClick: () => (profile ? saveProfile(profile.name, profile.id) : setNaming("")),
                  },
                  { label: t("profile.saveAs"), icon: <Save size={14} />, disabled: !srcReady || !list, onClick: () => setNaming(profile?.name ?? "") },
                  { label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, disabled: !profile, onClick: () => setDeleting(true) },
                ]}
              />
            </div>
            {result ? (
              <Button variant="primary" icon={<CircleCheck size={14} />} onClick={onClose}>
                {t("common.done")}
              </Button>
            ) : (
              <Button onClick={onClose}>{t("common.cancel")}</Button>
            )}
            {!result && step > 0 && (
              <Button icon={<ArrowLeft size={14} />} onClick={() => setStep(step - 1)}>
                {t("transfer.back")}
              </Button>
            )}
            {result ? null : step < 3 ? (
              <Button variant="primary" disabled={!canNext} onClick={() => setStep(step + 1)}>
                {t("transfer.next")}
                <ArrowRight size={14} />
              </Button>
            ) : (
              <Button
                variant={dstConn?.production ? "danger" : "primary"}
                icon={<Play size={14} />}
                disabled={!selected.length || !srcReady || !dstReady}
                onClick={() => (dstConn?.production ? setConfirm(true) : run())}
              >
                {t("transfer.transferStart")}
              </Button>
            )}
          </>
        )
      }
    >
      <Steps
        steps={steps}
        step={step}
        source={{ label: endpointText(source, conns), kind: srcConn?.kind }}
        target={{ label: endpointText(dest, conns), kind: dstConn?.kind }}
      />
      {body}
      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("transfer.productionTransfer", { name: dstConn?.name ?? "" })}
        danger
        onConfirm={run}
        onClose={() => setConfirm(false)}
      />
      <Confirm
        open={deleting}
        title={t("profile.delete")}
        message={t("profile.deleteMessage", { name: profile?.name ?? "" })}
        danger
        onConfirm={deleteProfile}
        onClose={() => setDeleting(false)}
      />
      <Dialog
        open={naming !== null}
        onClose={() => setNaming(null)}
        title={t("profile.save")}
        footer={
          <>
            <Button onClick={() => setNaming(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!naming?.trim()} onClick={() => naming?.trim() && saveProfile(naming.trim(), "")}>
              {t("common.save")}
            </Button>
          </>
        }
      >
        <Field label={t("profile.name")}>
          <Input
            autoFocus
            value={naming ?? ""}
            onChange={(e) => setNaming(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && naming?.trim() && saveProfile(naming.trim(), "")}
          />
        </Field>
      </Dialog>
    </Dialog>
  );
}
