import {
  ArrowLeft,
  ArrowRight,
  Bookmark,
  Camera,
  ChevronDown,
  ChevronRight,
  CircleCheck,
  CircleX,
  GitCompareArrows,
  Info,
  Loader2,
  Minus,
  Play,
  RefreshCw,
  Save,
  Square,
  Trash2,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { errorMessage, fileApi, profileApi, runLogApi, schemaSyncApi, transferApi } from "../lib/api";
import { roundProgress, useRunSlot } from "../lib/runs";
import { useDb } from "../lib/db";
import { fileName, fileStamp, formatDateTime, formatDuration, formatNumber, KIND_LABEL } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { OBJECT_KINDS, objId, objLabel } from "../lib/objects";
import { useSqlConns, useSettings, useToast } from "../lib/store";
import type {
  DiffStatus,
  ObjectDiff,
  ObjectKind,
  Profile,
  SchemaCompareOptions,
  SchemaCompareResult,
  SchemaReadProgress,
  SchemaRunEvent,
  SchemaRunResult,
  RunStatus,
  SchemaSyncConfig,
  SnapshotInfo,
  TransferEndpoint,
} from "../lib/types";
import type { ObjTarget } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import SqlEditor from "./SqlEditor";
import { FilePicker, ProductionWarning, ProgressBar, Steps } from "./TransferDialogs";
import { EndPicker, endpointOf, endpointText, keepConn } from "./TransferWizard";
import { Button, Confirm, cx, Dialog, Field, Input, Menu, Segmented, SwitchRow } from "./ui";

/** 与后端 CompareOptions 的默认值一致。 */
const DEFAULT_OPTIONS: SchemaCompareOptions = {
  comments: true,
  charset: true,
  autoIncrement: false,
  tableOptions: true,
  ignoreCase: false,
  ignoreWhitespace: true,
};

const STATUSES: DiffStatus[] = ["create", "alter", "drop", "same"];

const STATUS_COLOR: Record<DiffStatus, string> = {
  create: "text-emerald-600 dark:text-emerald-400",
  alter: "text-amber-600 dark:text-amber-400",
  drop: "text-red-600 dark:text-red-400",
  same: "text-muted",
};

const diffId = (d: ObjectDiff) => objId(d);
/** 有语句可以执行的对象才能勾选。 */
const selectable = (d: ObjectDiff) => d.status !== "same" && d.steps.length > 0;
/** 默认勾选：删除不勾选，要用户自己确认。 */
const defaultChecked = (diffs: ObjectDiff[]) => new Set(diffs.filter((d) => selectable(d) && d.status !== "drop").map(diffId));

interface Row {
  left: string | null;
  right: string | null;
  changed: boolean;
}

/** 按行比较两段定义，左右对齐；空白差异不算不同。 */
function lineDiff(source: string, target: string): Row[] {
  const a = source ? source.split("\n") : [];
  const b = target ? target.split("\n") : [];
  const norm = (s: string) => s.trim().replace(/\s+/g, " ");
  const na = a.map(norm);
  const nb = b.map(norm);
  const n = a.length;
  const m = b.length;
  const rows: Row[] = [];
  if (n * m > 4_000_000) {
    for (let i = 0; i < Math.max(n, m); i++) rows.push({ left: a[i] ?? null, right: b[i] ?? null, changed: na[i] !== nb[i] });
    return rows;
  }
  const dp = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--)
    for (let j = m - 1; j >= 0; j--) dp[i][j] = na[i] === nb[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
  let left: string[] = [];
  let right: string[] = [];
  const flush = () => {
    for (let k = 0; k < Math.max(left.length, right.length); k++) rows.push({ left: left[k] ?? null, right: right[k] ?? null, changed: true });
    left = [];
    right = [];
  };
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && na[i] === nb[j]) {
      flush();
      rows.push({ left: a[i++], right: b[j++], changed: false });
    } else if (j >= m || (i < n && dp[i + 1][j] >= dp[i][j + 1])) left.push(a[i++]);
    else right.push(b[j++]);
  }
  flush();
  return rows;
}

