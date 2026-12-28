import { Database, Loader2, Plug, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { connApi, errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useConns, useToast } from "../lib/store";
import type { ConnView, Pdb } from "../lib/types";
import { Button, Dialog, Empty, IconButton, Select, Tag } from "./ui";

/** 实例里的可插拔数据库：选一个打开，没有对应的连接时复制现在的连接新建。 */
export default function PdbDialog({ conn, onOpen, onClose }: { conn: ConnView; onOpen: (c: ConnView) => void; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const { refresh } = useConns();
  const [list, setList] = useState<Pdb[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [opening, setOpening] = useState<string | null>(null);
  /** 每个 PDB 选的服务名，没选时用第一个。 */
  const [picked, setPicked] = useState<Record<string, string>>({});
  const alive = useRef(true);

  const load = async () => {
    setLoading(true);
    try {
      const l = await connApi.containers(conn.id);
      if (!alive.current) return;
      setList(l);
      setError(null);
    } catch (e) {
      if (alive.current) setError(errorMessage(e));
    } finally {
      if (alive.current) setLoading(false);
    }
  };
  useEffect(() => {
    alive.current = true;
    load();
    return () => {
      alive.current = false;
    };
  }, []);

  const open = async (p: Pdb, service: string) => {
    setOpening(p.name);
    try {
      const c = await connApi.forService(conn.id, service, p.name);
      await refresh();
      onOpen(c);
      onClose();
    } catch (e) {
      toast.error(e);
      if (alive.current) setOpening(null);
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      width="max-w-2xl"
      title={
        <span className="flex items-center gap-1">
          {t("pdb.title", { name: conn.name })}
          <IconButton label={t("common.refresh")} size="sm" disabled={loading} onClick={load}>
            {loading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}
          </IconButton>
        </span>
      }
    >
      <div className="grid gap-3 pb-3">
        <div className="text-xs text-muted">{t("pdb.hint")}</div>
        {error ? (
          <div className="rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{error}</div>
        ) : !list ? (
          <div className="flex h-24 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        ) : !list.length ? (
          <Empty icon={<Database size={22} />} title={t("pdb.empty")} desc={t("pdb.emptyHint")} compact />
        ) : (
          <div className="rounded-lg border border-line">
            {list.map((p) => {
              const service = picked[p.name] ?? p.services[0] ?? "";
              return (
                <div key={p.name} className="flex h-11 items-center gap-2 border-b border-line px-3 text-[13px] last:border-b-0">
                  <Database size={14} className="shrink-0 text-muted" />
                  <span className="min-w-0 truncate font-medium">{p.name}</span>
                  <Tag>{p.openMode}</Tag>
                  {p.restricted && <Tag>{t("pdb.restricted")}</Tag>}
                  {p.current && <Tag>{t("pdb.current")}</Tag>}
                  <span className="flex-1" />
                  {p.services.length > 1 ? (
                    <Select
                      size="sm"
                      className="w-56"
                      value={service}
                      options={p.services.map((s) => ({ value: s, label: s }))}
                      onChange={(s) => setPicked((m) => ({ ...m, [p.name]: s }))}
                    />
                  ) : (
                    <span className="max-w-56 truncate font-mono text-xs text-muted" title={service}>
                      {service || t("pdb.closed")}
                    </span>
                  )}
                  <Button
                    size="sm"
                    icon={opening === p.name ? <Loader2 size={13} className="animate-spin" /> : <Plug size={13} />}
                    disabled={!service || p.current || !!opening}
                    onClick={() => open(p, service)}
                  >
                    {t("pdb.open")}
                  </Button>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </Dialog>
  );
}
