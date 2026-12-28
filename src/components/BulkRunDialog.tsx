import { useState } from "react";
import { useI18n } from "../lib/i18n";
import type { BulkOpts, Capabilities } from "../lib/types";
import { Button, Dialog, SwitchRow } from "./ui";

/** 要执行的增删改语句超过这么多条时，先让用户选择批量执行的方式。 */
export const BULK_MIN = 1000;

interface Props {
  /** 要执行的语句总数和其中的增删改语句数，null 时不显示。 */
  ask: { total: number; dml: number } | null;
  caps: Capabilities;
  /** 手动提交模式或有未提交的事务：本来就在事务里，执行完由用户提交或回滚。 */
  inTx: boolean;
  /** 选择批量执行时 opts 是选项，选择逐条执行时为 null。 */
  onRun: (opts: BulkOpts | null) => void;
  onClose: () => void;
}

/** 执行大量写入语句前的选项：出错时继续、合并发送、关掉自动提交。选择在标签内保留。 */
export default function BulkRunDialog({ ask, caps, inTx, onRun, onClose }: Props) {
  const { t } = useI18n();
  const canBatch = caps.batch !== "none";
  const [opts, setOpts] = useState<BulkOpts>({ continueOnError: true, batch: true, noAutocommit: true });
  const set = (k: keyof BulkOpts) => (v: boolean) => setOpts((o) => ({ ...o, [k]: v }));
  const start = (o: BulkOpts | null) => {
    onClose();
    onRun(o);
  };
  return (
    <Dialog
      open={!!ask}
      onClose={onClose}
      title={t("query.bulk.title")}
      width="max-w-lg"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button onClick={() => start(null)} title={t("query.bulk.plainHint")}>
            {t("query.bulk.plain")}
          </Button>
          <Button variant="primary" onClick={() => start({ ...opts, batch: canBatch && opts.batch, noAutocommit: caps.transactions && (inTx || opts.noAutocommit) })}>
            {t("query.bulk.run")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4 pb-2">
        <p className="text-sm text-muted">{t("query.bulk.message", { total: ask?.total ?? 0, dml: ask?.dml ?? 0 })}</p>
        <SwitchRow
          title={t("transfer.continueOnError")}
          desc={t("query.bulk.continueDesc")}
          checked={opts.continueOnError}
          onChange={set("continueOnError")}
        />
        {canBatch && <SwitchRow title={t("query.bulk.batch")} desc={t("query.bulk.batchDesc")} checked={opts.batch} onChange={set("batch")} />}
        {caps.transactions && (
          <SwitchRow
            title={t("query.bulk.noAutocommit")}
            desc={t(inTx ? "query.bulk.inTxDesc" : "query.bulk.noAutocommitDesc")}
            checked={inTx || opts.noAutocommit}
            disabled={inTx}
            onChange={set("noAutocommit")}
          />
        )}
        <p className="text-xs text-muted">{t("query.bulk.note")}</p>
      </div>
    </Dialog>
  );
}