/** 两侧定义并排显示，不同的行高亮：左边是源（同步后的样子），右边是目标现在的样子。 */
function DdlCompare({ diff }: { diff: ObjectDiff }) {
  const { t } = useI18n();
  const rows = useMemo(() => lineDiff(diff.sourceDdl, diff.targetDdl), [diff]);
  const cell = (text: string | null, changed: boolean, side: "left" | "right") => (
    <pre
      className={cx(
        "min-h-[1.25rem] px-2.5 font-mono text-[12px] leading-5 whitespace-pre-wrap break-all select-text",
        text === null ? "bg-subtle/60" : changed && (side === "left" ? "bg-emerald-500/12" : "bg-red-500/12"),
      )}
    >
      {text}
    </pre>
  );
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-lg border border-line">
      <div className="grid shrink-0 grid-cols-2 border-b border-line bg-subtle text-xs font-medium text-muted">
        <span className="px-2.5 py-1.5">{t("sync.sourceDdl")}</span>
        <span className="border-l border-line px-2.5 py-1.5">{t("sync.targetDdl")}</span>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {!diff.sourceDdl && !diff.targetDdl ? (
          <div className="px-3 py-2 text-xs text-muted">{t("sync.none")}</div>
        ) : (
          rows.map((r, i) => (
            <div key={i} className="grid grid-cols-2">
              {cell(diff.sourceDdl ? r.left : i === 0 ? t("sync.none") : null, r.changed, "left")}
              <div className="border-l border-line">{cell(diff.targetDdl ? r.right : i === 0 ? t("sync.none") : null, r.changed, "right")}</div>
            </div>
          ))
        )}
      </div>
    </div>
  );
}

