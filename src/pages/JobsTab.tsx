import { CalendarClock, CalendarPlus, Check, CircleAlert, CircleCheck, CirclePause, Clock, Eye, EyeOff, Loader2, Lock, OctagonX, Pause, Play, Plus, RefreshCw, Search, Square, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import ConnFlags from "../components/ConnFlags";
import SqlEditor, { SqlViewer } from "../components/SqlEditor";
import { Button, ComboInput, Confirm, cx, Dialog, Empty, Field, IconButton, Input, Segmented, Select, SwitchRow, Tag, TextArea } from "../components/ui";
import { errorMessage, jobApi } from "../lib/api";
import { useDb } from "../lib/db";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isHotkey, useKeymap } from "../lib/keys";
import { useSettings, useToast } from "../lib/store";
import type { ConnView, JobArg, JobDef, JobInfo, JobItem, JobOp, JobRun, JobStatus } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import { AgentGeneral, AgentSchedules, AgentSteps, newAgent } from "./AgentJob";

type Page = "general" | "steps" | "schedule" | "options" | "runs" | "sql";
/** 执行时间的来源：作业自己的时间、命名的计划，或由事件触发。 */
type Timing = "own" | "named" | "event";
type Pick = { owner: string; name: string } | "new";

/** 后端的“作业不存在”：执行完自动删除的作业会走到这里。 */
const JOB_NOT_FOUND = 600010;
const isMissing = (e: unknown) => (e as { code?: number } | null)?.code === JOB_NOT_FOUND;

/** 用编辑器写的类型，其余的是一个名称或路径。 */
const CODE_TYPES = ["PLSQL_BLOCK", "SQL_SCRIPT"];
const SCRIPT_TYPES = ["EXTERNAL_SCRIPT", "BACKUP_SCRIPT"];
/** 没有参数的类型。 */
const NO_ARGS = ["PLSQL_BLOCK", "CHAIN"];
/** 在操作系统或 SQL*Plus 里运行，可以指定凭据。 */
const CREDENTIAL_TYPES = ["EXECUTABLE", "EXTERNAL_SCRIPT", "SQL_SCRIPT", "BACKUP_SCRIPT"];

const NEW_ACTION = "BEGIN\n  NULL;\nEND;";

const REPEATS: { label: MessageKey; value: string }[] = [
  { label: "jobs.repeat.once", value: "" },
  { label: "jobs.repeat.minutely", value: "FREQ=MINUTELY;BYSECOND=0" },
  { label: "jobs.repeat.hourly", value: "FREQ=HOURLY;BYMINUTE=0;BYSECOND=0" },
  { label: "jobs.repeat.daily", value: "FREQ=DAILY;BYHOUR=2;BYMINUTE=0;BYSECOND=0" },
  { label: "jobs.repeat.weekly", value: "FREQ=WEEKLY;BYDAY=MON;BYHOUR=2;BYMINUTE=0;BYSECOND=0" },
  { label: "jobs.repeat.monthly", value: "FREQ=MONTHLY;BYMONTHDAY=1;BYHOUR=2;BYMINUTE=0;BYSECOND=0" },
];

const STATES: Record<string, MessageKey> = {
  SCHEDULED: "jobs.state.scheduled",
  IDLE: "jobs.state.idle",
  RUNNING: "jobs.state.running",
  DISABLED: "jobs.state.disabled",
  COMPLETED: "jobs.state.completed",
  SUCCEEDED: "jobs.state.succeeded",
  FAILED: "jobs.state.failed",
  BROKEN: "jobs.state.broken",
  STOPPED: "jobs.state.stopped",
  "RETRY SCHEDULED": "jobs.state.retry",
  RETRY: "jobs.state.retry",
};

const newJob = (info: JobInfo): JobDef => ({
  owner: info.user,
  name: "",
  enabled: true,
  comments: "",
  jobType: "PLSQL_BLOCK",
  action: NEW_ACTION,
  program: "",
  args: [],
  schedule: "",
  start: "",
  repeat: "FREQ=DAILY;BYHOUR=2;BYMINUTE=0;BYSECOND=0",
  end: "",
  eventCondition: "",
  eventQueue: "",
  jobClass: "SYS.DEFAULT_JOB_CLASS",
  autoDrop: false,
  restartable: false,
  priority: 3,
  maxRuns: 0,
  maxFailures: 0,
  maxDuration: 0,
  logging: "RUNS",
  credential: "",
});

const timingOf = (d: JobDef): Timing => (d.schedule ? "named" : d.eventQueue ? "event" : "own");

