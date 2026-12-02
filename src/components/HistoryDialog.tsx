import { CheckCircle2, CircleX, Search, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { fileApi } from "../lib/api";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { HistoryEntry } from "../lib/types";
import { Button, Confirm, Dialog, Input } from "./ui";

/** 查询历史：搜索、点击插入到编辑器。 */
export default function HistoryDialog({
  open,
  connId,
  onClose,
  onPick,
  dbLabel = (d) => d,
}: {
  open: boolean;
  connId: string;
  onClose: () => void;
  onPick: (sql: string) => void;
  /** 显示数据库名，Redis 记录的是数据库编号。 */
  dbLabel?: (database: string) => string;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [q, setQ] = useState("");
  const [items, setItems] = useState<HistoryEntry[]>([]);
  const [clearing, setClearing] = useState(false);

  const load = (query: string) =>
    fileApi
      .history(connId, query)
      .then(setItems)
      .catch(toast.error);

  useEffect(() => {
    if (!open) return;
    const id = setTimeout(() => load(q), q ? 200 : 0);
    return () => clearTimeout(id);
  }, [open, q]);

  const time = (at: string) => {
    const d = new Date(at);
    const same = d.toDateString() === new Date().toDateString();
    return same ? d.toLocaleTimeString() : d.toLocaleString();
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t("history.title")}
      width="max-w-3xl"
      divided
      bodyClassName="flex min-h-0 flex-col gap-2 px-5 py-3"
      footer={
        <>
          <Button icon={<Trash2 size={14} />} disabled={!items.length} onClick={() => setClearing(true)}>
            {t("history.clear")}
          </Button>
          <span className="flex-1" />
          <Button onClick={onClose}>{t("common.close")}</Button>
        </>
      }
    >
      <Input autoFocus value={q} placeholder={t("history.search")} onChange={(e) => setQ(e.target.value)} suffix={<Search size={14} className="text-muted" />} />
      <div className="h-[55vh] min-h-0 overflow-y-auto rounded-lg border border-line">
        {items.length === 0 ? (
          <div className="pt-16 text-center text-xs text-muted">{t("history.empty")}</div>
        ) : (
          items.map((h, i) => (
            <button
              key={i}
              title={t("history.insertHint")}
              onClick={() => {
                onPick(h.sql);
                onClose();
              }}
              className="flex w-full gap-2 border-b border-line/60 px-3 py-2 text-left last:border-0 hover:bg-subtle"
            >
              {h.ok ? <CheckCircle2 size={14} className="mt-0.5 shrink-0 text-emerald-500" /> : <CircleX size={14} className="mt-0.5 shrink-0 text-red-500" />}
              <div className="min-w-0 flex-1">
                <div className="line-clamp-3 font-mono text-[12.5px] break-all whitespace-pre-wrap">{h.sql}</div>
                <div className="mt-1 flex gap-3 text-[11px] text-muted">
                  <span>{time(h.at)}</span>
                  {h.database && <span>{dbLabel(h.database)}</span>}
                  <span>{formatDuration(h.elapsedMs)}</span>
                </div>
              </div>
            </button>
          ))
        )}
      </div>
      <Confirm
        open={clearing}
        title={t("history.clear")}
        message={t("history.clearMessage")}
        danger
        onConfirm={() => fileApi.clearHistory(connId).then(() => load(q), toast.error)}
        onClose={() => setClearing(false)}
      />
    </Dialog>
  );
}
