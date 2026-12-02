import { ShieldQuestion } from "lucide-react";
import { useEffect, useState } from "react";
import { events, hostKeyApi } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { HostKeyPrompt } from "../lib/types";
import { Button, Dialog } from "./ui";

function merge(cur: HostKeyPrompt[], add: HostKeyPrompt[]) {
  const ids = new Set(cur.map((p) => p.requestId));
  return [...cur, ...add.filter((p) => !ids.has(p.requestId))];
}

/** 第一次连接 SSH 服务器时确认主机指纹；多个请求依次处理。 */
export default function HostKeyDialog() {
  const { t, tx } = useI18n();
  const toast = useToast();
  const [prompts, setPrompts] = useState<HostKeyPrompt[]>([]);

  useEffect(() => {
    hostKeyApi
      .pending()
      .then((l) => setPrompts((cur) => merge(cur, l)))
      .catch(() => {});
    const offPrompt = events.onHostKey((p) => setPrompts((cur) => merge(cur, [p])));
    const offDone = events.onHostKeyDone((id) => setPrompts((cur) => cur.filter((p) => p.requestId !== id)));
    return () => {
      offPrompt();
      offDone();
    };
  }, []);

  const p = prompts[0];
  if (!p) return null;

  const answer = async (accept: boolean) => {
    setPrompts((cur) => cur.filter((x) => x.requestId !== p.requestId));
    try {
      await hostKeyApi.answer(p.requestId, accept);
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <Dialog
      open
      title={
        <span className="flex items-center gap-2">
          <ShieldQuestion size={18} className="text-amber-500" />
          {t("hostKey.title")}
        </span>
      }
      footer={
        <>
          <Button onClick={() => answer(false)}>{t("hostKey.reject")}</Button>
          <Button variant="primary" onClick={() => answer(true)}>
            {t("hostKey.trust")}
          </Button>
        </>
      }
    >
      <p className="text-[13px] leading-relaxed text-muted">
        {tx("hostKey.message", {
          name: <span className="font-medium text-ink">{p.connName || p.host}</span>,
          host: <span className="font-mono text-ink">{p.host}</span>,
        })}
      </p>
      <div className="mt-3 rounded-lg bg-subtle p-3">
        <div className="text-xs text-muted">{t("hostKey.fingerprint", { type: p.keyType })}</div>
        <div className="selectable mt-1 font-mono text-[13px] break-all">{p.fingerprint}</div>
      </div>
      <p className="mt-3 text-xs text-muted">{t("hostKey.note")}</p>
      {prompts.length > 1 && <p className="mt-2 text-xs text-muted">{t("hostKey.pending", { count: prompts.length - 1 })}</p>}
    </Dialog>
  );
}
