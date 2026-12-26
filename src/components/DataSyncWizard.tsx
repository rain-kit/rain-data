import {
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  Bookmark,
  ChevronLeft,
  ChevronRight,
  CircleCheck,
  CircleX,
  DatabaseZap,
  FileCode,
  KeyRound,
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
import { dataSyncApi, dbApi, errorMessage, profileApi, runLogApi, transferApi } from "../lib/api";
import { roundProgress, useRunSlot } from "../lib/runs";
import { useDb } from "../lib/db";
import { cellText, fileName, fileStamp, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useSqlConns, useSettings, useToast } from "../lib/store";
import type {
  Cell,
  DataCompareResult,
  DataExecOptions,
  DataExecReq,
  DataRowsPage,
  DataRunEvent,
  DataRunResult,
  RunStatus,
  DataScriptPreview,
  DataSyncConfig,
  DataSyncOp,
  DataSyncPair,
  DataTableProgress,
  DataTableSummary,
  Profile,
  TableMeta,
  TransferEndpoint,
} from "../lib/types";
import type { ObjTarget } from "./ObjectActions";
import SqlEditor from "./SqlEditor";
import { ProductionWarning, ProgressBar, Steps } from "./TransferDialogs";
import { EndPicker, endpointOf, endpointText, keepConn } from "./TransferWizard";
import { Button, Confirm, ContextMenu, cx, Dialog, Field, IconButton, Input, Menu, Segmented, Select, SwitchRow } from "./ui";

const OPS: DataSyncOp[] = ["insert", "update", "delete"];
const PAGE = 100;
/** 执行时最多显示的出错语句数，与后端一致。 */
const MAX_ERRORS = 200;

/** 与后端 ExecOptions 的默认值一致。 */
const DEFAULT_OPTIONS: DataExecOptions = { transaction: true, continueOnError: false, disableFkChecks: false };

const OP_COLOR: Record<DataSyncOp, string> = {
  insert: "text-emerald-600 dark:text-emerald-400",
  update: "text-amber-600 dark:text-amber-400",
  delete: "text-red-600 dark:text-red-400",
};

interface PairOpt {
  target: string;
  key: string[];
  exclude: string[];
}

type OpFlags = Record<DataSyncOp, boolean>;
/** 一种差异勾选了哪些行：pick 为 false 时 rows 是取消勾选的行，为 true 时是勾选的行。 */
interface RowSel {
  pick: boolean;
  rows: Set<number>;
}
type Sels = Record<DataSyncOp, RowSel>;

const allOps = (): OpFlags => ({ insert: true, update: true, delete: true });
const rowSel = (on: boolean): RowSel => ({ pick: !on, rows: new Set() });
const allSels = (): Sels => ({ insert: rowSel(true), update: rowSel(true), delete: rowSel(true) });
const rowOn = (sel: RowSel | undefined, index: number) => !!sel && sel.rows.has(index) === sel.pick;
const differs = (s: DataTableSummary) => s.insert + s.update + s.delete > 0;
const checkbox = "accent-[var(--color-accent)]";

/** 差异明细里的一个值，NULL 和二进制用不同的样式。 */
function ValueCell({ v, changed, side }: { v: Cell | undefined; changed?: boolean; side?: "source" | "target" }) {
  const text = v === undefined ? "" : cellText(v, "NULL");
  return (
    <td
      className={cx(
        "max-w-[16rem] truncate border-l border-line px-2 py-1 font-mono text-[12px]",
        v === null && "text-muted italic",
        changed && (side === "target" ? "bg-red-500/12" : "bg-emerald-500/12"),
      )}
      title={text}
    >
      {text}
    </td>
  );
}

/** 数据同步向导：选择源和目标、配对表并设置比较键，比较后勾选差异，预览语句后执行或保存为脚本。 */
export function DataSyncWizard({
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
  profile?: Profile<DataSyncConfig>;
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
  const [source, setSource] = useState<TransferEndpoint>(() => endpointOf(initial));
  const [target, setTarget] = useState<TransferEndpoint>(() => endpointOf(null));
  const [srcTables, setSrcTables] = useState<string[] | null>(null);
  const [dstTables, setDstTables] = useState<string[] | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [pairs, setPairs] = useState<Record<string, PairOpt>>({});
  /** 表列表读到后要套用的配对：载入的配置。 */
  const wanted = useRef<DataSyncPair[] | null>(null);
  const [search, setSearch] = useState("");
  /** 比较哪几种差异。 */
  const [compareOps, setCompareOps] = useState<OpFlags>(allOps);
  const [focusTable, setFocusTable] = useState("");
  const [meta, setMeta] = useState<TableMeta | null>(null);

  const [comparing, setComparing] = useState(false);
  const [progress, setProgress] = useState<DataTableProgress | null>(null);
  const [compareTotal, setCompareTotal] = useState(0);
  const [result, setResult] = useState<DataCompareResult | null>(null);
  const [sels, setSels] = useState<Sels[]>([]);
  const [rowMenu, setRowMenu] = useState<{ x: number; y: number } | null>(null);
  const [tableMenu, setTableMenu] = useState<{ x: number; y: number } | null>(null);
  const [focusIdx, setFocusIdx] = useState(-1);
  const [tab, setTab] = useState<DataSyncOp>("insert");
  const [page, setPage] = useState(0);
  const [rows, setRows] = useState<DataRowsPage | null>(null);
  const [showSame, setShowSame] = useState(false);

  const [options, setOptions] = useState<DataExecOptions>(DEFAULT_OPTIONS);
  const [preview, setPreview] = useState<DataScriptPreview | null>(null);
  const [previewVersion, setPreviewVersion] = useState(0);
  const [running, setRunning] = useState(false);
  const [plan, setPlan] = useState<Record<DataSyncOp, number> | null>(null);
  const [done, setDone] = useState<Record<DataSyncOp, number> & { errors: number }>({ insert: 0, update: 0, delete: 0, errors: 0 });
  const [runErrors, setRunErrors] = useState<Extract<DataRunEvent, { type: "error" }>[]>([]);
  const [runResult, setRunResult] = useState<DataRunResult | null>(null);
  const [confirm, setConfirm] = useState<"delete" | "production" | null>(null);
  const [saving, setSaving] = useState(false);
  const task = useRef<string | null>(null);
  const errRef = useRef<Extract<DataRunEvent, { type: "error" }>[]>([]);
  /** 直接运行：表列表到齐后自动比较，只触发一次。 */
  const pendingDirect = useRef(false);
  const directStarted = useRef(false);
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;

  const [profile, setProfile] = useState<Profile<DataSyncConfig> | null>(null);
  const [profiles, setProfiles] = useState<Profile<DataSyncConfig>[]>([]);
  const [naming, setNaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);

  const srcConn = conns.find((c) => c.id === source.connId);
  const dstConn = conns.find((c) => c.id === target.connId);
  const endReady = (c: typeof dstConn, e: TransferEndpoint) => !!c && !!e.database && (!c.caps.schemas || !!e.schema);
  const srcReady = endReady(srcConn, source);
  const dstReady = endReady(dstConn, target);
  const kindMismatch = !!srcConn && !!dstConn && srcConn.kind !== dstConn.kind;
  const dstConns = useMemo(() => conns.filter((c) => !srcConn || c.kind === srcConn.kind || c.id === target.connId), [conns, srcConn, target.connId]);
  const dstTarget: ObjTarget | null = dstConn ? { conn: dstConn, database: target.database, schema: target.schema } : null;
  const busy = comparing || running || saving;

  // ---------------- 表的配对 ---------------- //

  const autoTarget = (name: string) => {
    if (!dstTables) return "";
    return dstTables.find((n) => n === name) ?? dstTables.find((n) => n.toLowerCase() === name.toLowerCase()) ?? "";
  };
  const pairOf = (name: string): PairOpt => {
    const p = pairs[name];
    const target = p ? p.target : autoTarget(name);
    return { target: dstTables?.includes(target) ? target : "", key: p?.key ?? [], exclude: p?.exclude ?? [] };
  };
  const patchPair = (name: string, patch: Partial<PairOpt>) => setPairs((m) => ({ ...m, [name]: { ...pairOf(name), ...patch } }));
  const selectedPairs: DataSyncPair[] = (srcTables ?? [])
    .filter((n) => checked.has(n))
    .map((n) => ({ source: n, ...pairOf(n) }))
    .filter((p) => p.target);
  const canCompare = srcReady && dstReady && !kindMismatch && selectedPairs.length > 0 && OPS.some((op) => compareOps[op]);

  const reloadProfiles = () => profileApi.list<DataSyncConfig>("dataSync").then(setProfiles).catch(toast.error);
  useEffect(() => {
    reloadProfiles();
  }, []);

  const loadTables = (e: TransferEndpoint, ready: boolean, set: (l: string[] | null) => void) => {
    set(null);
    if (!ready) return;
    let stale = false;
    (async () => {
      if (!(await db.open(e.connId))) return;
      const l = await dbApi.objects(e.connId, e.database, e.schema);
      if (!stale) set(l.filter((o) => o.kind === "table").map((o) => o.name));
    })().catch((err) => !stale && toast.error(err));
    return () => {
      stale = true;
    };
  };
  useEffect(() => loadTables(source, srcReady, setSrcTables), [source.connId, source.database, source.schema, srcReady]);
  useEffect(() => loadTables(target, dstReady, setDstTables), [target.connId, target.database, target.schema, dstReady]);

  const applyPairs = (src: string[], want: DataSyncPair[] | null) => {
    if (want) {
      setChecked(new Set(want.map((p) => p.source).filter((n) => src.includes(n))));
      setPairs(Object.fromEntries(want.map((p) => [p.source, { target: p.target, key: p.key, exclude: p.exclude }])));
    } else {
      setChecked(new Set(src.filter((n) => autoTarget(n))));
      setPairs({});
    }
  };
  useEffect(() => {
    if (!srcTables || !dstTables) return;
    applyPairs(srcTables, wanted.current);
    wanted.current = null;
    setFocusTable((f) => (srcTables.includes(f) ? f : (srcTables[0] ?? "")));
  }, [srcTables, dstTables]);

  useEffect(() => {
    setMeta(null);
    if (step !== 1 || !focusTable || !srcReady) return;
    let stale = false;
    dbApi
      .tableMeta(source.connId, source.database, source.schema, focusTable)
      .then((m) => !stale && setMeta(m))
      .catch((e) => !stale && toast.error(e));
    return () => {
      stale = true;
    };
  }, [step, focusTable, source.connId, source.database, source.schema]);

  const shownTables = useMemo(() => {
    const q = search.trim().toLowerCase();
    return (srcTables ?? []).filter((n) => !q || n.toLowerCase().includes(q));
  }, [srcTables, search]);

  // ---------------- 比较 ---------------- //

  const resultId = result?.id;
  useEffect(
    () => () => {
      if (resultId) dataSyncApi.close(resultId).catch(() => {});
    },
    [resultId],
  );

  /** 比较并更新结果；出错或停止时返回 null。 */
  const compareNow = async (tables: DataSyncPair[] = selectedPairs): Promise<DataCompareResult | null> => {
    if (!(await db.open(source.connId)) || !(await db.open(target.connId))) return null;
    const id = transferApi.newTask();
    task.current = id;
    setComparing(true);
    setProgress(null);
    setCompareTotal(tables.length);
    try {
      const r = await dataSyncApi.compare(id, { source, target, tables, ops: compareOps }, setProgress);
      if (r.cancelled) {
        dataSyncApi.close(r.id).catch(() => {});
        toast.info(t("transfer.cancelled"));
        return null;
      }
      setResult(r);
      setSels(r.tables.map(allSels));
      const first = r.tables.findIndex((s) => differs(s) || s.error);
      setFocusIdx(first >= 0 ? first : r.tables.length ? 0 : -1);
      setPage(0);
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
    if (!(await compareNow())) return;
    setRunResult(null);
    setRunErrors([]);
    setStep(2);
  };

  const tables = result?.tables ?? [];
  const focused = tables[focusIdx];
  const countOf = (s: DataTableSummary, op: DataSyncOp) => s[op];

  useEffect(() => {
    if (focused && countOf(focused, tab) === 0) {
      const next = OPS.find((op) => countOf(focused, op) > 0);
      if (next) setTab(next);
    }
    setPage(0);
  }, [focusIdx, resultId]);

  useEffect(() => {
    setRows(null);
    if (step !== 2 || !resultId || !focused || focused.state !== "done") return;
    let stale = false;
    dataSyncApi
      .rows(resultId, focusIdx, tab, page * PAGE, PAGE)
      .then((r) => !stale && setRows(r))
      .catch((e) => !stale && toast.error(e));
    return () => {
      stale = true;
    };
  }, [step, resultId, focusIdx, tab, page]);

  /** 勾选了要执行的行数。 */
  const pending = (i: number, op: DataSyncOp) => {
    const s = tables[i];
    const sel = sels[i]?.[op];
    if (!s || s.state !== "done" || !sel) return 0;
    return sel.pick ? sel.rows.size : countOf(s, op) - sel.rows.size;
  };
  const totals = useMemo(() => {
    const out: Record<DataSyncOp, number> = { insert: 0, update: 0, delete: 0 };
    tables.forEach((_, i) => OPS.forEach((op) => (out[op] += pending(i, op))));
    return out;
  }, [tables, sels]);
  const totalPending = totals.insert + totals.update + totals.delete;

  const patchSel = (i: number, op: DataSyncOp, f: (s: RowSel) => RowSel) => setSels((l) => l.map((s, j) => (j === i ? { ...s, [op]: f(s[op]) } : s)));
  /** 全选或取消全选一张表的一种差异。 */
  const setAll = (i: number, op: DataSyncOp, on: boolean) => patchSel(i, op, () => rowSel(on));
  const setRowsOn = (i: number, op: DataSyncOp, indexes: number[], on: boolean) =>
    patchSel(i, op, (s) => {
      const rows = new Set(s.rows);
      for (const x of indexes) {
        if (on === s.pick) rows.add(x);
        else rows.delete(x);
      }
      return { pick: s.pick, rows };
    });

  const execReq = (): DataExecReq => ({
    tables: tables
      .map((s, i) => ({ s, i }))
      .filter(({ s, i }) => s.state === "done" && OPS.some((op) => pending(i, op) > 0))
      .map(({ i }) => ({
        index: i,
        insert: pending(i, "insert") > 0,
        update: pending(i, "update") > 0,
        delete: pending(i, "delete") > 0,
        skipInsert: [...sels[i].insert.rows],
        skipUpdate: [...sels[i].update.rows],
        skipDelete: [...sels[i].delete.rows],
        pickInsert: sels[i].insert.pick,
        pickUpdate: sels[i].update.pick,
        pickDelete: sels[i].delete.pick,
      })),
    options,
  });

  // ---------------- 脚本和执行 ---------------- //

  useEffect(() => {
    if (step !== 3 || !resultId) return;
    let stale = false;
    dataSyncApi
      .script(resultId, execReq())
      .then((p) => {
        if (stale) return;
        setPreview(p);
        setPreviewVersion((v) => v + 1);
      })
      .catch((e) => !stale && toast.error(e));
    return () => {
      stale = true;
    };
  }, [step, resultId, options]);

  const saveScript = async () => {
    if (!resultId) return;
    try {
      const name = [dstConn?.name, dstConn?.caps.databases ? target.database : "", target.schema, "sync", fileStamp(Date.now())].filter(Boolean).join("-");
      const path = await dataSyncApi.pickScript(name);
      if (!path) return;
      setSaving(true);
      await dataSyncApi.saveScript(resultId, execReq(), path);
      toast.success(t("sync.scriptSaved", { file: fileName(path) }));
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const diffLog = (errs: Extract<DataRunEvent, { type: "error" }>[]) =>
    errs.map((e) => `${e.table} ${e.op}\n${e.sql}\n${errorMessage(e.error)}`).join("\n\n");

  const remember = (startedAt: number, status: RunStatus, rowsN: number, errors: number, elapsedMs: number, text: string, thrown: boolean) => {
    const name = profile?.name || t("dataSync.title");
    void runLogApi
      .add({
        startedAt,
        elapsedMs,
        kind: "dataSync",
        profileName: profile?.name ?? "",
        source: endpointText(source, conns),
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
    if (!resultId || !(await db.open(target.connId))) return;
    const id = transferApi.newTask();
    task.current = id;
    const startedAt = Date.now();
    setRunning(true);
    setPlan(null);
    setDone({ insert: 0, update: 0, delete: 0, errors: 0 });
    errRef.current = [];
    setRunErrors([]);
    setRunResult(null);
    try {
      const r = await dataSyncApi.run(id, resultId, execReq(), (e) => {
        if (e.type === "plan") setPlan({ insert: e.insert, update: e.update, delete: e.delete });
        else if (e.type === "progress") setDone({ insert: e.insert, update: e.update, delete: e.delete, errors: e.errors });
        else
          setRunErrors((l) => {
            const next = [...l, e];
            errRef.current = next;
            return next;
          });
      });
      setRunResult(r);
      setDone({ insert: r.insert, update: r.update, delete: r.delete, errors: r.errors });
      remember(
        startedAt,
        r.cancelled ? "stopped" : r.errors > 0 || r.rolledBack ? "failed" : "success",
        r.insert + r.update + r.delete,
        r.errors,
        r.elapsedMs,
        diffLog(errRef.current),
        false,
      );
      if (dstTarget) onDone(dstTarget);
    } catch (e) {
      toast.error(e);
      remember(startedAt, "failed", 0, 1, Date.now() - startedAt, diffLog(errRef.current) || errorMessage(e), true);
    } finally {
      task.current = null;
      setRunning(false);
    }
  };

  const startRun = () => (totals.delete ? setConfirm("delete") : dstConn?.production ? setConfirm("production") : run());

  // ---------------- 配置 ---------------- //

  const buildConfig = (): DataSyncConfig => ({ source, target, tables: selectedPairs, options, ops: compareOps });

  const loadProfile = (p: Profile<DataSyncConfig>, quiet = false) => {
    const c = p.config;
    const src = keepConn(c.source, conns);
    const dst = keepConn(c.target, conns);
    const same = (a: TransferEndpoint, b: TransferEndpoint) => a.connId === b.connId && a.database === b.database && a.schema === b.schema;
    if (same(src, source) && same(dst, target) && srcTables && dstTables) applyPairs(srcTables, c.tables);
    else wanted.current = c.tables;
    setSource(src);
    setTarget(dst);
    setOptions({ ...DEFAULT_OPTIONS, ...c.options });
    setCompareOps({ ...allOps(), ...c.ops });
    setProfile(p);
    setResult(null);
    setRunResult(null);
    setRunErrors([]);
    setStep(0);
    const missing = src !== c.source || dst !== c.target;
    if (missing) toast.error(t("profile.connMissing"));
    else if (!quiet) toast.success(t("profile.loaded", { name: p.name }));
    pendingDirect.current = direct && quiet && !missing;
  };
  useEffect(() => {
    if (initialProfile) loadProfile(initialProfile, true);
  }, []);
  useEffect(() => {
    if (!pendingDirect.current || directStarted.current) return;
    if (!srcReady || !dstReady || kindMismatch) {
      if (profile) {
        directStarted.current = true;
        pendingDirect.current = false;
      }
      return;
    }
    if (!srcTables || !dstTables) return;
    directStarted.current = true;
    pendingDirect.current = false;
    const tables = (profile?.config.tables ?? []).filter((p) => srcTables.includes(p.source) && dstTables.includes(p.target));
    if (!tables.length) {
      setStep(1);
      return;
    }
    void (async () => {
      const r = await compareNow(tables);
      if (r) setStep(3);
    })();
  }, [srcReady, dstReady, kindMismatch, srcTables, dstTables, profile]);

  const saveProfile = async (name: string, id: string) => {
    setNaming(null);
    try {
      const p = await profileApi.save<DataSyncConfig>({ id, name, kind: "dataSync", updatedAt: 0, config: buildConfig() });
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

  // ---------------- 界面 ---------------- //

  /** 左右对换源和目标。已经勾选的表配对跟着对调，比较键和排除列保持不变。 */
  const swapEndpoints = () => {
    if (srcTables && dstTables) {
      const next: DataSyncPair[] = [];
      for (const name of srcTables) {
        if (!checked.has(name)) continue;
        const p = pairOf(name);
        if (!p.target) continue;
        next.push({ source: p.target, target: name, key: p.key, exclude: p.exclude });
      }
      wanted.current = next;
    }
    const prevSrc = source;
    const prevDst = target;
    setSource(prevDst);
    setTarget(prevSrc);
  };

  const progressText =
    progress &&
    t("dataSync.comparing", {
      table: progress.source,
      n: progress.index + 1,
      total: compareTotal,
      rows: progress.total ? `${formatNumber(progress.rows)}/${formatNumber(progress.total)}` : formatNumber(progress.rows),
    });

  let body: ReactNode;
  if (step === 0) {
    body = (
      <div className="flex flex-col gap-5">
        <div className="grid grid-cols-[1fr_auto_1fr] gap-4">
          <section className="flex flex-col gap-3">
            <div className="flex h-[30px] items-center text-sm font-medium">{t("transfer.source")}</div>
            <EndPicker value={source} conns={conns} peer={target} onChange={(p) => setSource((s) => ({ ...s, ...p }))} />
          </section>
          <IconButton label={t("sync.swapEnds")} size="md" className="mt-8" onClick={swapEndpoints}>
            <ArrowLeftRight size={16} />
          </IconButton>
          <section className="flex flex-col gap-3">
            <div className="flex h-[30px] items-center text-sm font-medium">{t("transfer.target")}</div>
            <EndPicker value={target} conns={dstConns} peer={source} follow onChange={(p) => setTarget((s) => ({ ...s, ...p }))} />
          </section>
        </div>
        {kindMismatch && <div className="text-xs text-red-600 dark:text-red-400">{t("err.dataSyncKindMismatch")}</div>}
        <div className="text-xs text-muted">{t("dataSync.endsHint")}</div>
        {dstTarget && <ProductionWarning target={dstTarget} />}
      </div>
    );
  } else if (step === 1) {
    const pair = focusTable ? pairOf(focusTable) : null;
    const autoKey = meta?.key ?? [];
    const keyCols = pair?.key.length ? pair.key : autoKey;
    const allIds = shownTables;
    const on = allIds.filter((n) => checked.has(n)).length;
    const checkShown = (v: boolean) =>
      setChecked((c) => {
        const next = new Set(c);
        for (const n of allIds) {
          if (v) next.add(n);
          else next.delete(n);
        }
        return next;
      });
    body = (
      <div className="grid h-[28rem] grid-cols-[22rem_1fr] gap-4">
        <div className="flex min-h-0 flex-col gap-2">
          <Input value={search} placeholder={t("transfer.searchObjects")} onChange={(e) => setSearch(e.target.value)} />
          <div className="flex items-center gap-2 px-1 text-xs text-muted">
            <input
              type="checkbox"
              className={checkbox}
              disabled={!allIds.length}
              checked={!!allIds.length && on === allIds.length}
              ref={(el) => {
                if (el) el.indeterminate = on > 0 && on < allIds.length;
              }}
              onChange={() => checkShown(on < allIds.length)}
            />
            <span className="flex-1">{t("dataSync.tablesPicked", { n: selectedPairs.length, total: srcTables?.length ?? 0 })}</span>
          </div>
          <div
            className="min-h-0 flex-1 overflow-y-auto rounded-lg border border-line py-1"
            onContextMenu={(e) => {
              if (!allIds.length) return;
              e.preventDefault();
              setTableMenu({ x: e.clientX, y: e.clientY });
            }}
          >
            {!srcTables || !dstTables ? (
              <div className="flex items-center gap-1.5 px-3 py-2 text-xs text-muted">
                <Loader2 size={12} className="animate-spin" />
                {t("common.loading")}
              </div>
            ) : (
              shownTables.map((n) => {
                const p = pairOf(n);
                return (
                  <div
                    key={n}
                    className={cx("flex h-7 cursor-pointer items-center gap-2 px-2 text-[13px] hover:bg-subtle", focusTable === n && "bg-accent/10")}
                    onClick={() => setFocusTable(n)}
                  >
                    <input
                      type="checkbox"
                      className={checkbox}
                      checked={checked.has(n)}
                      onClick={(e) => e.stopPropagation()}
                      onChange={() =>
                        setChecked((c) => {
                          const next = new Set(c);
                          if (!next.delete(n)) next.add(n);
                          return next;
                        })
                      }
                    />
                    <span className="min-w-0 flex-1 truncate font-mono text-xs">{n}</span>
                    {p.key.length > 0 && <KeyRound size={11} className="shrink-0 text-amber-500" />}
                    <span className={cx("max-w-[8rem] truncate text-[11px]", p.target ? "text-muted" : "text-amber-600 dark:text-amber-400")}>
                      {p.target ? (p.target === n ? "" : `→ ${p.target}`) : t("dataSync.unpaired")}
                    </span>
                  </div>
                );
              })
            )}
          </div>
          <div className="flex items-center gap-3 px-1 text-xs">
            <span className="text-muted">{t("dataSync.compareOps")}</span>
            {OPS.map((op) => (
              <label key={op} className="flex cursor-pointer items-center gap-1.5">
                <input type="checkbox" className={checkbox} checked={compareOps[op]} onChange={() => setCompareOps((o) => ({ ...o, [op]: !o[op] }))} />
                {t(`dataSync.op.${op}`)}
              </label>
            ))}
          </div>
          {!OPS.some((op) => compareOps[op]) ? (
            <div className="px-1 text-xs text-amber-600 dark:text-amber-400">{t("dataSync.opsNone")}</div>
          ) : (
            !compareOps.update && <div className="px-1 text-xs text-muted">{t("dataSync.opsNoUpdate")}</div>
          )}
          <ContextMenu
            at={tableMenu}
            onClose={() => setTableMenu(null)}
            items={[
              { label: t("common.selectAll"), disabled: on === allIds.length, onClick: () => checkShown(true) },
              { label: t("common.selectNone"), disabled: on === 0, onClick: () => checkShown(false) },
            ]}
          />
        </div>
        <div className="flex min-h-0 flex-col gap-3">
          {!focusTable || !pair ? (
            <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">{t("dataSync.pickTable")}</div>
          ) : (
            <>
              <Field label={t("transfer.targetTable")}>
                <Select
                  value={pair.target}
                  onChange={(v) => patchPair(focusTable, { target: v })}
                  options={[{ value: "", label: t("dataSync.unpaired") }, ...(dstTables ?? []).map((n) => ({ value: n, label: n }))]}
                />
              </Field>
              <div className="text-xs text-muted">
                {pair.key.length
                  ? t("dataSync.keyCustom", { cols: pair.key.join(", ") })
                  : autoKey.length
                    ? t("dataSync.keyAuto", { cols: autoKey.join(", ") })
                    : meta
                      ? t("dataSync.keyNone")
                      : ""}
              </div>
              <div className="min-h-0 flex-1 overflow-y-auto rounded-lg border border-line">
                <table className="w-full text-[13px]">
                  <thead className="sticky top-0 bg-subtle text-xs text-muted">
                    <tr>
                      <th className="px-2.5 py-1.5 text-left font-medium">{t("dataSync.column")}</th>
                      <th className="px-2.5 py-1.5 text-left font-medium">{t("transfer.type")}</th>
                      <th className="w-20 px-2.5 py-1.5 text-center font-medium">{t("dataSync.keyCol")}</th>
                      <th className="w-20 px-2.5 py-1.5 text-center font-medium">{t("dataSync.compareCol")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {!meta ? (
                      <tr>
                        <td colSpan={4} className="px-2.5 py-2 text-xs text-muted">
                          {t("common.loading")}
                        </td>
                      </tr>
                    ) : (
                      meta.columns.map((c) => {
                        const isKey = keyCols.includes(c.name);
                        const excluded = pair.exclude.includes(c.name);
                        return (
                          <tr key={c.name} className="border-t border-line">
                            <td className="px-2.5 py-1 font-mono text-xs">{c.name}</td>
                            <td className="px-2.5 py-1 text-xs text-muted">{c.typeName}</td>
                            <td className="px-2.5 py-1 text-center">
                              <input
                                type="checkbox"
                                className={checkbox}
                                checked={isKey}
                                onChange={() => {
                                  const next = isKey ? keyCols.filter((k) => k !== c.name) : [...keyCols, c.name];
                                  const auto = next.length === autoKey.length && next.every((k) => autoKey.includes(k));
                                  patchPair(focusTable, { key: auto ? [] : next, exclude: pair.exclude.filter((x) => x !== c.name) });
                                }}
                              />
                            </td>
                            <td className="px-2.5 py-1 text-center">
                              <input
                                type="checkbox"
                                className={checkbox}
                                checked={isKey || !excluded}
                                disabled={isKey || c.generated}
                                onChange={() =>
                                  patchPair(focusTable, { exclude: excluded ? pair.exclude.filter((x) => x !== c.name) : [...pair.exclude, c.name] })
                                }
                              />
                            </td>
                          </tr>
                        );
                      })
                    )}
                  </tbody>
                </table>
              </div>
              <div className="text-xs text-muted">{t("dataSync.keyHint")}</div>
            </>
          )}
        </div>
      </div>
    );
  } else if (step === 2) {
    const compared = result?.ops ?? allOps();
    const partial = OPS.some((op) => !compared[op]);
    // 只比较了一部分差异时列出全部表，没有差异的表也能看到哪几种没有比较。
    const visible = tables.map((s, i) => ({ s, i })).filter(({ s }) => partial || showSame || differs(s) || s.error);
    const sum = (k: "same" | DataSyncOp) => tables.reduce((n, s) => n + s[k], 0);
    const shownOps = OPS.filter((op) => compared[op]);
    const sameKey = compared.update ? "same" : "both";
    const sumText = (k: DataSyncOp | typeof sameKey) => {
      if (k !== "same" && k !== "both" && !compared[k]) return t(`dataSync.sum.${k}Skipped`);
      const n = sum(k === "both" ? "same" : k);
      return t(`dataSync.sum.${k}`, { count: n, n: formatNumber(n) });
    };
    const failed = tables.filter((s) => s.error).length;
    const conflicts = tables.reduce((n, s) => n + s.conflicts, 0);
    const keyText = (s: DataTableSummary) => s.columns.slice(0, s.key).join(", ");
    const pageRows = rows?.rows ?? [];
    const tabSel = sels[focusIdx]?.[tab];
    const pageOn = pageRows.filter((r) => rowOn(tabSel, r.index)).length;
    const tabPending = focused ? pending(focusIdx, tab) : 0;
    body = (
      <div className="flex flex-col gap-3">
        <div className="flex items-center gap-3 text-xs">
          <span className="flex-1 text-muted">
            {t("dataSync.summary", {
              insert: sumText("insert"),
              update: sumText("update"),
              delete: sumText("delete"),
              same: sumText(sameKey),
              time: formatDuration(result?.elapsedMs ?? 0),
            })}
            {failed > 0 && <span className="ml-2 text-red-600 dark:text-red-400">{t("dataSync.failedTables", { n: failed })}</span>}
          </span>
          {!partial && (
            <label className="flex cursor-pointer items-center gap-1.5">
              <input type="checkbox" className={checkbox} checked={showSame} onChange={() => setShowSame((v) => !v)} />
              {t("dataSync.showSame")}
            </label>
          )}
        </div>
        {conflicts > 0 && (
          <div className="flex items-start gap-1.5 text-xs text-amber-600 dark:text-amber-400">
            <TriangleAlert size={13} className="mt-px shrink-0" />
            {t("dataSync.conflictWarning", { n: formatNumber(conflicts) })}
          </div>
        )}
        <div className="max-h-44 overflow-y-auto rounded-lg border border-line">
          <table className="w-full text-[13px]">
            <thead className="sticky top-0 z-10 bg-subtle text-xs text-muted">
              <tr>
                <th className="px-2.5 py-1.5 text-left font-medium">{t("transfer.sourceTable")}</th>
                <th className="px-2.5 py-1.5 text-left font-medium">{t("dataSync.key")}</th>
                {OPS.map((op) => (
                  <th key={op} className={cx("w-24 px-2.5 py-1.5 text-right font-medium", compared[op] && OP_COLOR[op])}>
                    {t(`dataSync.op.${op}`)}
                  </th>
                ))}
                <th className="w-24 px-2.5 py-1.5 text-right font-medium">{t(compared.update ? "dataSync.same" : "dataSync.both")}</th>
              </tr>
            </thead>
            <tbody>
              {!visible.length && (
                <tr>
                  <td colSpan={6} className="px-2.5 py-2 text-xs text-muted">
                    {t("dataSync.allSame")}
                  </td>
                </tr>
              )}
              {visible.map(({ s, i }) => (
                <tr key={i} className={cx("cursor-pointer border-t border-line hover:bg-subtle", focusIdx === i && "bg-accent/10")} onClick={() => setFocusIdx(i)}>
                  <td className="max-w-[16rem] truncate px-2.5 py-1 font-mono text-xs">
                    <span className="inline-flex items-center gap-1.5">
                      {s.error && <CircleX size={12} className="shrink-0 text-red-600 dark:text-red-400" />}
                      {s.source}
                      {s.target !== s.source && <span className="text-muted">→ {s.target}</span>}
                    </span>
                  </td>
                  <td className="max-w-[10rem] truncate px-2.5 py-1 font-mono text-xs text-muted">{keyText(s)}</td>
                  {OPS.map((op) => (
                    <td key={op} className="px-2.5 py-1 text-right tabular-nums">
                      {!compared[op] ? (
                        <span className="text-xs text-muted">{s.error ? "" : t("dataSync.notCompared")}</span>
                      ) : s[op] > 0 ? (
                        <label className="inline-flex cursor-pointer items-center gap-1.5" onClick={(e) => e.stopPropagation()}>
                          <input
                            type="checkbox"
                            className={checkbox}
                            checked={pending(i, op) > 0}
                            ref={(el) => {
                              if (el) el.indeterminate = pending(i, op) > 0 && pending(i, op) < s[op];
                            }}
                            onChange={() => setAll(i, op, pending(i, op) < s[op])}
                          />
                          <span className={pending(i, op) > 0 ? OP_COLOR[op] : "text-muted"}>{formatNumber(pending(i, op) || s[op])}</span>
                          {op === "update" && s.conflicts > 0 && <TriangleAlert size={11} className="text-amber-500" />}
                        </label>
                      ) : (
                        <span className="text-muted">{s.error ? "" : 0}</span>
                      )}
                    </td>
                  ))}
                  <td className="px-2.5 py-1 text-right text-muted tabular-nums">{s.error ? "" : formatNumber(s.same)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {focused?.error ? (
          <div className="flex items-start gap-1.5 rounded-lg border border-line px-3 py-2 text-xs text-red-600 dark:text-red-400">
            <CircleX size={12} className="mt-0.5 shrink-0" />
            <span className="select-text">{tm(focused.error)}</span>
          </div>
        ) : focused && differs(focused) ? (
          <div className="flex flex-col gap-2">
            <div className="flex items-center gap-3">
              <Segmented
                value={tab}
                onChange={(v) => {
                  setTab(v);
                  setPage(0);
                }}
                options={shownOps.map((op) => ({ value: op, label: `${t(`dataSync.op.${op}`)} ${formatNumber(focused[op])}` }))}
              />
              <span className="flex-1 truncate font-mono text-xs text-muted">{focused.target}</span>
              {rows && rows.total > PAGE && (
                <span className="flex items-center gap-1 text-xs text-muted">
                  {t("dataSync.pageRange", {
                    from: formatNumber(page * PAGE + 1),
                    to: formatNumber(Math.min(rows.total, (page + 1) * PAGE)),
                    total: formatNumber(rows.total),
                  })}
                  <IconButton label={t("transfer.back")} disabled={page === 0} onClick={() => setPage(page - 1)}>
                    <ChevronLeft size={14} />
                  </IconButton>
                  <IconButton label={t("transfer.next")} disabled={(page + 1) * PAGE >= rows.total} onClick={() => setPage(page + 1)}>
                    <ChevronRight size={14} />
                  </IconButton>
                </span>
              )}
            </div>
            <div
              className="h-64 overflow-auto rounded-lg border border-line"
              onContextMenu={(e) => {
                if (!focused[tab]) return;
                e.preventDefault();
                setRowMenu({ x: e.clientX, y: e.clientY });
              }}
            >
              {focused[tab] === 0 ? (
                <div className="px-3 py-2 text-xs text-muted">{t("dataSync.noRows")}</div>
              ) : (
                <table className="text-[13px]">
                  <thead className="sticky top-0 z-10 bg-subtle text-xs text-muted">
                    <tr>
                      <th className="w-8 px-2 py-1.5">
                        <input
                          type="checkbox"
                          className={checkbox}
                          disabled={!pageRows.length}
                          checked={!!pageRows.length && pageOn === pageRows.length}
                          ref={(el) => {
                            if (el) el.indeterminate = pageOn > 0 && pageOn < pageRows.length;
                          }}
                          onChange={() =>
                            setRowsOn(
                              focusIdx,
                              tab,
                              pageRows.map((r) => r.index),
                              pageOn < pageRows.length,
                            )
                          }
                        />
                      </th>
                      {tab === "update" && <th className="border-l border-line px-2 py-1.5" />}
                      {focused.columns.map((c, ci) => (
                        <th key={c} className="border-l border-line px-2 py-1.5 text-left font-medium whitespace-nowrap">
                          <span className="inline-flex items-center gap-1 font-mono">
                            {ci < focused.key && <KeyRound size={10} className="text-amber-500" />}
                            {c}
                          </span>
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {pageRows.map((r) => {
                      const on = rowOn(tabSel, r.index);
                      const box = (
                        <td rowSpan={tab === "update" ? 2 : 1} className="px-2 py-1 text-center align-top">
                          <span className="inline-flex items-center gap-1">
                            <input type="checkbox" className={checkbox} checked={on} onChange={() => setRowsOn(focusIdx, tab, [r.index], !on)} />
                            {r.conflict && (
                              <span title={t("dataSync.conflictHint")}>
                                <TriangleAlert size={11} className="text-amber-500" />
                              </span>
                            )}
                          </span>
                        </td>
                      );
                      if (tab !== "update") {
                        const values = tab === "insert" ? r.source : r.target;
                        return (
                          <tr key={r.index} className={cx("border-t border-line", !on && "opacity-50")}>
                            {box}
                            {focused.columns.map((c, ci) => (
                              <ValueCell key={c} v={values[ci]} />
                            ))}
                          </tr>
                        );
                      }
                      return [
                        <tr key={`${r.index}s`} className={cx("border-t border-line", !on && "opacity-50")}>
                          {box}
                          <td className="border-l border-line px-2 py-1 text-[11px] whitespace-nowrap text-muted">{t("sync.side.source")}</td>
                          {focused.columns.map((c, ci) => (
                            <ValueCell key={c} v={r.source[ci]} changed={r.changed.includes(ci)} side="source" />
                          ))}
                        </tr>,
                        <tr key={`${r.index}t`} className={cx(!on && "opacity-50")}>
                          <td className="border-l border-line px-2 py-1 text-[11px] whitespace-nowrap text-muted">{t("sync.side.target")}</td>
                          {focused.columns.map((c, ci) => (
                            <ValueCell key={c} v={r.target[ci]} changed={r.changed.includes(ci)} side="target" />
                          ))}
                        </tr>,
                      ];
                    })}
                  </tbody>
                </table>
              )}
            </div>
          </div>
        ) : (
          <div className="flex h-20 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">
            {focused ? t(partial ? "dataSync.tableSamePartial" : "dataSync.tableSame") : t("dataSync.pickResult")}
          </div>
        )}
        <ContextMenu
          at={rowMenu}
          onClose={() => setRowMenu(null)}
          items={[
            { label: t("common.selectAll"), disabled: !focused || tabPending === focused[tab], onClick: () => setAll(focusIdx, tab, true) },
            { label: t("common.selectNone"), disabled: !tabPending, onClick: () => setAll(focusIdx, tab, false) },
          ]}
        />
      </div>
    );
  } else {
    const planned = plan ? plan.insert + plan.update + plan.delete : 0;
    const finished = done.insert + done.update + done.delete;
    body = (
      <div className="flex flex-col gap-3">
        <div className="text-xs text-muted">
          {t("dataSync.planSummary", { insert: formatNumber(totals.insert), update: formatNumber(totals.update), delete: formatNumber(totals.delete) })}
        </div>
        <div className="grid grid-cols-3 gap-x-6">
          <SwitchRow
            title={t("dataSync.transaction")}
            desc={t("dataSync.transactionDesc")}
            checked={options.transaction}
            disabled={busy}
            onChange={(v) => setOptions((o) => ({ ...o, transaction: v }))}
          />
          <SwitchRow
            title={t("transfer.continueOnError")}
            desc={t("dataSync.continueOnErrorDesc")}
            checked={options.continueOnError}
            disabled={busy}
            onChange={(v) => setOptions((o) => ({ ...o, continueOnError: v }))}
          />
          <SwitchRow
            title={t("transfer.disableFkChecks")}
            desc={t("transfer.disableFkChecksDesc")}
            checked={options.disableFkChecks}
            disabled={busy}
            onChange={(v) => setOptions((o) => ({ ...o, disableFkChecks: v }))}
          />
        </div>
        <div className="flex items-center gap-2 text-xs text-muted">
          <FileCode size={13} />
          <span className="flex-1">{preview?.truncated ? t("dataSync.previewTruncated") : t("dataSync.previewHint")}</span>
        </div>
        <div className="relative h-56 overflow-hidden rounded-lg border border-line">
          <SqlEditor
            key={previewVersion}
            kind={result?.kind ?? dstConn?.kind ?? "mysql"}
            initial={preview?.sql ?? ""}
            tables={{}}
            readOnly
            fontSize={settings?.editor.fontSize ?? 13}
            fontFamily={settings?.editor.fontFamily}
            onChange={() => {}}
            onRun={() => {}}
            onRunAll={() => {}}
          />
        </div>
        {dstConn?.readOnly && <div className="text-xs text-amber-600 dark:text-amber-400">{t("sync.readOnly")}</div>}
        {dstTarget && <ProductionWarning target={dstTarget} />}
        {(running || runResult) && (
          <div className="flex flex-col gap-2">
            {running && <ProgressBar value={planned ? finished / planned : null} />}
            <div className="text-xs text-muted">
              {runResult
                ? runResult.cancelled
                  ? t(runResult.rolledBack ? "dataSync.cancelledRolledBack" : "transfer.cancelled")
                  : runResult.rolledBack
                    ? t("dataSync.rolledBack", { errors: formatNumber(runResult.errors) })
                    : t("dataSync.runDone", {
                        insert: formatNumber(runResult.insert),
                        update: formatNumber(runResult.update),
                        delete: formatNumber(runResult.delete),
                        errors: formatNumber(runResult.errors),
                        time: formatDuration(runResult.elapsedMs),
                      })
                : t("dataSync.runProgress", { done: formatNumber(finished), total: formatNumber(planned), errors: formatNumber(done.errors) })}
            </div>
            {runErrors.length > 0 && (
              <div className="max-h-36 overflow-auto rounded-lg border border-line py-1 text-xs">
                {runErrors.map((e, i) => (
                  <div key={i} className="flex w-max min-w-full gap-2 px-3 py-0.5">
                    <CircleX size={12} className="mt-0.5 shrink-0 text-red-600 dark:text-red-400" />
                    <span className="w-28 shrink-0 truncate font-mono text-muted">{e.table}</span>
                    <span className={cx("w-10 shrink-0", OP_COLOR[e.op])}>{t(`dataSync.op.${e.op}`)}</span>
                    <div className="select-text">
                      <pre className="font-mono text-[11px] whitespace-nowrap">{e.sql}</pre>
                      <div className="whitespace-nowrap text-red-600 dark:text-red-400">{errorMessage(e.error)}</div>
                    </div>
                  </div>
                ))}
                {done.errors > MAX_ERRORS && <div className="px-3 py-0.5 text-muted">{t("dataSync.moreErrors", { n: formatNumber(done.errors - MAX_ERRORS) })}</div>}
              </div>
            )}
          </div>
        )}
      </div>
    );
  }

  const title = profile ? `${t("dataSync.title")} · ${profile.name}` : t("dataSync.title");
  const steps = [t("transfer.stepEnds"), t("dataSync.stepTables"), t("sync.stepCompare"), t("dataSync.stepRun")];
  const planned = plan ? plan.insert + plan.update + plan.delete : 0;
  useRunSlot({
    id: sessionId,
    kind: "dataSync",
    title,
    hidden,
    progress: running ? roundProgress(planned ? (done.insert + done.update + done.delete) / planned : 0) : null,
    restore: onRestore ?? (() => {}),
  });
  // 表还没读出来时选中的是空的，这时保存会丢掉配置里原来的选择。
  const canSave = srcReady && dstReady && !!srcTables && !!dstTables;

  return (
    <Dialog
      open={!hidden}
      onClose={busy ? undefined : onClose}
      title={title}
      width="max-w-6xl"
      divided
      footer={
        busy ? (
          <>
            <span className="flex min-w-0 flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="shrink-0 animate-spin" />
              <span className="truncate">{running ? t("dataSync.running") : saving ? t("dataSync.saving") : (progressText ?? t("common.loading"))}</span>
            </span>
            {running && onMinimize && (
              <Button icon={<Minus size={14} />} onClick={onMinimize}>
                {t("run.background")}
              </Button>
            )}
            {!saving && (
              <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
                {t("query.stop")}
              </Button>
            )}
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
                    disabled: !canSave,
                    onClick: () => (profile ? saveProfile(profile.name, profile.id) : setNaming("")),
                  },
                  { label: t("profile.saveAs"), icon: <Save size={14} />, disabled: !canSave, onClick: () => setNaming(profile?.name ?? "") },
                  { label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, disabled: !profile, onClick: () => setDeleting(true) },
                ]}
              />
            </div>
            {runResult ? (
              <>
                <Button icon={<RefreshCw size={14} />} disabled={!canCompare} onClick={compare}>
                  {t("sync.recompare")}
                </Button>
                <Button icon={<Save size={14} />} disabled={!totalPending} onClick={saveScript}>
                  {t("sync.saveScript")}
                </Button>
                <Button variant="primary" icon={<CircleCheck size={14} />} onClick={onClose}>
                  {t("common.done")}
                </Button>
              </>
            ) : (
              <Button onClick={onClose}>{t("common.cancel")}</Button>
            )}
            {!runResult && step > 0 && (
              <Button icon={<ArrowLeft size={14} />} onClick={() => setStep(step - 1)}>
                {t("transfer.back")}
              </Button>
            )}
            {step === 0 && (
              <Button variant="primary" disabled={!srcReady || !dstReady || kindMismatch} onClick={() => setStep(1)}>
                {t("transfer.next")}
                <ArrowRight size={14} />
              </Button>
            )}
            {step === 1 && (
              <Button variant="primary" icon={<DatabaseZap size={14} />} disabled={!canCompare} onClick={compare}>
                {t("sync.compare")}
              </Button>
            )}
            {step === 2 && (
              <>
                <Button icon={<RefreshCw size={14} />} disabled={!canCompare} onClick={compare}>
                  {t("sync.recompare")}
                </Button>
                <Button variant="primary" disabled={!totalPending} onClick={() => setStep(3)}>
                  {t("transfer.next")}
                  <ArrowRight size={14} />
                </Button>
              </>
            )}
            {!runResult && step === 3 && (
              <>
                <Button icon={<Save size={14} />} disabled={!totalPending} onClick={saveScript}>
                  {t("sync.saveScript")}
                </Button>
                <Button
                  variant={dstConn?.production || totals.delete ? "danger" : "primary"}
                  icon={<Play size={14} />}
                  disabled={!totalPending || !!dstConn?.readOnly}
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
      <Steps
        steps={steps}
        step={step}
        source={{ label: endpointText(source, conns), kind: srcConn?.kind }}
        target={{ label: endpointText(target, conns), kind: dstConn?.kind }}
      />
      {body}
      <Confirm
        open={confirm === "delete"}
        title={t("sync.confirmTitle")}
        message={t("dataSync.confirmDelete", { n: formatNumber(totals.delete) })}
        danger
        onConfirm={() => (dstConn?.production ? setConfirm("production") : run())}
        onClose={() => setConfirm((c) => (c === "delete" ? null : c))}
      />
      <Confirm
        open={confirm === "production"}
        title={t("conn.productionConfirmTitle")}
        message={t("dataSync.productionRun", { name: dstConn?.name ?? "" })}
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
