import { Eraser, Pause, Play } from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes, formatClock, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { kvApi, type Metrics } from "../lib/kv";
import type { ConnView } from "../lib/types";
import { IconButton, Select } from "./ui";

/** 每条曲线保留的采样数。 */
const MAX_SAMPLES = 300;
const INTERVALS = ["1", "2", "5", "10"];

interface Sample {
  at: number;
  m: Metrics;
  /** 以下是和上一次采样相比的速率，第一次或服务器重启后为 null。 */
  hitRate: number | null;
  netIn: number | null;
  netOut: number | null;
  cpu: number | null;
  expired: number | null;
  evicted: number | null;
}

function derive(prev: Sample | undefined, at: number, m: Metrics): Sample {
  const dt = prev ? (at - prev.at) / 1000 : 0;
  if (!prev || dt <= 0 || m.uptime < prev.m.uptime || m.commands < prev.m.commands)
    return { at, m, hitRate: null, netIn: null, netOut: null, cpu: null, expired: null, evicted: null };
  const p = prev.m;
  const rate = (a: number, b: number) => Math.max(0, a - b) / dt;
  const hits = m.hits - p.hits;
  const lookups = hits + (m.misses - p.misses);
  return {
    at,
    m,
    hitRate: lookups > 0 ? (hits / lookups) * 100 : null,
    netIn: rate(m.netIn, p.netIn),
    netOut: rate(m.netOut, p.netOut),
    cpu: rate(m.cpu, p.cpu) * 100,
    expired: rate(m.expired, p.expired),
    evicted: rate(m.evicted, p.evicted),
  };
}

const totalKeys = (m: Metrics) => m.keys.reduce((s, [, n]) => s + n, 0);
const perSec = (n: number) => `${formatBytes(Math.round(n))}/s`;
const pct = (n: number) => `${n.toFixed(1)}%`;
const count = (n: number) => formatNumber(Math.round(n * 10) / 10);

