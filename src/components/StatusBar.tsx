import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Loader2, PanelLeft, PanelRight } from "lucide-react";
import { useEffect, useState } from "react";
import { dbApi, errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { defaultPort, formatClock, formatLatency, formatPercent, hostPort } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useRunStatus, useSelStats, useTabFacts } from "../lib/runStatus";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";
import { SqlText } from "./SqlEditor";
import { cx, IconButton } from "./ui";

/** 测量延迟的间隔。 */
const PING_INTERVAL = 5000;
/** 连续失败这么多次后显示连接异常。 */
const PING_FAILS = 3;
/** 信息面板隐藏时，执行状态右边留出的宽度（占连接树右边那部分的比例）。 */
const STATS_RIGHT = 0.10;

interface Latency {
  /** 最近一次测到的延迟（微秒）。 */
  us: number | null;
  /** 最近一次测到的时间。 */
  at: number | null;
  fails: number;
  /** 这一次超过测量间隔还没有返回。 */
  slow: boolean;
  error?: string;
}

const NO_LATENCY: Latency = { us: null, at: null, fails: 0, slow: false };

/** 连接打开、主界面可见并且窗口没有最小化时，每隔 PING_INTERVAL 测一次延迟。上一次还没返回时跳过。 */
function useLatency(connId: string | null, enabled: boolean): Latency {
  const [lat, setLat] = useState<Latency>(NO_LATENCY);
  useEffect(() => {
    setLat(NO_LATENCY);
    if (!connId || !enabled) return;
    let stopped = false;
    let pending = false;
    let fails = 0;
    const tick = async () => {
      if (pending || document.visibilityState !== "visible") return;
      pending = true;
      const slow = window.setTimeout(() => !stopped && setLat((l) => ({ ...l, slow: true })), PING_INTERVAL);
      try {
        const us = await dbApi.ping(connId);
        if (stopped) return;
        fails = 0;
        setLat((l) => (us === null ? { ...l, fails: 0, slow: false } : { us, at: Date.now(), fails: 0, slow: false }));
      } catch (e) {
        if (stopped) return;
        fails++;
        setLat((l) => ({ ...l, fails, slow: false, error: errorMessage(e) }));
      } finally {
        clearTimeout(slow);
        pending = false;
      }
    };
    tick();
    const timer = window.setInterval(tick, PING_INTERVAL);
    const onVisible = () => document.visibilityState === "visible" && tick();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      stopped = true;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [connId, enabled]);
  return lat;
}

/**
 * 主界面底部栏。左边和连接树一样宽，显示当前连接的状态和延迟；
 * 右边显示当前标签最近执行的语句和执行状态，执行状态对齐信息面板的左边（面板隐藏时在连接树右边那部分靠右 STATS_RIGHT 处），
 * 最右侧是连接树和信息面板的开关。
 */
export default function StatusBar({
  conn,
  database,
  tabKey,
  active,
  treeWidth,
  treeOpen,
  onTreeOpen,
  infoWidth,
  infoOpen,
  onInfoOpen,
}: {
  /** 当前标签的连接，没有标签时是连接树里选中的连接。 */
  conn: ConnView | null;
  database: string;
  tabKey: string | null;
  /** 主界面可见，不可见时停止测量延迟。 */
  active: boolean;
  treeWidth: number;
  treeOpen: boolean;
  onTreeOpen: (open: boolean) => void;
  infoWidth: number;
  infoOpen: boolean;
  onInfoOpen: (open: boolean) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const state = conn ? db.states[conn.id] : undefined;
  const open = state?.status === "open";
  const lat = useLatency(conn?.id ?? null, active && open);
  const run = useRunStatus(tabKey);
  const facts = useTabFacts(tabKey);
  const sel = useSelStats(tabKey);

  const broken = open && lat.fails >= PING_FAILS;
  const status = !conn ? null : broken ? "broken" : (state?.status ?? "closed");
  const dot =
    status === "open" ? "bg-emerald-500" : status === "opening" ? "bg-amber-500" : status === "broken" ? "bg-red-500" : "bg-zinc-400";
  const statusText = status === "broken" ? t("status.unstable") : status ? t(`info.status.${status}`) : "";
  const ms = lat.us === null ? null : lat.us / 1000;
  const latencyText = !open ? "—" : lat.slow ? t("status.timeout") : lat.us === null ? "…" : formatLatency(lat.us);
  const latencyTone =
    !open || lat.us === null
      ? ""
      : lat.slow || broken || (ms ?? 0) > 500
        ? "text-red-600 dark:text-red-400"
        : (ms ?? 0) >= 100
          ? "text-amber-600 dark:text-amber-400"
          : "";

  const dbLabel = conn?.caps.databases && database ? (conn.caps.model === "keyValue" ? t("kv.dbName", { n: database }) : database) : "";
  const address = !conn ? "" : conn.kind === "sqlite" ? (conn.file ?? "") : hostPort(conn.host ?? "", conn.port || defaultPort(conn));
  const connTip = conn
    ? [
        [conn.name, dbLabel].filter(Boolean).join(" · "),
        address,
        state?.info?.serverVersion ? `${t("info.serverVersion")}: ${state.info.serverVersion}` : "",
        `${t("info.status")}: ${statusText}`,
        open && lat.us !== null ? `${t("status.latency")}: ${formatLatency(lat.us)}` : "",
        open && lat.at !== null ? t("status.lastPing", { time: formatClock(lat.at) }) : "",
        open && lat.fails > 0 && lat.error ? lat.error : "",
      ]
        .filter(Boolean)
        .join("\n")
    : "";

  const copyText = (text: string) => writeText(text).then(() => toast.success(t("common.copied")), toast.error);
  const sqlLine = run?.sql.replace(/\s+/g, " ").trim() ?? "";

  return (
    <footer className="flex h-7.5 shrink-0 items-center border-t border-line bg-surface/60 text-xs text-muted">
      <div
        className={cx("flex min-w-0 shrink-0 items-center gap-1.5 px-3", treeOpen ? "border-r border-line" : "max-w-[40%]")}
        style={treeOpen ? { width: `${treeWidth * 100}%` } : undefined}
        title={connTip}
      >
        {conn ? (
          <>
            <span className={cx("size-2 shrink-0 rounded-full", dot)} />
            <span className="shrink-0">{statusText}</span>
            <span className="min-w-0 truncate text-ink/80">{[conn.name, dbLabel].filter(Boolean).join(" · ")}</span>
            <span className={cx("ml-auto shrink-0 pl-2 tabular-nums", latencyTone)}>{latencyText}</span>
          </>
        ) : (
          <span className="truncate">{t("status.noConn")}</span>
        )}
      </div>

      <div className="flex min-w-0 items-center gap-8 px-3" style={{ flex: infoOpen ? "1 1 0%" : `${1 - STATS_RIGHT} 1 0%` }}>
        {facts && (
          <span className="flex min-w-0 items-center gap-4 truncate">
            {facts.map((f) => (
              <span key={f.label} className="shrink-0">
                {f.label}: <span className="text-ink/80 tabular-nums">{f.value}</span>
              </span>
            ))}
          </span>
        )}
        {run && (
          <>
            {sqlLine && (
              <span className="flex min-w-0 max-w-[50%] items-center gap-1">
                <button
                  type="button"
                  className="min-w-0 truncate font-mono hover:text-ink"
                  title={`${run.sql}\n\n${t("status.copySql")}`}
                  onClick={() => copyText(run.sql)}
                >
                  {conn && conn.caps.model !== "keyValue" ? (
                    <SqlText kind={conn.kind} sql={sqlLine} language={conn.caps.model === "search" ? "json" : "sql"} />
                  ) : (
                    sqlLine
                  )}
                </button>
                <IconButton label={t("status.copySql")} size="sm" className="shrink-0" onClick={() => copyText(run.sql)}>
                  <Copy size={12} />
                </IconButton>
              </span>
            )}
          </>
        )}
        {(sel || (run && run.state !== "done")) && (
          <span className="ml-auto flex shrink-0 items-center gap-4">
            {run?.state === "running" ? (
              <span className="flex items-center gap-1.5">
                <Loader2 size={12} className="animate-spin" />
                {t("status.running")}
                {run.progress && (
                  <>
                    <span className="ml-2.5">
                      {t("status.progress")}: <span className="text-ink/80 tabular-nums">{formatPercent(run.progress.current, run.progress.total)}</span>
                    </span>
                    <span className="ml-2.5">
                      {t("status.stmtCount")}:{" "}
                      <span className="text-ink/80 tabular-nums">
                        {run.progress.current}/{run.progress.total}
                      </span>
                    </span>
                  </>
                )}
              </span>
            ) : run?.state === "error" ? (
              <span className="text-red-600 dark:text-red-400" title={run.error}>
                {t("status.failed")}
              </span>
            ) : run?.state === "cancelled" ? (
              <span className="text-amber-600 dark:text-amber-400">{t("query.cancelled")}</span>
            ) : null}
            {sel &&
              ("chars" in sel
                ? ([["status.selChars", String(sel.chars)]] as const)
                : ([
                    ["status.selCount", String(sel.rows)],
                    ["status.selSum", sel.sum],
                    ["status.selAvg", sel.avg],
                  ] as const)
              ).map(([k, v]) => (
                <button key={k} type="button" className="group hover:text-ink" title={t("status.copyValue")} onClick={() => copyText(v)}>
                  {t(k)}: <span className="text-ink/80 tabular-nums group-hover:text-ink group-hover:underline">{v}</span>
                </button>
              ))}
          </span>
        )}
      </div>
      <div
        className={cx("flex items-center justify-end pr-1", infoOpen && "shrink-0 border-l border-line")}
        style={infoOpen ? { width: `${infoWidth * 100}%` } : { flex: `${STATS_RIGHT} 1 0%` }}
      >
        <IconButton
          label={t(treeOpen ? "tree.hide" : "tree.show")}
          size="sm"
          className={cx(treeOpen && "bg-subtle text-ink")}
          onClick={() => onTreeOpen(!treeOpen)}
        >
          <PanelLeft size={14} />
        </IconButton>
        <IconButton
          label={t(infoOpen ? "info.hide" : "info.show")}
          size="sm"
          className={cx(infoOpen && "bg-subtle text-ink")}
          onClick={() => onInfoOpen(!infoOpen)}
        >
          <PanelRight size={14} />
        </IconButton>
      </div>
    </footer>
  );
}