/** 结构同步向导：选择源（连接或结构快照）和目标，比较，勾选差异生成部署脚本，执行后自动重新比较。 */
export function SchemaSyncWizard({
  target: initial,
  profile: initialProfile,
  direct = false,
  sessionId,
  hidden = false,
  onMinimize,
  onRestore,
  onClose,
  onDone,
}: {
  /** 预选的源。目标连接不预选，由用户选择。 */
  target: ObjTarget | null;
  /** 打开后载入的配置。 */
  profile?: Profile<SchemaSyncConfig>;
  /** 载入配置后直接比较，停在确认执行的那一步。 */
  direct?: boolean;
  sessionId: string;
  hidden?: boolean;
  onMinimize?: () => void;
  onRestore?: () => void;
  onClose: () => void;
  onDone: (target: ObjTarget) => void;
}) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const db = useDb();
  const conns = useSqlConns();
  const { settings } = useSettings();

  const [step, setStep] = useState(0);
  const [srcMode, setSrcMode] = useState<"db" | "snapshot">("db");
  const [source, setSource] = useState<TransferEndpoint>(() => endpointOf(initial));
  const [snapshot, setSnapshot] = useState<SnapshotInfo | null>(null);
  const [target, setTarget] = useState<TransferEndpoint>(() => endpointOf(null));
  const [options, setOptions] = useState<SchemaCompareOptions>(DEFAULT_OPTIONS);
  const [kinds, setKinds] = useState<ObjectKind[]>(OBJECT_KINDS);
  const [progress, setProgress] = useState<SchemaReadProgress | null>(null);
  const [comparing, setComparing] = useState(false);
  const [result, setResult] = useState<SchemaCompareResult | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [focus, setFocus] = useState("");
  const [showSame, setShowSame] = useState(false);
  const [collapsed, setCollapsed] = useState<Set<DiffStatus>>(new Set());
  const [script, setScript] = useState("");
  const [scriptVersion, setScriptVersion] = useState(0);
  const [goOn, setGoOn] = useState(false);
  const [running, setRunning] = useState(false);
  const [runTotal, setRunTotal] = useState(0);
  const [runRows, setRunRows] = useState<Extract<SchemaRunEvent, { type: "stmt" }>[]>([]);
  const [runResult, setRunResult] = useState<SchemaRunResult | null>(null);
  const [after, setAfter] = useState<SchemaCompareResult | null>(null);
  const [confirm, setConfirm] = useState<"loss" | "production" | null>(null);
  const [snapSaving, setSnapSaving] = useState(false);
  const task = useRef<string | null>(null);
  const stmtRef = useRef<Extract<SchemaRunEvent, { type: "stmt" }>[]>([]);
  /** 直接运行：配置载入且两端可用后自动比较，只触发一次。 */
  const pendingDirect = useRef(false);
  const directStarted = useRef(false);
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;
  const [profile, setProfile] = useState<Profile<SchemaSyncConfig> | null>(null);
  const [profiles, setProfiles] = useState<Profile<SchemaSyncConfig>[]>([]);
  const [naming, setNaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const runEnd = useRef<HTMLDivElement>(null);

  const srcConn = srcMode === "db" ? conns.find((c) => c.id === source.connId) : undefined;
  const dstConn = conns.find((c) => c.id === target.connId);
  const endReady = (c: typeof dstConn, e: TransferEndpoint) => !!c && !!e.database && (!c.caps.schemas || !!e.schema);
  const srcReady = srcMode === "db" ? endReady(srcConn, source) : !!snapshot;
  const dstReady = endReady(dstConn, target);
  const srcKind = srcMode === "db" ? srcConn?.kind : snapshot?.kind;
  const kindMismatch = !!srcKind && !!dstConn && srcKind !== dstConn.kind;
  const dstConns = useMemo(() => conns.filter((c) => !srcKind || c.kind === srcKind || c.id === target.connId), [conns, srcKind, target.connId]);
  const canCompare = srcReady && dstReady && !kindMismatch && kinds.length > 0;
  const dstTarget: ObjTarget | null = dstConn ? { conn: dstConn, database: target.database, schema: target.schema } : null;
  const busy = comparing || running || snapSaving;

  const diffs = result?.diffs ?? [];
  const selected = useMemo(() => diffs.filter((d) => checked.has(diffId(d)) && selectable(d)), [diffs, checked]);
  const focused = diffs.find((d) => diffId(d) === focus);
  const count = (s: DiffStatus) => diffs.filter((d) => d.status === s).length;

  const reloadProfiles = () => profileApi.list<SchemaSyncConfig>("structureSync").then(setProfiles).catch(toast.error);
  useEffect(() => {
    reloadProfiles();
  }, []);

  useEffect(() => {
    runEnd.current?.scrollIntoView({ block: "nearest" });
  }, [runRows.length]);

  const buildConfig = (): SchemaSyncConfig => ({
    source: srcMode === "db" ? { ...source, snapshot: "" } : { connId: "", database: "", schema: "", snapshot: snapshot?.path ?? "" },
    target,
    options,
    kinds,
  });

  /** 比较并更新结果；出错或停止时返回 null。 */
  const compareNow = async (): Promise<SchemaCompareResult | null> => {
    if (srcMode === "db" && !(await db.open(source.connId))) return null;
    if (!(await db.open(target.connId))) return null;
    const id = transferApi.newTask();
    task.current = id;
    setComparing(true);
    setProgress(null);
    try {
      const r = await schemaSyncApi.compare(id, buildConfig(), setProgress);
      if (r.cancelled) {
        toast.info(t("transfer.cancelled"));
        return null;
      }
      setResult(r);
      setChecked(defaultChecked(r.diffs));
      const first = r.diffs.find((d) => d.status !== "same") ?? r.diffs[0];
      setFocus((f) => (r.diffs.some((d) => diffId(d) === f) ? f : first ? diffId(first) : ""));
      return r;
    } catch (e) {
      toast.error(e);
      return null;
    } finally {
      task.current = null;
      setComparing(false);
      setProgress(null);
    }
  };

  const compare = async () => {
    setAfter(null);
    setRunResult(null);
    setRunRows([]);
    if (await compareNow()) setStep(1);
  };

  const toScript = async () => {
    try {
      const sql = await schemaSyncApi.script(target, selected.flatMap((d) => d.steps));
      setScript(sql);
      setScriptVersion((v) => v + 1);
      setRunResult(null);
      setRunRows([]);
      setAfter(null);
      setStep(2);
    } catch (e) {
      toast.error(e);
    }
  };

  const scriptLog = (rows: Extract<SchemaRunEvent, { type: "stmt" }>[]) =>
    rows
      .map((e) => {
        const lines = [e.sql];
        if (e.error) lines.push(errorMessage(e.error));
        return lines.join("\n");
      })
      .join("\n\n");

  const remember = (startedAt: number, status: RunStatus, rowsN: number, errors: number, elapsedMs: number, text: string, thrown: boolean) => {
    const name = profile?.name || t("sync.title");
    void runLogApi
      .add({
        startedAt,
        elapsedMs,
        kind: "structureSync",
        profileName: profile?.name ?? "",
        source: srcMode === "db" ? endpointText(source, conns) : fileName(snapshot?.path ?? ""),
        target: endpointText(target, conns),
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
    setConfirm(null);
    if (!(await db.open(target.connId))) return;
    const id = transferApi.newTask();
    task.current = id;
    const startedAt = Date.now();
    setRunning(true);
    setRunTotal(0);
    stmtRef.current = [];
    setRunRows([]);
    setRunResult(null);
    setAfter(null);
    try {
      const r = await schemaSyncApi.run(id, { ...target, script, continueOnError: goOn }, (e) => {
        if (e.type === "plan") setRunTotal(e.total);
        else
          setRunRows((l) => {
            const next = [...l, e];
            stmtRef.current = next;
            return next;
          });
      });
      setRunResult(r);
      remember(startedAt, r.cancelled ? "stopped" : r.errors > 0 ? "failed" : "success", r.statements, r.errors, r.elapsedMs, scriptLog(stmtRef.current), false);
      if (dstTarget) onDone(dstTarget);
      if (r.cancelled) return;
      task.current = null;
      setRunning(false);
      setAfter(await compareNow());
    } catch (e) {
      toast.error(e);
      remember(startedAt, "failed", stmtRef.current.length, 1, Date.now() - startedAt, scriptLog(stmtRef.current) || errorMessage(e), true);
    } finally {
      task.current = null;
      setRunning(false);
    }
  };

  const drops = selected.filter((d) => d.status === "drop").length;
  const losses = selected.reduce((n, d) => n + d.dataLoss.length, 0);
  const startRun = () => (drops || losses ? setConfirm("loss") : dstConn?.production ? setConfirm("production") : run());

  const saveScript = async () => {
    try {
      const path = await fileApi.saveSql(null, `sync-${fileStamp(Date.now())}`, script);
      if (path) toast.success(t("sync.scriptSaved", { file: fileName(path) }));
    } catch (e) {
      toast.error(e);
    }
  };

  const pickSnapshot = async () => {
    try {
      const info = await schemaSyncApi.pickSnapshot();
      if (info) setSnapshot(info);
    } catch (e) {
      toast.error(e);
    }
  };

  const saveSnapshot = async () => {
    if (!srcReady || srcMode !== "db" || !(await db.open(source.connId))) return;
    try {
      const name = [srcConn?.name, srcConn?.caps.databases ? source.database : "", source.schema, fileStamp(Date.now())].filter(Boolean).join("-");
      const path = await schemaSyncApi.pickSnapshotSave(name);
      if (!path) return;
      const id = transferApi.newTask();
      task.current = id;
      setSnapSaving(true);
      const info = await schemaSyncApi.saveSnapshot(id, { ...source, path }, setProgress);
      if (info) toast.success(t("sync.snapshotSaved", { file: fileName(info.path) }));
      else toast.info(t("transfer.cancelled"));
    } catch (e) {
      toast.error(e);
    } finally {
      task.current = null;
      setSnapSaving(false);
      setProgress(null);
    }
  };

  const loadProfile = async (p: Profile<SchemaSyncConfig>, quiet = false) => {
    const c = p.config;
    const src = keepConn(c.source, conns);
    const dst = keepConn(c.target, conns);
    const missing = src !== c.source || dst !== c.target;
    if (missing) toast.error(t("profile.connMissing"));
    else if (!quiet) toast.success(t("profile.loaded", { name: p.name }));
    let snapshotOk = !c.source.snapshot;
    if (!c.source.snapshot) {
      setSrcMode("db");
      setSource({ connId: src.connId, database: src.database, schema: src.schema });
    } else {
      setSrcMode("snapshot");
      try {
        setSnapshot(await schemaSyncApi.snapshotInfo(c.source.snapshot));
        snapshotOk = true;
      } catch (e) {
        setSnapshot(null);
        toast.error(e);
      }
    }
    setTarget(dst);
    setOptions({ ...DEFAULT_OPTIONS, ...c.options });
    setKinds(c.kinds.length ? c.kinds : OBJECT_KINDS);
    setProfile(p);
    setResult(null);
    setStep(0);
    pendingDirect.current = direct && quiet && !missing && snapshotOk;
  };
  useEffect(() => {
    if (!pendingDirect.current || directStarted.current) return;
    if (!srcReady || !dstReady || kindMismatch) {
      if (profile && pendingDirect.current) {
        directStarted.current = true;
        pendingDirect.current = false;
      }
      return;
    }
    directStarted.current = true;
    pendingDirect.current = false;
    const tgt = target;
    void (async () => {
      const r = await compareNow();
      if (!r) return;
      const chosen = r.diffs.filter((d) => selectable(d) && d.status !== "drop");
      try {
        const sql = await schemaSyncApi.script(tgt, chosen.flatMap((d) => d.steps));
        setScript(sql);
        setScriptVersion((v) => v + 1);
        setRunResult(null);
        setRunRows([]);
        setAfter(null);
        setStep(2);
      } catch (e) {
        toast.error(e);
        setStep(1);
      }
    })();
  }, [srcReady, dstReady, kindMismatch, source.connId, source.database, source.schema, target.connId, target.database, target.schema, snapshot?.path, profile]);
  useEffect(() => {
    if (initialProfile) loadProfile(initialProfile, true);
  }, []);

  const saveProfile = async (name: string, id: string) => {
    setNaming(null);
    try {
      const p = await profileApi.save<SchemaSyncConfig>({ id, name, kind: "structureSync", updatedAt: 0, config: buildConfig() });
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

  const toggle = (ids: string[], on: boolean) =>
    setChecked((c) => {
      const next = new Set(c);
      for (const id of ids) {
        if (on) next.add(id);
        else next.delete(id);
      }
      return next;
    });

  const setOpt = <K extends keyof SchemaCompareOptions>(k: K, v: SchemaCompareOptions[K]) => setOptions((o) => ({ ...o, [k]: v }));
  const caps = dstConn?.caps;
  const progressText = progress && t("sync.reading", { side: t(`sync.side.${progress.side}`), done: progress.done, total: progress.total, object: progress.object });

  let body: ReactNode;
  if (step === 0) {
    body = (
      <div className="flex flex-col gap-5">
        <div className="grid grid-cols-[1fr_auto_1fr] gap-4">
          <section className="flex flex-col gap-3">
            <div className="flex items-center justify-between gap-2">
              <span className="text-sm font-medium">{t("transfer.source")}</span>
              <Segmented
                value={srcMode}
                onChange={setSrcMode}
                options={[
                  { value: "db", label: t("sync.sourceDb") },
                  { value: "snapshot", label: t("sync.sourceSnapshot") },
                ]}
              />
            </div>
            {srcMode === "db" ? (
              <>
                <EndPicker value={source} conns={conns} peer={target} onChange={(p) => setSource((s) => ({ ...s, ...p }))} />
                <div>
                  <Button size="sm" icon={<Camera size={13} />} disabled={!srcReady || busy} onClick={saveSnapshot}>
                    {t("sync.saveSnapshot")}
                  </Button>
                </div>
              </>
            ) : (
              <Field label={t("sync.snapshotFile")}>
                <FilePicker path={snapshot?.path ?? ""} onPick={pickSnapshot} />
                {snapshot && (
                  <span className="mt-1 text-xs text-muted">
                    {t("sync.snapshotInfo", {
                      kind: KIND_LABEL[snapshot.kind],
                      name: [snapshot.database, snapshot.schema].filter(Boolean).join(" · "),
                      time: formatDateTime(snapshot.createdAt),
                      tables: formatNumber(snapshot.tables),
                      objects: formatNumber(snapshot.objects),
                    })}
                  </span>
                )}
              </Field>
            )}
          </section>
          <ArrowRight size={16} className="mt-9 text-muted" />
          <section className="flex flex-col gap-3">
            <div className="flex h-[30px] items-center text-sm font-medium">{t("transfer.target")}</div>
            <EndPicker
              value={target}
              conns={dstConns}
              peer={srcMode === "db" ? source : { connId: "", database: snapshot?.database ?? "", schema: snapshot?.schema ?? "" }}
              follow
              onChange={(p) => setTarget((s) => ({ ...s, ...p }))}
            />
          </section>
        </div>
        {kindMismatch && <div className="text-xs text-red-600 dark:text-red-400">{t("err.syncKindMismatch")}</div>}
        <div className="grid grid-cols-2 gap-x-8 gap-y-3">
          {(caps?.comments ?? true) && <SwitchRow title={t("sync.opt.comments")} checked={options.comments} onChange={(v) => setOpt("comments", v)} />}
          {(caps?.charset ?? true) && <SwitchRow title={t("sync.opt.charset")} checked={options.charset} onChange={(v) => setOpt("charset", v)} />}
          {(caps?.tableOptions ?? true) && (
            <SwitchRow title={t("sync.opt.autoIncrement")} checked={options.autoIncrement} onChange={(v) => setOpt("autoIncrement", v)} />
          )}
          <SwitchRow title={t("sync.opt.tableOptions")} desc={t("sync.opt.tableOptionsDesc")} checked={options.tableOptions} onChange={(v) => setOpt("tableOptions", v)} />
          <SwitchRow title={t("sync.opt.ignoreCase")} checked={options.ignoreCase} onChange={(v) => setOpt("ignoreCase", v)} />
          <SwitchRow
            title={t("sync.opt.ignoreWhitespace")}
            desc={t("sync.opt.ignoreWhitespaceDesc")}
            checked={options.ignoreWhitespace}
            onChange={(v) => setOpt("ignoreWhitespace", v)}
          />
        </div>
        <Field label={t("sync.kinds")}>
          <div className="flex flex-wrap gap-x-4 gap-y-2">
            {OBJECT_KINDS.map((k) => (
              <label key={k} className="flex cursor-pointer items-center gap-1.5 text-[13px]">
                <input
                  type="checkbox"
                  className="accent-[var(--color-accent)]"
                  checked={kinds.includes(k)}
                  onChange={() => setKinds((l) => (l.includes(k) ? l.filter((x) => x !== k) : OBJECT_KINDS.filter((x) => x === k || l.includes(x))))}
                />
                <ObjectIcon kind={k} />
                {t(`obj.kind.${k}`)}
              </label>
            ))}
          </div>
        </Field>
        {dstTarget && <ProductionWarning target={dstTarget} />}
      </div>
    );
  } else if (step === 1) {
    const groups = STATUSES.filter((s) => count(s) > 0 && (s !== "same" || showSame));
    body = (
      <div className="flex flex-col gap-3">
        <div className="flex items-center gap-3 text-xs">
          <span className="flex-1 text-muted">
            {diffs.every((d) => d.status === "same")
              ? t("sync.allSame")
              : t("sync.summary", {
                  create: count("create"),
                  alter: count("alter"),
                  drop: count("drop"),
                  same: count("same"),
                  time: formatDuration(result?.elapsedMs ?? 0),
                })}
          </span>
          <label className="flex cursor-pointer items-center gap-1.5">
            <input type="checkbox" className="accent-[var(--color-accent)]" checked={showSame} onChange={() => setShowSame((v) => !v)} />
            {t("sync.showSame")}
          </label>
        </div>
        <div className="grid h-[28rem] grid-cols-[18rem_1fr] gap-4">
          <div className="min-h-0 overflow-y-auto rounded-lg border border-line py-1">
            {!groups.length && <div className="px-3 py-2 text-xs text-muted">{t("sync.allSame")}</div>}
            {groups.map((s) => {
              const items = diffs.filter((d) => d.status === s);
              const ids = items.filter(selectable).map(diffId);
              const on = ids.filter((id) => checked.has(id)).length;
              const open = !collapsed.has(s);
              return (
                <div key={s}>
                  <div className="flex h-7 items-center gap-1.5 px-2 text-[13px] font-medium">
                    <button
                      className="text-muted"
                      onClick={() =>
                        setCollapsed((c) => {
                          const next = new Set(c);
                          if (!next.delete(s)) next.add(s);
                          return next;
                        })
                      }
                    >
                      {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                    </button>
                    <input
                      type="checkbox"
                      className="accent-[var(--color-accent)]"
                      disabled={!ids.length}
                      checked={!!ids.length && on === ids.length}
                      ref={(el) => {
                        if (el) el.indeterminate = on > 0 && on < ids.length;
                      }}
                      onChange={() => toggle(ids, on < ids.length)}
                    />
                    <span className={STATUS_COLOR[s]}>{t(`sync.status.${s}`)}</span>
                    <span className="text-xs font-normal text-muted">{items.length}</span>
                  </div>
                  {open &&
                    OBJECT_KINDS.filter((k) => items.some((d) => d.kind === k)).map((k) => (
                      <div key={k}>
                        <div className="flex h-6 items-center gap-1.5 pl-9 text-[11px] text-muted">
                          <ObjectIcon kind={k} />
                          {t(`obj.kind.${k}`)}
                        </div>
                        {items
                          .filter((d) => d.kind === k)
                          .map((d) => {
                            const id = diffId(d);
                            return (
                              <div
                                key={id}
                                className={cx("flex h-7 cursor-pointer items-center gap-2 pr-2 pl-9 text-[13px] hover:bg-subtle", focus === id && "bg-accent/10")}
                                onClick={() => setFocus(id)}
                              >
                                <input
                                  type="checkbox"
                                  className="accent-[var(--color-accent)]"
                                  disabled={!selectable(d)}
                                  checked={selectable(d) && checked.has(id)}
                                  onClick={(e) => e.stopPropagation()}
                                  onChange={() => toggle([id], !checked.has(id))}
                                />
                                <span className="min-w-0 flex-1 truncate font-mono text-xs">{objLabel(d)}</span>
                                {d.table && <span className="truncate text-[11px] text-muted">{d.table}</span>}
                                {d.error && <CircleX size={12} className="shrink-0 text-red-600 dark:text-red-400" />}
                                {d.dataLoss.length > 0 && <TriangleAlert size={12} className="shrink-0 text-red-500" />}
                              </div>
                            );
                          })}
                      </div>
                    ))}
                </div>
              );
            })}
          </div>
          <div className="flex min-h-0 flex-col gap-2">
            {!focused ? (
              <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">{t("sync.pickObject")}</div>
            ) : (
              <>
                <DdlCompare diff={focused} />
                {(focused.error || focused.dataLoss.length > 0 || focused.notes.length > 0) && (
                  <div className="flex max-h-28 shrink-0 flex-col gap-1 overflow-y-auto rounded-lg border border-line px-3 py-2 text-xs">
                    {focused.error && (
                      <div className="flex items-start gap-1.5 text-red-600 dark:text-red-400">
                        <CircleX size={12} className="mt-0.5 shrink-0" />
                        <span className="select-text">{tm(focused.error)}</span>
                      </div>
                    )}
                    {focused.dataLoss.map((m, i) => (
                      <div key={`l${i}`} className="flex items-start gap-1.5 text-red-600 dark:text-red-400">
                        <TriangleAlert size={12} className="mt-0.5 shrink-0" />
                        <span className="select-text">{tm(m)}</span>
                      </div>
                    ))}
                    {focused.notes.map((m, i) => (
                      <div key={`n${i}`} className="flex items-start gap-1.5 text-muted">
                        <Info size={12} className="mt-0.5 shrink-0" />
                        <span className="select-text">{tm(m)}</span>
                      </div>
                    ))}
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      </div>
    );
  } else {
    const failed = runRows.filter((r) => r.error);
    const remaining = after ? after.diffs.filter((d) => d.status !== "same").length : 0;
    body = (
      <div className="flex flex-col gap-3">
        <div className="text-xs text-muted">{script ? t("sync.scriptHint") : t("sync.scriptEmpty")}</div>
        <div className="relative h-72 overflow-hidden rounded-lg border border-line">
          <SqlEditor
            key={scriptVersion}
            kind={result?.kind ?? dstConn?.kind ?? "mysql"}
            initial={script}
            tables={{}}
            fontSize={settings?.editor.fontSize ?? 13}
            fontFamily={settings?.editor.fontFamily}
            onChange={setScript}
            onRun={() => {}}
            onRunAll={() => {}}
          />
        </div>
        <SwitchRow title={t("transfer.continueOnError")} desc={t("transfer.continueOnErrorDesc")} checked={goOn} disabled={running} onChange={setGoOn} />
        {dstConn?.readOnly && <div className="text-xs text-amber-600 dark:text-amber-400">{t("sync.readOnly")}</div>}
        {dstTarget && <ProductionWarning target={dstTarget} />}
        {(running || runRows.length > 0) && (
          <div className="flex flex-col gap-2">
            {running && <ProgressBar value={runTotal ? runRows.length / runTotal : null} />}
            <div className="text-xs text-muted">
              {runResult
                ? runResult.cancelled
                  ? t("transfer.cancelled")
                  : t("sync.runDone", { n: formatNumber(runResult.statements), errors: formatNumber(runResult.errors), time: formatDuration(runResult.elapsedMs) })
                : t("sync.runProgress", { done: runRows.length, total: runTotal, errors: failed.length })}
            </div>
            <div className="max-h-44 overflow-auto rounded-lg border border-line py-1 text-xs">
              {runRows.map((r) => (
                <div key={r.index} className="flex w-max min-w-full gap-2 px-3 py-0.5">
                  {r.error ? (
                    <CircleX size={12} className="mt-0.5 shrink-0 text-red-600 dark:text-red-400" />
                  ) : (
                    <CircleCheck size={12} className="mt-0.5 shrink-0 text-emerald-600 dark:text-emerald-400" />
                  )}
                  <span className="w-16 shrink-0 text-muted tabular-nums">{t("transfer.line", { n: r.line })}</span>
                  <div className="select-text">
                    <pre className="font-mono text-[11px] whitespace-nowrap">{r.sql}</pre>
                    {r.error && <div className="whitespace-nowrap text-red-600 dark:text-red-400">{errorMessage(r.error)}</div>}
                  </div>
                  <span className="shrink-0 text-muted tabular-nums">{formatDuration(r.elapsedMs)}</span>
                </div>
              ))}
              <div ref={runEnd} />
            </div>
          </div>
        )}
        {after && (
          <div className={cx("flex items-center gap-2 text-xs", remaining ? "text-amber-600 dark:text-amber-400" : "text-emerald-600 dark:text-emerald-400")}>
            {remaining ? <TriangleAlert size={13} /> : <CircleCheck size={13} />}
            <span className="flex-1">{remaining ? t("sync.afterDiff", { n: remaining }) : t("sync.afterSame")}</span>
            {remaining > 0 && (
              <Button size="sm" variant="ghost" onClick={() => setStep(1)}>
                {t("sync.viewResult")}
              </Button>
            )}
          </div>
        )}
      </div>
    );
  }

  const title = profile ? `${t("sync.title")} · ${profile.name}` : t("sync.title");
  const steps = [t("transfer.stepEnds"), t("sync.stepCompare"), t("sync.stepScript")];
  useRunSlot({
    id: sessionId,
    kind: "structureSync",
    title,
    hidden,
    progress: running ? roundProgress(runTotal ? runRows.length / runTotal : 0) : null,
    restore: onRestore ?? (() => {}),
  });

  return (
    <Dialog
      open={!hidden}
      onClose={busy ? undefined : onClose}
      title={title}
      width="max-w-5xl"
      divided
      footer={
        busy ? (
          <>
            <span className="flex min-w-0 flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="shrink-0 animate-spin" />
              <span className="truncate">{running ? t("sync.running") : (progressText ?? t("common.loading"))}</span>
            </span>
            {running && onMinimize && (
              <Button icon={<Minus size={14} />} onClick={onMinimize}>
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
                    disabled: !srcReady || !dstReady,
                    onClick: () => (profile ? saveProfile(profile.name, profile.id) : setNaming("")),
                  },
                  { label: t("profile.saveAs"), icon: <Save size={14} />, disabled: !srcReady || !dstReady, onClick: () => setNaming(profile?.name ?? "") },
                  { label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, disabled: !profile, onClick: () => setDeleting(true) },
                ]}
              />
            </div>
            <Button onClick={onClose}>{t(runResult ? "common.close" : "common.cancel")}</Button>
            {step > 0 && (
              <Button icon={<ArrowLeft size={14} />} onClick={() => setStep(step - 1)}>
                {t("transfer.back")}
              </Button>
            )}
            {step === 0 && (
              <Button variant="primary" icon={<GitCompareArrows size={14} />} disabled={!canCompare} onClick={compare}>
                {t("sync.compare")}
              </Button>
            )}
            {step === 1 && (
              <>
                <Button icon={<RefreshCw size={14} />} onClick={compare}>
                  {t("sync.recompare")}
                </Button>
                <Button variant="primary" disabled={!selected.length} onClick={toScript}>
                  {t("sync.toScript", { n: selected.length })}
                  <ArrowRight size={14} />
                </Button>
              </>
            )}
            {step === 2 && (
              <>
                <Button icon={<Save size={14} />} disabled={!script.trim()} onClick={saveScript}>
                  {t("sync.saveScript")}
                </Button>
                <Button
                  variant={dstConn?.production || drops || losses ? "danger" : "primary"}
                  icon={<Play size={14} />}
                  disabled={!script.trim() || !!dstConn?.readOnly}
                  onClick={startRun}
                >
                  {t("sync.run")}
                </Button>
              </>
            )}
          </>
        )
      }
    >
      <Steps steps={steps} step={step} />
      {body}
      <Confirm
        open={confirm === "loss"}
        title={t("sync.confirmTitle")}
        message={t("sync.confirmLoss", { drops, losses })}
        danger
        onConfirm={() => (dstConn?.production ? setConfirm("production") : run())}
        onClose={() => setConfirm((c) => (c === "loss" ? null : c))}
      />
      <Confirm
        open={confirm === "production"}
        title={t("conn.productionConfirmTitle")}
        message={t("sync.productionRun", { name: dstConn?.name ?? "" })}
        danger
        onConfirm={run}
        onClose={() => setConfirm((c) => (c === "production" ? null : c))}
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
