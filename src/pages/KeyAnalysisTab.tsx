import { ChartColumnBig, Play, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import { MemberTable, type MemberRow } from "../components/KeyMembers";
import KeyTypeIcon from "../components/KeyTypeIcon";
import { Button, Empty, Input, Segmented, Select } from "../components/ui";
import { transferApi } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isKeyType, kvApi, type AnalyzeProgress, type AnalyzeResult, type Bytes, type KeySize } from "../lib/kv";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

const TOPS = ["100", "500", "1000"];
const PAUSES = ["0", "10", "50", "200"];

/** 大键分析：扫描一个数据库，按类型统计键数和内存，列出内存最大和元素最多的键。 */
export default function KeyAnalysisTab({ conn, database, onOpenKey }: {
  conn: ConnView;
  database: number;
  onOpenKey: (db: number, key: Bytes, type: string) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [dbNo, setDbNo] = useState(String(database));
  const [pattern, setPattern] = useState("");
  const [top, setTop] = useState("100");
  const [pause, setPause] = useState(conn.production ? "10" : "0");
  const [progress, setProgress] = useState<AnalyzeProgress | null>(null);
  const [result, setResult] = useState<{ db: number; data: AnalyzeResult } | null>(null);
  const [rank, setRank] = useState<"memory" | "length">("memory");
  const task = useRef<string | null>(null);
  const running = progress !== null;

  const databases = db.states[conn.id]?.info?.databases ?? [];
  const dbOptions = (databases.includes(dbNo) ? databases : [dbNo, ...databases]).map((d) => ({ value: d, label: t("kv.dbName", { n: d }) }));

  useEffect(
    () => () => {
      if (task.current) transferApi.cancel(task.current);
    },
    [],
  );

  const start = async () => {
    const id = transferApi.newTask();
    task.current = id;
    const n = Number(dbNo);
    setProgress({ scanned: 0, total: 0, memory: 0 });
    try {
      if (!(await db.open(conn.id))) return;
      const req = { pattern: pattern.trim(), top: Number(top), pauseMs: Number(pause) };
      const r = await kvApi.analyze(id, conn.id, n, req, (p) => task.current === id && setProgress(p));
      if (task.current === id) setResult({ db: n, data: r });
    } catch (e) {
      if (task.current === id) toast.error(e);
    } finally {
      if (task.current === id) {
        task.current = null;
        setProgress(null);
      }
    }
  };
  const stop = () => task.current && transferApi.cancel(task.current);

  const data = result?.data;
  const typeName = (ty: string) => (isKeyType(ty) ? t(`kv.type.${ty}`) : ty);
  const list = (rank === "memory" ? data?.biggest : data?.longest) ?? [];
  const keyRows = useMemo<MemberRow[]>(
    () =>
      list.map((k: KeySize, i) => ({
        id: String(i),
        cells: [String(i + 1), { plain: k.key }, typeName(k.type), k.memory === null ? "" : formatBytes(k.memory), k.len === null ? "" : formatNumber(k.len)],
      })),
    [list, t],
  );
  const keyColumns = [
    { label: "#", numeric: true },
    { label: t("kv.analyze.key") },
    { label: t("kv.analyze.type") },
    { label: t("kv.analyze.memory"), numeric: true },
    { label: t("kv.analyze.length"), numeric: true },
  ];

  const pct = progress && progress.total ? Math.min(100, (progress.scanned / progress.total) * 100) : 0;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3 text-xs">
        {dbOptions.length > 1 && <Select className="h-7 w-28 text-xs" value={dbNo} disabled={running} options={dbOptions} onChange={setDbNo} />}
        <Input
          className="h-7 w-56 font-mono text-xs"
          placeholder={t("kv.analyze.pattern")}
          value={pattern}
          disabled={running}
          onChange={(e) => setPattern(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && !running && start()}
        />
        <span className="ml-2 text-muted">{t("kv.analyze.top")}</span>
        <Select className="h-7 w-20 text-xs" value={top} disabled={running} options={TOPS.map((v) => ({ value: v, label: v }))} onChange={setTop} />
        <span className="ml-2 text-muted">{t("kv.analyze.pause")}</span>
        <Select
          className="h-7 w-28 text-xs"
          value={pause}
          disabled={running}
          options={PAUSES.map((v) => ({ value: v, label: v === "0" ? t("kv.analyze.noPause") : t("kv.analyze.pauseMs", { n: v }) }))}
          onChange={setPause}
        />
        {running ? (
          <Button size="sm" variant="danger" className="ml-2" icon={<Square size={11} />} onClick={stop}>
            {t("kv.scan.stop")}
          </Button>
        ) : (
          <Button size="sm" variant="primary" className="ml-2" icon={<Play size={13} />} onClick={start}>
            {t("kv.analyze.start")}
          </Button>
        )}
        <div className="ml-auto" />
        <ConnFlags conn={conn} />
      </div>

      {running && (
        <div className="flex shrink-0 items-center gap-3 border-b border-line px-3 py-2 text-xs text-muted">
          <div className="h-1.5 w-48 overflow-hidden rounded-full bg-subtle">
            <div className="h-full bg-accent transition-all" style={{ width: `${pct}%` }} />
          </div>
          <span className="tabular-nums">
            {t("kv.analyze.progress", { scanned: formatNumber(progress.scanned), total: formatNumber(progress.total), memory: formatBytes(progress.memory) })}
          </span>
        </div>
      )}

      {!data ? (
        <div className="min-h-0 flex-1">
          {!running && <Empty icon={<ChartColumnBig size={22} />} title={t("kv.analyze.title")} desc={t("kv.analyze.hint")} />}
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col">
          <div className="shrink-0 px-3 pt-2.5 pb-1 text-xs text-muted">
            {t("kv.analyze.summary", {
              db: t("kv.dbName", { n: result.db }),
              scanned: formatNumber(data.scanned),
              memory: formatBytes(data.memory),
              elapsed: formatDuration(data.elapsedMs),
            })}
            {data.stopped && <span className="ml-2 text-amber-700 dark:text-amber-400">{t("kv.analyze.stopped")}</span>}
          </div>
          <div className="max-h-[40%] shrink-0 overflow-auto px-3 pb-2">
            <table className="w-full text-xs">
              <thead>
                <tr className="text-muted">
                  <th className="py-1.5 pr-3 text-left font-medium">{t("kv.analyze.type")}</th>
                  <th className="py-1.5 pr-3 text-right font-medium">{t("kv.analyze.keys")}</th>
                  <th className="py-1.5 pr-3 text-right font-medium">{t("kv.analyze.memory")}</th>
                  <th className="w-56 py-1.5 pr-3 text-left font-medium">{t("kv.analyze.share")}</th>
                  <th className="py-1.5 pr-3 text-right font-medium">{t("kv.analyze.avgMemory")}</th>
                  <th className="py-1.5 text-right font-medium">{t("kv.analyze.elements")}</th>
                </tr>
              </thead>
              <tbody>
                {data.types.map((s) => {
                  const share = data.memory ? (s.memory / data.memory) * 100 : 0;
                  return (
                    <tr key={s.type} className="border-t border-line">
                      <td className="py-1 pr-3">
                        <span className="flex items-center gap-1.5">
                          <KeyTypeIcon type={s.type} size={13} />
                          {typeName(s.type)}
                        </span>
                      </td>
                      <td className="py-1 pr-3 text-right tabular-nums">{formatNumber(s.keys)}</td>
                      <td className="py-1 pr-3 text-right tabular-nums">{formatBytes(s.memory)}</td>
                      <td className="py-1 pr-3">
                        <span className="flex items-center gap-2">
                          <span className="h-1.5 flex-1 overflow-hidden rounded-full bg-subtle">
                            <span className="block h-full bg-accent" style={{ width: `${share}%` }} />
                          </span>
                          <span className="w-12 text-right text-muted tabular-nums">{share.toFixed(1)}%</span>
                        </span>
                      </td>
                      <td className="py-1 pr-3 text-right tabular-nums">{s.keys ? formatBytes(Math.round(s.memory / s.keys)) : ""}</td>
                      <td className="py-1 text-right tabular-nums">{s.type === "string" ? "" : formatNumber(s.len)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          <div className="flex h-10 shrink-0 items-center gap-3 border-t border-line px-3 text-xs text-muted">
            <Segmented
              className="h-7"
              value={rank}
              onChange={setRank}
              options={[
                { value: "memory", label: t("kv.analyze.byMemory") },
                { value: "length", label: t("kv.analyze.byLength") },
              ]}
            />
            <span>{t("kv.analyze.openHint")}</span>
          </div>
          <MemberTable
            columns={keyColumns}
            rows={keyRows}
            ro
            empty={t("kv.analyze.noKeys")}
            onActivate={(row) => {
              const k = list[Number(row.id)];
              if (k) onOpenKey(result.db, k.key, k.type);
            }}
          />
        </div>
      )}
    </div>
  );
}