/** Redis 监控面板：按间隔读取 INFO，画内存、连接、命令数、命中率、网络、CPU、键数的曲线。只在标签显示时采样。 */
export default function KvDashboard({ conn, active }: { conn: ConnView; active: boolean }) {
  const { t } = useI18n();
  const db = useDb();
  const [every, setEvery] = useState("2");
  const [paused, setPaused] = useState(false);
  const [samples, setSamples] = useState<Sample[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [hover, setHover] = useState<number | null>(null);
  const cluster = db.states[conn.id]?.info?.kv?.mode === "cluster";

  useEffect(() => {
    if (!active || paused) return;
    let live = true;
    let timer = 0;
    const tick = async () => {
      try {
        if (await db.open(conn.id)) {
          const m = await kvApi.metrics(conn.id);
          if (!live) return;
          const at = Date.now();
          setSamples((l) => [...l, derive(l.at(-1), at, m)].slice(-MAX_SAMPLES));
          setError(null);
        }
      } catch (e) {
        if (live) setError(errorMessage(e));
      }
      if (live) timer = window.setTimeout(tick, Number(every) * 1000);
    };
    tick();
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [active, paused, every, conn.id]);

  const last = samples.at(-1);
  const at = hover !== null && samples[hover] ? samples[hover] : last;
  const series = (f: (s: Sample) => number | null) => samples.map(f);
  const props = { hover, onHover: setHover, size: samples.length };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
        <span>{t("server.dashboard.every")}</span>
        <Select
          size="sm"
          className="w-[4.75rem] shrink-0"
          value={every}
          options={INTERVALS.map((v) => ({ value: v, label: t("server.seconds", { n: v }) }))}
          onChange={setEvery}
        />
        <IconButton label={paused ? t("kv.pubsub.resume") : t("kv.pubsub.pause")} size="sm" onClick={() => setPaused((v) => !v)}>
          {paused ? <Play size={14} /> : <Pause size={14} />}
        </IconButton>
        <IconButton label={t("kv.pubsub.clear")} size="sm" disabled={!samples.length} onClick={() => setSamples([])}>
          <Eraser size={14} />
        </IconButton>
        {cluster && <span className="ml-2">{t("server.dashboard.cluster")}</span>}
        {error && (
          <span className="ml-2 truncate text-red-600 dark:text-red-400" title={error}>
            {error}
          </span>
        )}
        <span className="ml-auto tabular-nums">{at ? formatClock(at.at) : ""}</span>
      </div>
      <div className="min-h-0 flex-1 overflow-auto p-3">
        <div className="grid grid-cols-1 gap-3 lg:grid-cols-2 2xl:grid-cols-3">
          <Card
            title={t("server.dashboard.memory")}
            sub={last ? (last.m.maxmemory ? t("server.dashboard.maxmemory", { size: formatBytes(last.m.maxmemory) }) : t("server.dashboard.noMaxmemory")) : undefined}
            {...props}
            format={formatBytes}
            lines={[
              { label: t("server.dashboard.used"), values: series((s) => s.m.usedMemory), value: at?.m.usedMemory },
              { label: "RSS", values: series((s) => s.m.usedMemoryRss), value: at?.m.usedMemoryRss, muted: true },
            ]}
          />
          <Card
            title={t("server.dashboard.clients")}
            {...props}
            format={count}
            lines={[
              { label: t("server.dashboard.connected"), values: series((s) => s.m.clients), value: at?.m.clients },
              { label: t("server.dashboard.blocked"), values: series((s) => s.m.blockedClients), value: at?.m.blockedClients, muted: true },
            ]}
          />
          <Card
            title={t("server.dashboard.ops")}
            {...props}
            format={count}
            lines={[{ label: t("server.dashboard.opsUnit"), values: series((s) => s.m.opsPerSec), value: at?.m.opsPerSec }]}
          />
          <Card
            title={t("server.dashboard.hitRate")}
            sub={last && last.m.hits + last.m.misses > 0 ? t("server.dashboard.hitTotal", { rate: pct((last.m.hits / (last.m.hits + last.m.misses)) * 100) }) : undefined}
            {...props}
            format={pct}
            fixedMax={100}
            lines={[{ label: t("server.dashboard.hitRate"), values: series((s) => s.hitRate), value: at?.hitRate }]}
          />
          <Card
            title={t("server.dashboard.network")}
            {...props}
            format={perSec}
            lines={[
              { label: t("server.dashboard.netIn"), values: series((s) => s.netIn), value: at?.netIn },
              { label: t("server.dashboard.netOut"), values: series((s) => s.netOut), value: at?.netOut, muted: true },
            ]}
          />
          <Card
            title="CPU"
            {...props}
            format={pct}
            lines={[{ label: t("server.dashboard.cpu"), values: series((s) => s.cpu), value: at?.cpu }]}
          />
          <Card
            title={t("server.dashboard.keys")}
            sub={at && at.m.keys.length > 1 ? at.m.keys.map(([d, n]) => `${t("kv.dbName", { n: d })} ${formatNumber(n)}`).join(" · ") : undefined}
            {...props}
            format={count}
            lines={[{ label: t("server.dashboard.totalKeys"), values: series((s) => totalKeys(s.m)), value: at ? totalKeys(at.m) : undefined }]}
          />
          <Card
            title={t("server.dashboard.expiry")}
            {...props}
            format={count}
            lines={[
              { label: t("server.dashboard.expired"), values: series((s) => s.expired), value: at?.expired },
              { label: t("server.dashboard.evicted"), values: series((s) => s.evicted), value: at?.evicted, muted: true },
            ]}
          />
        </div>
      </div>
    </div>
  );
}

interface Line {
  label: string;
  values: (number | null)[];
  value: number | null | undefined;
  muted?: boolean;
}

function Card({ title, sub, lines, format, fixedMax, hover, onHover, size }: {
  title: string;
  sub?: ReactNode;
  lines: Line[];
  format: (n: number) => string;
  fixedMax?: number;
  hover: number | null;
  onHover: (i: number | null) => void;
  size: number;
}) {
  const show = (v: number | null | undefined) => (v === null || v === undefined ? "—" : format(v));
  return (
    <div className="flex flex-col rounded-xl border border-line bg-surface p-3">
      <div className="flex items-baseline gap-2">
        <span className="text-xs font-medium text-muted">{title}</span>
        <span className="ml-auto text-base font-semibold tabular-nums">{show(lines[0].value)}</span>
      </div>
      <div className="mt-0.5 flex min-h-4 flex-wrap items-center gap-x-3 text-[11px] text-muted">
        {lines.map((l) => (
          <span key={l.label} className="flex items-center gap-1">
            <span className={l.muted ? "size-2 rounded-full bg-amber-500" : "size-2 rounded-full bg-accent"} />
            {l.label}
            {lines.length > 1 && <span className="tabular-nums text-ink">{show(l.value)}</span>}
          </span>
        ))}
        {sub && <span className="ml-auto truncate">{sub}</span>}
      </div>
      <LineChart lines={lines} format={format} fixedMax={fixedMax} hover={hover} onHover={onHover} size={size} />
    </div>
  );
}

/** 不小于 v 的“整齐”上限：1、2、5 乘以 10 的幂。 */
function niceMax(v: number): number {
  if (v <= 0) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  return ([1, 2, 5, 10].find((m) => m * p >= v) ?? 10) * p;
}

/** 折线图：横轴固定为 MAX_SAMPLES 个点，最新的在最右边；null 处断开。 */
function LineChart({ lines, format, fixedMax, hover, onHover, size }: {
  lines: Line[];
  format: (n: number) => string;
  fixedMax?: number;
  hover: number | null;
  onHover: (i: number | null) => void;
  size: number;
}) {
  const box = useRef<HTMLDivElement>(null);
  const offset = MAX_SAMPLES - size;
  const max = fixedMax ?? niceMax(Math.max(0, ...lines.flatMap((l) => l.values.filter((v): v is number => v !== null))));
  const x = (i: number) => ((offset + i) / (MAX_SAMPLES - 1)) * 100;
  const y = (v: number) => 100 - (Math.min(v, max) / max) * 96;
  const path = (values: (number | null)[]) => {
    let d = "";
    let pen = false;
    values.forEach((v, i) => {
      if (v === null) return void (pen = false);
      d += `${pen ? "L" : "M"}${x(i).toFixed(2)} ${y(v).toFixed(2)}`;
      pen = true;
    });
    return d;
  };
  const move = (e: MouseEvent) => {
    const r = box.current?.getBoundingClientRect();
    if (!r || !size) return;
    const i = Math.round(((e.clientX - r.left) / r.width) * (MAX_SAMPLES - 1)) - offset;
    onHover(i >= 0 && i < size ? i : null);
  };
  return (
    <div ref={box} className="relative mt-2 h-24" onMouseMove={move} onMouseLeave={() => onHover(null)}>
      <span className="pointer-events-none absolute top-0 left-0 text-[10px] text-muted tabular-nums">{format(max)}</span>
      <svg viewBox="0 0 100 100" preserveAspectRatio="none" className="size-full overflow-visible">
        <line x1="0" y1="100" x2="100" y2="100" className="stroke-line" vectorEffect="non-scaling-stroke" />
        <line x1="0" y1="52" x2="100" y2="52" className="stroke-line/60" strokeDasharray="2 3" vectorEffect="non-scaling-stroke" />
        {lines
          .slice()
          .reverse()
          .map((l) => (
            <path
              key={l.label}
              d={path(l.values)}
              fill="none"
              strokeWidth={1.5}
              className={l.muted ? "stroke-amber-500" : "stroke-accent"}
              vectorEffect="non-scaling-stroke"
              strokeLinejoin="round"
            />
          ))}
      </svg>
      {hover !== null && hover < size && (
        <span className="pointer-events-none absolute inset-y-0 w-px bg-muted/50" style={{ left: `${x(hover)}%` }} />
      )}
    </div>
  );
}
