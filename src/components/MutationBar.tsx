import { CircleAlert, Loader2, RefreshCw, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { serverApi } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ConnView, Mutation } from "../lib/types";
import { ProgressBar } from "./TransferDialogs";
import { Button, Confirm } from "./ui";

const POLL_MS = 1500;

/** 见过的最多待处理片段数，用来算进度；还没有数出来时为 null。 */
function progressOf(list: Mutation[], peak: Map<string, number>): number | null {
  let [total, todo] = [0, 0];
  for (const m of list) {
    total += peak.get(m.id) ?? 0;
    todo += m.partsToDo;
  }
  return total ? (total - todo) / total : null;
}

/** 表数据上方的一栏：服务器在后台进行的修改还剩多少、失败的原因，可以取消；全部完成后重新读取表格。 */
export default function MutationBar({
  conn,
  database,
  table,
  tick,
  dirty,
  refreshing,
  onReload,
}: {
  conn: ConnView;
  database: string;
  table: string;
  /** 提交了新的修改时加一。 */
  tick: number;
  /** 有没提交的修改，这时不能自动重新读取。 */
  dirty: boolean;
  refreshing: boolean;
  onReload: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [running, setRunning] = useState<Mutation[]>([]);
  /** 修改已经完成，表格里还是旧数据。 */
  const [stale, setStale] = useState(false);
  const [killing, setKilling] = useState(false);
  const peak = useRef(new Map<string, number>());

  useEffect(() => {
    let stopped = false;
    let timer = 0;
    // 打开表时也查一次，上次提交的修改可能还没有完成。
    let watching = tick > 0;
    const poll = async () => {
      try {
        const list = (await serverApi.mutations(conn.id, database, table)).filter((m) => !m.done);
        if (stopped) return;
        for (const m of list) peak.current.set(m.id, Math.max(peak.current.get(m.id) ?? 0, m.partsToDo));
        setRunning(list);
        if (list.length) {
          watching = true;
          timer = window.setTimeout(poll, POLL_MS);
        } else if (watching) setStale(true);
      } catch (e) {
        if (stopped) return;
        setRunning([]);
        // 没有权限读取进度，只能由用户自己刷新。
        if (watching) {
          toast.error(e);
          setStale(true);
        }
      }
    };
    void poll();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [conn.id, database, table, tick]);

  useEffect(() => {
    if (!stale || dirty || refreshing) return;
    setStale(false);
    onReload();
  }, [stale, dirty, refreshing]);

  const kill = async () => {
    try {
      for (const m of running) await serverApi.killMutation(conn.id, m);
    } catch (e) {
      toast.error(e);
    }
  };

  const failed = running.find((m) => m.error)?.error;
  if (!running.length && !(stale && dirty)) return null;
  return (
    <div className="flex shrink-0 flex-col gap-1.5 border-b border-line bg-subtle/40 px-3 py-2 text-xs">
      {running.length ? (
        <>
          <div className="flex items-center gap-2 text-muted">
            <Loader2 size={13} className="shrink-0 animate-spin" />
            <span className="min-w-0 flex-1 truncate" title={running.map((m) => m.command).join("\n")}>
              {t("table.mutationRunning", { n: running.length, parts: running.reduce((s, m) => s + m.partsToDo, 0) })}
            </span>
            <Button size="sm" variant="ghost" icon={<X size={13} />} disabled={!!conn.readOnly} onClick={() => setKilling(true)}>
              {t("server.mutation.kill")}
            </Button>
          </div>
          <ProgressBar value={progressOf(running, peak.current)} />
          {failed && (
            <div className="flex items-start gap-1.5 text-red-600 dark:text-red-400">
              <CircleAlert size={13} className="mt-px shrink-0" />
              <span className="max-h-24 min-w-0 overflow-auto break-words whitespace-pre-wrap select-text">{t("table.mutationFailed", { cause: failed })}</span>
            </div>
          )}
        </>
      ) : (
        <div className="flex items-center gap-2 text-muted">
          <span className="min-w-0 flex-1 truncate">{t("table.mutationStale")}</span>
          <Button size="sm" variant="ghost" icon={<RefreshCw size={13} />} disabled={refreshing} onClick={onReload}>
            {t("common.refresh")}
          </Button>
        </div>
      )}
      <Confirm
        open={killing}
        title={t("server.mutation.kill")}
        message={t("server.mutation.killMessage")}
        confirmText={t("server.mutation.kill")}
        danger
        onConfirm={kill}
        onClose={() => setKilling(false)}
      />
    </div>
  );
}