/** 本机现在的时间，写成作业用的格式。 */
function nowText() {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  const off = -d.getTimezoneOffset();
  const zone = `${off < 0 ? "-" : "+"}${p(Math.trunc(Math.abs(off) / 60))}:${p(Math.abs(off) % 60)}`;
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())} ${zone}`;
}

/** `+000 00:00:01.230000` 去掉为零的天数和末尾的零。 */
function intervalText(s: string) {
  const m = /^([+-]?)0*(\d+) (\d\d:\d\d:\d\d)(?:\.(\d+))?$/.exec(s.trim());
  if (!m) return s;
  const fraction = (m[4] ?? "").replace(/0+$/, "");
  return `${m[1] === "-" ? "-" : ""}${m[2] === "0" ? "" : `${m[2]}d `}${m[3]}${fraction ? `.${fraction}` : ""}`;
}

const sameJob = (a: Pick | null, b: { owner: string; name: string }) => !!a && typeof a === "object" && a.owner === b.owner && a.name === b.name;

function useStateLabel() {
  const { t } = useI18n();
  return (s: string) => (STATES[s] ? t(STATES[s]) : s);
}

function StateIcon({ state }: { state: string }) {
  switch (state) {
    case "RUNNING":
      return <Loader2 size={14} className="shrink-0 animate-spin text-sky-600 dark:text-sky-400" />;
    case "DISABLED":
    case "IDLE":
    case "STOPPED":
      return <CirclePause size={14} className="shrink-0 text-muted" />;
    case "FAILED":
    case "BROKEN":
      return <CircleAlert size={14} className="shrink-0 text-red-600 dark:text-red-400" />;
    case "SUCCEEDED":
    case "COMPLETED":
      return <CircleCheck size={14} className="shrink-0 text-emerald-600 dark:text-emerald-400" />;
    default:
      return <Clock size={14} className="shrink-0 text-emerald-600 dark:text-emerald-400" />;
  }
}

/** 定时作业：左侧是作业列表，右侧编辑选中作业的内容、时间和选项，查看运行记录，保存前可以预览语句。 */
export default function JobsTab({ conn, active, onDirty }: { conn: ConnView; active: boolean; onDirty: (dirty: boolean) => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const db = useDb();
  const stateLabel = useStateLabel();
  const ro = !!conn.readOnly;
  const [info, setInfo] = useState<JobInfo | null>(null);
  const [list, setList] = useState<JobItem[] | null>(null);
  const [listLoading, setListLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const [showSystem, setShowSystem] = useState(false);
  const [pick, setPick] = useState<Pick | null>(null);
  const [original, setOriginal] = useState<JobDef | null>(null);
  const [initial, setInitial] = useState<JobDef | null>(null);
  const [def, setDef] = useState<JobDef | null>(null);
  const [status, setStatus] = useState<JobStatus | null>(null);
  const [timing, setTiming] = useState<Timing>("own");
  /** 重新读取后加一，让编辑器用新的内容重建。 */
  const [version, setVersion] = useState(0);
  const [jobLoading, setJobLoading] = useState(false);
  const [page, setPage] = useState<Page>("general");
  const [sql, setSql] = useState<{ sql: string; edited: boolean } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [busy, setBusy] = useState<JobOp | null>(null);
  const [asking, setAsking] = useState<JobOp | "save" | null>(null);
  /** 有未保存的修改时，切换前先确认。 */
  const [pending, setPending] = useState<(() => void) | null>(null);
  /** 运行记录要重新读取时加一。 */
  const [runsKey, setRunsKey] = useState(0);
  const seq = useRef(0);

  const loadList = async () => {
    setListLoading(true);
    try {
      if (!(await db.open(conn.id))) return;
      const [i, l] = await Promise.all([info ? Promise.resolve(info) : jobApi.info(conn.id), jobApi.list(conn.id)]);
      setInfo(i);
      setList(l);
      setLoadError(null);
    } catch (e) {
      if (info) toast.error(e);
      else setLoadError(errorMessage(e));
    } finally {
      setListLoading(false);
    }
  };
  useEffect(() => {
    loadList();
  }, [conn.id]);

  const show = (d: JobDef | null, s: JobStatus | null, isNew = false) => {
    setOriginal(isNew ? null : d);
    setInitial(d);
    setDef(d);
    setStatus(s);
    setTiming(d ? timingOf(d) : "own");
    setVersion((v) => v + 1);
    setSql(null);
  };
  const clear = () => {
    setPick(null);
    show(null, null);
  };

  const loadJob = async (p: Pick) => {
    if (!info) return;
    const n = ++seq.current;
    const other = typeof p !== "object" || !sameJob(pick, p);
    setPick(p);
    if (p === "new") {
      const job = newJob(info);
      const database = db.states[conn.id]?.info?.database || "master";
      const agent = info.agent ? newAgent(info, database, t("jobs.agent.stepName", { n: 1 })) : null;
      show(agent ? { ...job, jobType: "", action: "", repeat: "", jobClass: "", agent } : job, null, true);
      setPage("general");
      return;
    }
    if (other) setJobLoading(true);
    try {
      const d = await jobApi.load(conn.id, p.owner, p.name);
      if (n !== seq.current) return;
      show(d.def, d.status);
    } catch (e) {
      if (n !== seq.current) return;
      if (isMissing(e)) toast.info(t("jobs.gone", { name: p.name }));
      else toast.error(e);
      clear();
    } finally {
      if (n === seq.current) setJobLoading(false);
    }
  };

  const defKey = useMemo(() => JSON.stringify(def), [def]);
  const initialKey = useMemo(() => JSON.stringify(initial), [initial]);
  // 改了时间的来源还没填内容时，也算有修改。
  const dirty = !!def && (defKey !== initialKey || (!!initial && timing !== timingOf(initial)));
  useEffect(() => onDirty(dirty), [dirty]);

  const guard = (fn: () => void) => (dirty ? setPending(() => fn) : fn());
  const set = (patch: Partial<JobDef>) => setDef((d) => d && { ...d, ...patch });

  /** 保存前在界面上就能看出来的问题。命名的计划没填时，作业会变成启用后立即执行，不能放过去。 */
  const problem = (): MessageKey | null => {
    if (!def) return null;
    if (def.agent) return def.name.trim() ? null : "jobs.agent.nameEmpty";
    if (!def.owner.trim() || !def.name.trim()) return "err.job.nameEmpty";
    if (!def.jobType && !def.program.trim()) return "jobs.programEmpty";
    if (timing === "named" && !def.schedule.trim()) return "jobs.scheduleEmpty";
    if (timing === "event" && !def.eventQueue.trim()) return "jobs.eventEmpty";
    return null;
  };
  const issue = problem();
  const req = () => ({ original, job: { ...def!, owner: def!.owner.trim(), name: def!.name.trim() } });

  useEffect(() => {
    if (page !== "sql" || !def) return;
    if (issue) return setSql({ error: t(issue) });
    let stale = false;
    const timer = setTimeout(() => {
      jobApi.sql(req()).then(
        (s) => !stale && setSql(s),
        (e) => !stale && setSql({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [page, defKey, issue]);

  const requestSave = () => {
    if (!def || !dirty || ro || saving) return;
    if (issue) return toast.error(t(issue));
    if (conn.production) setAsking("save");
    else save();
  };
  const saveRef = useRef(requestSave);
  saveRef.current = requestSave;
  const save = async () => {
    if (!def) return;
    setSaving(true);
    try {
      const r = req();
      const done = await jobApi.save(conn.id, r);
      toast.success(t("jobs.saved", { time: formatDuration(done.elapsedMs) }));
      await loadList();
      await loadJob({ owner: r.job.owner, name: r.job.name });
      setRunsKey((n) => n + 1);
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const requestOp = (op: JobOp) => {
    if (op === "drop" || op === "forceStop" || conn.production) setAsking(op);
    else runOp(op);
  };
  const runOp = async (op: JobOp) => {
    if (!original) return;
    const { owner, name } = original;
    setBusy(op);
    try {
      await jobApi.op(conn.id, owner, name, op);
      toast.success(t(`jobs.done.${op}`, { name }));
      if (op === "drop") clear();
      else {
        if (op === "run") setPage("runs");
        // 有未保存的修改时不重新读取定义，免得丢掉。
        if (!dirty) await loadJob({ owner, name });
        setRunsKey((n) => n + 1);
      }
      await loadList();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const onKey = (e: React.KeyboardEvent) => {
    if (isHotkey(e, km, "save")) {
      e.preventDefault();
      requestSave();
    }
  };

  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    return (list ?? []).filter((j) => (showSystem || !j.system) && (!s || `${j.owner}.${j.name}`.toLowerCase().includes(s)));
  }, [list, q, showSystem]);
  const systemCount = useMemo(() => (list ?? []).filter((j) => j.system).length, [list]);

  if (loadError && !info)
    return <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{loadError}</div>;
  if (!info || !list)
    return (
      <div className="flex flex-1 items-center justify-center text-xs text-muted">
        <Loader2 size={14} className="mr-1.5 animate-spin" />
        {t("common.loading")}
      </div>
    );

  const item = list.find((j) => sameJob(pick, j));
  const running = (status?.state ?? item?.state) === "RUNNING";
  const enabled = !!original?.enabled;
  const agent = def?.agent;
  const jobLabel = original ? (info.agent ? original.name : `${original.owner}.${original.name}`) : "";
  const pages: Page[] = ["general", ...(info.agent ? (["steps", "schedule"] as const) : (["schedule", "options"] as const)), ...(original ? (["runs"] as const) : []), "sql"];
  const opIcon = (op: JobOp, icon: ReactNode) => (busy === op ? <Loader2 size={13} className="animate-spin" /> : icon);

  return (
    <div className="flex min-h-0 flex-1" onKeyDown={onKey}>
      <div className="flex w-72 shrink-0 flex-col border-r border-line">
        <div className="flex h-11 shrink-0 items-center gap-1 border-b border-line px-2">
          <Input
            className="h-7.5 min-w-0 flex-1 text-[13px]"
            placeholder={t("jobs.search")}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
          <IconButton label={t("jobs.new")} size="sm" disabled={ro} onClick={() => guard(() => loadJob("new"))}>
            <CalendarPlus size={15} />
          </IconButton>
          {systemCount > 0 && (
            <IconButton label={t(showSystem ? "jobs.hideSystem" : "jobs.showSystem", { count: systemCount })} size="sm" onClick={() => setShowSystem((v) => !v)}>
              {showSystem ? <EyeOff size={14} /> : <Eye size={14} />}
            </IconButton>
          )}
          <IconButton label={t("common.refresh")} size="sm" disabled={listLoading} onClick={loadList}>
            {listLoading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}
          </IconButton>
        </div>
        {info.stopped && <div className="shrink-0 border-b border-line bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400">{t("jobs.agent.stopped")}</div>}
        <div className="min-h-0 flex-1 overflow-y-auto py-1">
          {pick === "new" && (
            <div className="mx-1 flex h-8 items-center gap-2 rounded-md bg-accent/10 px-2 text-[13px] text-accent">
              <CalendarPlus size={14} className="shrink-0" />
              <span className="truncate">{def?.name.trim() || t("jobs.newTitle")}</span>
            </div>
          )}
          {shown.map((j) => (
            <button
              key={`${j.owner}\u0000${j.name}`}
              type="button"
              title={[info.agent ? j.name : `${j.owner}.${j.name}`, stateLabel(j.state), j.nextRun && t("jobs.nextAt", { time: j.nextRun })].filter(Boolean).join("\n")}
              className={cx(
                "mx-1 flex h-8 w-[calc(100%-0.5rem)] items-center gap-2 rounded-md px-2 text-left text-[13px]",
                sameJob(pick, j) ? "bg-accent/10 text-accent" : "hover:bg-subtle",
              )}
              onClick={() => !sameJob(pick, j) && guard(() => loadJob({ owner: j.owner, name: j.name }))}
            >
              <StateIcon state={j.state} />
              <span className={cx("min-w-0 truncate", !j.enabled && !sameJob(pick, j) && "text-muted")}>{j.name}</span>
              <span className="flex-1" />
              <span className="max-w-24 shrink-0 truncate text-xs text-muted">{j.owner}</span>
            </button>
          ))}
          {!shown.length && <div className="px-3 py-6 text-center text-xs text-muted">{t("jobs.empty")}</div>}
        </div>
      </div>

      <div className="flex min-w-0 flex-1 flex-col">
        {!pick ? (
          <Empty icon={<CalendarClock size={22} />} title={t("jobs.pick")} />
        ) : jobLoading || !def ? (
          <div className="flex flex-1 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        ) : (
          <>
            <div className="flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-1.5">
              <Segmented className="h-7.5" value={page} onChange={setPage} options={pages.map((p) => ({ value: p, label: t(`jobs.page.${p}`) }))} />
              <Button size="sm" variant="primary" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || ro || saving} onClick={requestSave}>
                {t("design.save")}
              </Button>
              {original && (
                <>
                  <Button size="sm" title={dirty ? t("jobs.saveFirst") : undefined} icon={opIcon("run", <Play size={13} />)} disabled={ro || dirty || !!busy || running} onClick={() => requestOp("run")}>
                    {t("jobs.op.run")}
                  </Button>
                  {running && (
                    <>
                      <Button size="sm" icon={opIcon("stop", <Square size={12} />)} disabled={ro || !!busy} onClick={() => requestOp("stop")}>
                        {t("jobs.op.stop")}
                      </Button>
                      {!info.agent && (
                        <IconButton label={t("jobs.op.forceStop")} size="sm" tone="danger" disabled={ro || !!busy} onClick={() => requestOp("forceStop")}>
                          {opIcon("forceStop", <OctagonX size={14} />)}
                        </IconButton>
                      )}
                    </>
                  )}
                  <Button
                    size="sm"
                    icon={enabled ? opIcon("disable", <Pause size={13} />) : opIcon("enable", <CircleCheck size={13} />)}
                    disabled={ro || dirty || !!busy}
                    onClick={() => requestOp(enabled ? "disable" : "enable")}
                  >
                    {t(enabled ? "jobs.op.disable" : "jobs.op.enable")}
                  </Button>
                  <IconButton label={t("jobs.op.drop")} size="sm" tone="danger" disabled={ro || !!busy} onClick={() => requestOp("drop")}>
                    {opIcon("drop", <Trash2 size={14} />)}
                  </IconButton>
                </>
              )}
              {ro && (
                <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted">
                  <Lock size={13} className="shrink-0" />
                  <span className="truncate">{t("design.readOnly")}</span>
                </span>
              )}
              <span className="flex-1" />
              <ConnFlags conn={conn} />
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto">
              {page === "general" && agent ? (
                <AgentGeneral info={info} def={def} agent={agent} isNew={!original} set={set} />
              ) : page === "steps" && agent ? (
                <AgentSteps key={version} conn={conn} info={info} agent={agent} onSave={() => saveRef.current()} set={set} />
              ) : page === "schedule" && agent ? (
                <AgentSchedules key={version} agent={agent} set={set} />
              ) : page === "general" ? (
                <General key={version} conn={conn} info={info} def={def} original={original} onSave={() => saveRef.current()} set={set} />
              ) : page === "schedule" ? (
                <Schedule info={info} def={def} timing={timing} onTiming={setTiming} set={set} />
              ) : page === "options" ? (
                <Options info={info} def={def} set={set} />
              ) : page === "runs" && original ? (
                <Runs key={`${original.owner}\u0000${original.name}`} conn={conn} job={original} active={active} reload={runsKey} status={status} onStatus={setStatus} />
              ) : !sql ? (
                <div className="flex h-full items-center justify-center text-xs text-muted">
                  <Loader2 size={14} className="mr-1.5 animate-spin" />
                  {t("common.loading")}
                </div>
              ) : "error" in sql ? (
                <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{sql.error}</div>
              ) : (
                <div className="flex h-full flex-col">
                  {!sql.edited && <div className="shrink-0 border-b border-line px-4 py-2 text-xs text-muted">{t("jobs.sqlUnchanged")}</div>}
                  <SqlViewer kind={conn.kind} value={info.agent ? sql.sql : `${sql.sql}\n/`} className="min-h-0 flex-1" />
                </div>
              )}
            </div>
          </>
        )}
      </div>

      <Confirm
        open={!!asking}
        title={asking && asking !== "save" ? t(`jobs.op.${asking}`) : t("conn.productionConfirmTitle")}
        message={
          <div className="grid gap-2">
            {asking === "drop" && <div>{t("jobs.dropMessage", { name: jobLabel })}</div>}
            {asking === "forceStop" && <div>{t("jobs.forceStopMessage")}</div>}
            {conn.production && <div className="text-red-600 dark:text-red-400">{t("jobs.productionConfirm", { name: conn.name })}</div>}
          </div>
        }
        confirmText={asking && asking !== "save" ? t(`jobs.op.${asking}`) : t("design.save")}
        danger
        onConfirm={() => (asking === "save" ? save() : asking && runOp(asking))}
        onClose={() => setAsking(null)}
      />
      <Confirm
        open={!!pending}
        title={t("users.discardTitle")}
        message={t("jobs.discardMessage")}
        confirmText={t("users.discard")}
        danger
        onConfirm={() => pending?.()}
        onClose={() => setPending(null)}
      />
    </div>
  );
}

function Section({ title, extra, children }: { title: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <div className="border-b border-line px-4 py-3 last:border-b-0">
      <div className="mb-2.5 flex items-center gap-3 text-xs font-medium text-muted">
        {title}
        {extra}
      </div>
      {children}
    </div>
  );
}

const withCurrent = (list: string[], current: string) => (current && !list.includes(current) ? [current, ...list] : list);

function General({
  conn,
  info,
  def,
  original,
  onSave,
  set,
}: {
  conn: ConnView;
  info: JobInfo;
  def: JobDef;
  original: JobDef | null;
  onSave: () => void;
  set: (patch: Partial<JobDef>) => void;
}) {
  const { t } = useI18n();
  const db = useDb();
  const { settings } = useSettings();
  const schemas = db.states[conn.id]?.info?.databases ?? [];
  const inline = !!def.jobType;
  /** 在“直接写内容”和“使用程序”之间切换时，把另一边填的留着。 */
  const kept = useRef<{ jobType: string; action: string; program: string; args: JobArg[] }>({ jobType: "PLSQL_BLOCK", action: NEW_ACTION, program: "", args: [] });
  /** 各种类型填过的内容，代码不能带到存储过程名里。 */
  const actions = useRef<Record<string, string>>({ PLSQL_BLOCK: NEW_ACTION });
  const changeSource = (v: "inline" | "program") => {
    if ((v === "inline") === inline) return;
    const k = kept.current;
    kept.current = { ...k, args: def.args, ...(inline ? { jobType: def.jobType, action: def.action } : { program: def.program }) };
    set(v === "inline" ? { jobType: k.jobType, action: k.action, program: "", args: k.args } : { jobType: "", action: "", program: k.program, args: k.args });
  };
  const changeType = (jobType: string) => {
    if (jobType === def.jobType) return;
    actions.current[def.jobType] = def.action;
    set({ jobType, action: actions.current[jobType] ?? "", ...(NO_ARGS.includes(jobType) ? { args: [] } : {}) });
  };
  const editor = CODE_TYPES.includes(def.jobType);
  const script = SCRIPT_TYPES.includes(def.jobType);
  const showCredential = !inline || CREDENTIAL_TYPES.includes(def.jobType) || !!def.credential;

  const setArgs = (args: JobArg[]) => set({ args: args.map((a, i) => ({ ...a, position: i + 1 })) });
  // 不是文本的值写不回去，只能留在原来的位置，前面的参数不能删。
  const lastOpaque = def.args.map((a) => a.opaque).lastIndexOf(true);

  return (
    <>
      <Section title={t("jobs.job")}>
        <div className="grid max-w-3xl grid-cols-2 gap-3">
          <Field label={t("jobs.owner")}>
            {original ? <Input value={def.owner} disabled /> : <ComboInput value={def.owner} options={schemas} onChange={(owner) => set({ owner })} />}
          </Field>
          <Field label={t("jobs.name")}>
            <Input value={def.name} autoFocus={!original} disabled={!!original} onChange={(e) => set({ name: e.target.value.toUpperCase() })} />
          </Field>
          <Field label={t("users.comment")} className="col-span-2">
            <Input value={def.comments} onChange={(e) => set({ comments: e.target.value })} />
          </Field>
        </div>
        <div className="mt-3 max-w-3xl">
          <SwitchRow title={t("jobs.enabled")} desc={t("jobs.enabledDesc")} checked={def.enabled} onChange={(enabled) => set({ enabled })} />
        </div>
      </Section>
      <Section
        title={t("jobs.action")}
        extra={
          <Segmented
            className="h-7 font-normal"
            value={inline ? "inline" : "program"}
            onChange={changeSource}
            options={[
              { value: "inline", label: t("jobs.inline") },
              { value: "program", label: t("jobs.program") },
            ]}
          />
        }
      >
        {inline ? (
          <div className="grid gap-3">
            <Field label={t("jobs.type")} className="w-64">
              <Select value={def.jobType} options={withCurrent(info.types, def.jobType).map((v) => ({ value: v, label: v }))} onChange={changeType} />
            </Field>
            {editor ? (
              <div className="h-72 overflow-hidden rounded-lg border border-line">
                <SqlEditor
                  key={def.jobType}
                  kind={conn.kind}
                  initial={def.action}
                  tables={{}}
                  fontSize={settings?.editor.fontSize ?? 13}
                  fontFamily={settings?.editor.fontFamily}
                  onChange={(action) => set({ action })}
                  onRun={() => {}}
                  onRunAll={() => {}}
                  onSave={onSave}
                />
              </div>
            ) : script ? (
              <TextArea className="h-48" value={def.action} onChange={(e) => set({ action: e.target.value })} />
            ) : (
              <Field label={t(def.jobType === "EXECUTABLE" ? "jobs.executable" : def.jobType === "CHAIN" ? "jobs.chain" : "jobs.procedure")} className="max-w-3xl">
                <Input
                  mono
                  value={def.action}
                  placeholder={def.jobType === "EXECUTABLE" ? "/opt/scripts/backup.sh" : `${def.owner || "HR"}.${def.jobType === "CHAIN" ? "MY_CHAIN" : "MY_PROC"}`}
                  onChange={(e) => set({ action: e.target.value })}
                />
              </Field>
            )}
          </div>
        ) : (
          <Field label={t("jobs.programName")} className="max-w-md">
            <ComboInput value={def.program} options={info.programs} onChange={(program) => set({ program })} />
          </Field>
        )}
        {showCredential && (
          <Field label={t("jobs.credential")} hint={t("jobs.credentialHint")} className="mt-3 max-w-md">
            <ComboInput value={def.credential} options={info.credentials} emptyLabel={t("jobs.noCredential")} onChange={(credential) => set({ credential })} />
          </Field>
        )}
      </Section>
      {!NO_ARGS.includes(def.jobType) && (
        <Section title={t("jobs.args")}>
          <div className="mb-2 text-xs text-muted">{t(inline ? "jobs.argsHint" : "jobs.argsProgramHint")}</div>
          <div className="grid max-w-3xl gap-1.5">
            {def.args.map((a, i) => (
              <div key={i} className="flex items-center gap-2">
                <span className="w-32 shrink-0 truncate font-mono text-xs text-muted" title={a.name}>
                  {a.position}
                  {a.name && ` · ${a.name}`}
                </span>
                <Input
                  mono
                  className="h-7.5"
                  value={a.opaque ? "" : a.value}
                  placeholder={a.opaque ? t("jobs.argOpaque") : ""}
                  onChange={(e) => setArgs(def.args.map((x, j) => (j === i ? { ...x, value: e.target.value, opaque: false } : x)))}
                />
                {(inline || !a.name) && (
                  <IconButton label={t(i < lastOpaque ? "jobs.argFixed" : "jobs.removeArg")} size="sm" tone="danger" disabled={i < lastOpaque} onClick={() => setArgs(def.args.filter((_, j) => j !== i))}>
                    <X size={14} />
                  </IconButton>
                )}
              </div>
            ))}
          </div>
          <Button className="mt-2" size="sm" icon={<Plus size={13} />} onClick={() => setArgs([...def.args, { position: 0, name: "", value: "", opaque: false }])}>
            {t("jobs.addArg")}
          </Button>
        </Section>
      )}
    </>
  );
}

function TimeField({ label, hint, value, onChange }: { label: string; hint?: string; value: string; onChange: (v: string) => void }) {
  const { t } = useI18n();
  return (
    <Field
      label={label}
      hint={hint}
      extra={
        <button type="button" className="text-xs text-accent hover:underline" onClick={() => onChange(nowText())}>
          {t("jobs.fillNow")}
        </button>
      }
    >
      <Input mono value={value} placeholder="2030-01-01 08:00:00 +08:00" onChange={(e) => onChange(e.target.value)} />
    </Field>
  );
}

function Schedule({
  info,
  def,
  timing,
  onTiming,
  set,
}: {
  info: JobInfo;
  def: JobDef;
  timing: Timing;
  onTiming: (v: Timing) => void;
  set: (patch: Partial<JobDef>) => void;
}) {
  const { t } = useI18n();
  const kept = useRef<Partial<JobDef>>({});
  const change = (v: Timing) => {
    if (v === timing) return;
    const { schedule, start, repeat, end, eventCondition, eventQueue } = def;
    // 切换后只留这种方式用到的内容，切回来时恢复。
    const k: Partial<JobDef> = { ...kept.current };
    if (timing === "named") k.schedule = schedule;
    else {
      Object.assign(k, { start, end });
      if (timing === "event") Object.assign(k, { eventCondition, eventQueue });
      else k.repeat = repeat;
    }
    kept.current = k;
    const named = v === "named";
    set({
      schedule: named ? (k.schedule ?? "") : "",
      start: named ? "" : (k.start ?? ""),
      end: named ? "" : (k.end ?? ""),
      repeat: v === "own" ? (k.repeat ?? "") : "",
      eventCondition: v === "event" ? (k.eventCondition ?? "") : "",
      eventQueue: v === "event" ? (k.eventQueue ?? "") : "",
    });
    onTiming(v);
  };
  const preset = REPEATS.some((r) => r.value === def.repeat.trim()) ? def.repeat.trim() : "custom";
  return (
    <Section
      title={t("jobs.when")}
      extra={
        <Segmented
          className="h-7 font-normal"
          value={timing}
          onChange={change}
          options={(["own", "named", "event"] as const).map((v) => ({ value: v, label: t(`jobs.timing.${v}`) }))}
        />
      }
    >
      <div className="grid max-w-3xl grid-cols-2 gap-3">
        {timing === "named" && (
          <Field label={t("jobs.schedule")} hint={t("jobs.scheduleHint")} error={def.schedule.trim() ? undefined : t("jobs.scheduleEmpty")} className="col-span-2">
            <ComboInput value={def.schedule} options={info.schedules} onChange={(schedule) => set({ schedule })} />
          </Field>
        )}
        {timing === "own" && (
          <>
            <Field label={t("jobs.repeat")}>
              <Select
                value={preset}
                options={[...REPEATS.map((r) => ({ value: r.value, label: t(r.label) })), ...(preset === "custom" ? [{ value: "custom", label: t("jobs.repeat.custom") }] : [])]}
                onChange={(v) => v !== "custom" && set({ repeat: v })}
              />
            </Field>
            <Field label={t("jobs.repeatRule")} hint={t("jobs.repeatRuleHint")}>
              <Input mono value={def.repeat} placeholder="FREQ=DAILY;BYHOUR=2" onChange={(e) => set({ repeat: e.target.value })} />
            </Field>
          </>
        )}
        {timing === "event" && (
          <>
            <Field label={t("jobs.eventQueue")} hint={t("jobs.eventQueueHint")} error={def.eventQueue.trim() ? undefined : t("jobs.eventEmpty")} className="col-span-2">
              <Input mono value={def.eventQueue} onChange={(e) => set({ eventQueue: e.target.value })} />
            </Field>
            <Field label={t("jobs.eventCondition")} className="col-span-2">
              <TextArea className="h-24" value={def.eventCondition} placeholder="tab.user_data.event_type = 'FILE_ARRIVAL'" onChange={(e) => set({ eventCondition: e.target.value })} />
            </Field>
          </>
        )}
        {timing !== "named" && (
          <>
            <TimeField label={t("jobs.start")} hint={t("jobs.startHint")} value={def.start} onChange={(start) => set({ start })} />
            <TimeField label={t("jobs.end")} hint={t("jobs.endHint")} value={def.end} onChange={(end) => set({ end })} />
          </>
        )}
      </div>
      {timing === "own" && !def.repeat.trim() && !def.start.trim() && def.enabled && (
        <div className="mt-3 text-xs text-amber-600 dark:text-amber-400">{t("jobs.runsAtOnce")}</div>
      )}
    </Section>
  );
}

function Options({ info, def, set }: { info: JobInfo; def: JobDef; set: (patch: Partial<JobDef>) => void }) {
  const { t } = useI18n();
  const count = (v: string) => Math.max(0, Math.trunc(Number(v) || 0));
  const numbers: { key: "maxRuns" | "maxFailures" | "maxDuration"; hint: MessageKey }[] = [
    { key: "maxRuns", hint: "jobs.maxRunsHint" },
    { key: "maxFailures", hint: "jobs.maxFailuresHint" },
    { key: "maxDuration", hint: "jobs.maxDurationHint" },
  ];
  return (
    <Section title={t("jobs.page.options")}>
      <div className="grid max-w-3xl grid-cols-2 gap-3">
        <Field label={t("jobs.class")} hint={t("jobs.classHint")}>
          <Select value={def.jobClass} options={withCurrent(info.classes, def.jobClass).map((v) => ({ value: v, label: v }))} onChange={(jobClass) => set({ jobClass })} />
        </Field>
        <Field label={t("jobs.priority")} hint={t("jobs.priorityHint")}>
          <Select value={String(def.priority)} options={["1", "2", "3", "4", "5"].map((v) => ({ value: v, label: v }))} onChange={(v) => set({ priority: Number(v) })} />
        </Field>
        {numbers.map(({ key, hint }) => (
          <Field key={key} label={t(`jobs.${key}`)} hint={t(hint)}>
            <Input type="number" min={0} value={def[key]} onChange={(e) => set({ [key]: count(e.target.value) })} />
          </Field>
        ))}
        <Field label={t("jobs.logging")}>
          <Select
            value={def.logging}
            options={[
              { value: "OFF", label: t("jobs.logging.off") },
              { value: "FAILED RUNS", label: t("jobs.logging.failed") },
              { value: "RUNS", label: t("jobs.logging.runs") },
              { value: "FULL", label: t("jobs.logging.full") },
            ]}
            onChange={(logging) => set({ logging })}
          />
        </Field>
      </div>
      <div className="mt-4 grid max-w-3xl gap-2">
        <SwitchRow title={t("jobs.autoDrop")} desc={t("jobs.autoDropDesc")} checked={def.autoDrop} onChange={(autoDrop) => set({ autoDrop })} />
        <SwitchRow title={t("jobs.restartable")} desc={t("jobs.restartableDesc")} checked={def.restartable} onChange={(restartable) => set({ restartable })} />
      </div>
    </Section>
  );
}

const REFRESH_MS = 5000;

/** 作业现在的状态和运行记录，显示时自动刷新。 */
function Runs({
  conn,
  job,
  active,
  reload,
  status,
  onStatus,
}: {
  conn: ConnView;
  job: JobDef;
  active: boolean;
  reload: number;
  status: JobStatus | null;
  onStatus: (s: JobStatus) => void;
}) {
  const { t } = useI18n();
  const stateLabel = useStateLabel();
  const [rows, setRows] = useState<JobRun[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState<JobRun | null>(null);
  const seq = useRef(0);

  const load = useCallback(async () => {
    const n = ++seq.current;
    try {
      const list = await jobApi.runs(conn.id, job.owner, job.name);
      if (n !== seq.current) return;
      setRows(list);
      setError(null);
    } catch (e) {
      if (n === seq.current) setError(errorMessage(e));
      return;
    }
    // 执行完自动删除的作业读不到状态，运行记录还在。
    const s = await jobApi.load(conn.id, job.owner, job.name).catch(() => null);
    if (s && n === seq.current) onStatus(s.status);
  }, [conn.id, job.owner, job.name]);

  useEffect(() => {
    load();
    return () => {
      seq.current++;
    };
  }, [load, reload]);
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(load, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [active, load]);

  const facts: [string, string][] = status
    ? [
        [t("jobs.status"), stateLabel(status.state)],
        [t("jobs.nextRun"), status.nextRun],
        [t("jobs.lastStart"), status.lastStart],
        [t("jobs.lastDuration"), intervalText(status.lastDuration)],
        [t("jobs.runCount"), String(status.runs)],
        [t("jobs.failureCount"), String(status.failures)],
        [t("jobs.creator"), status.creator],
      ]
    : [];
  const th = "px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-muted";
  const td = "px-2.5 py-1.5 whitespace-nowrap";
  return (
    <div className="flex h-full flex-col">
      <div className="grid shrink-0 grid-cols-[repeat(auto-fill,minmax(11rem,1fr))] gap-x-4 gap-y-2 border-b border-line px-4 py-3">
        {facts.map(([k, v]) => (
          <div key={k} className="min-w-0">
            <div className="text-xs text-muted">{k}</div>
            <div className="truncate text-[13px] selectable" title={v}>
              {v || "—"}
            </div>
          </div>
        ))}
      </div>
      {error && <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{error}</div>}
      <div className="min-h-0 flex-1 overflow-auto">
        {!rows ? (
          !error && (
            <div className="flex h-24 items-center justify-center text-xs text-muted">
              <Loader2 size={14} className="mr-1.5 animate-spin" />
              {t("common.loading")}
            </div>
          )
        ) : !rows.length ? (
          <Empty icon={<Clock size={22} />} title={t("jobs.noRuns")} compact />
        ) : (
          <table className="w-full text-xs">
            <thead className="sticky top-0 z-10 bg-subtle">
              <tr>
                <th className={th}>{t("jobs.status")}</th>
                <th className={th}>{t("jobs.runStart")}</th>
                <th className={th}>{t("jobs.duration")}</th>
                {job.agent ? <th className={th}>{t("jobs.agent.stepColumn")}</th> : <th className={th}>CPU</th>}
                <th className={th}>{t("jobs.error")}</th>
                <th className={cx(th, "w-full")}>{t("jobs.info")}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r, i) => (
                <tr key={`${r.id}:${r.status}:${i}`} className="cursor-pointer border-t border-line hover:bg-subtle/60" onClick={() => setDetail(r)}>
                  <td className={td}>
                    <span className="flex items-center gap-1.5">
                      <StateIcon state={r.status} />
                      {stateLabel(r.status)}
                    </span>
                  </td>
                  <td className={cx(td, "font-mono")}>{r.start}</td>
                  <td className={cx(td, "font-mono")}>{intervalText(r.duration)}</td>
                  {job.agent ? <td className={cx(td, "max-w-60 truncate", !r.step && "text-muted")}>{r.step || t("jobs.agent.wholeJob")}</td> : <td className={cx(td, "font-mono")}>{intervalText(r.cpu)}</td>}
                  <td className={cx(td, "font-mono", r.error !== 0 && "text-red-600 dark:text-red-400")}>{!r.error ? "" : job.agent ? r.error : `ORA-${String(r.error).padStart(5, "0")}`}</td>
                  <td className={cx(td, "max-w-0 truncate")}>{r.info || r.output}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
      {detail && (
        <Dialog
          open
          width="max-w-2xl"
          title={
            <span className="flex items-center gap-2">
              {t("jobs.runTitle")}
              <Tag>{stateLabel(detail.status)}</Tag>
            </span>
          }
          onClose={() => setDetail(null)}
        >
          <div className="grid gap-3 pb-3 text-[13px]">
            <div className="text-xs text-muted">{[detail.step, detail.start, intervalText(detail.duration)].filter(Boolean).join(" · ")}</div>
            {!detail.info && !detail.output && <div className="text-muted">{t("jobs.noOutput")}</div>}
            {(["info", "output"] as const).map(
              (k) =>
                detail[k] && (
                  <Field key={k} label={t(`jobs.${k}`)}>
                    <pre className="max-h-72 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-5 whitespace-pre-wrap selectable">{detail[k]}</pre>
                  </Field>
                ),
            )}
          </div>
        </Dialog>
      )}
    </div>
  );
}
