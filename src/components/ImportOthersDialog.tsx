import { ChevronRight, FileInput } from "lucide-react";
import type { ReactNode } from "react";
import { connFileApi, errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ImportConnResult } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import { Dialog } from "./ui";

interface Source {
  kind: string;
  label: MessageKey;
  hint: MessageKey;
  icon: ReactNode;
  /** 选择文件并导入，取消时返回 null。 */
  run: () => Promise<ImportConnResult | null>;
}

/** 「从其他客户端导入」里的来源，图标表示选文件还是选文件夹。新增一种客户端时在这里加一项。 */
const SOURCES: Source[] = [
  { kind: "navicat", label: "backup.importNavicat", hint: "backup.importNavicatHint", icon: <FileInput size={16} />, run: connFileApi.importNavicat },
  { kind: "dbeaver", label: "backup.importDbeaver", hint: "backup.importDbeaverHint", icon: <FileInput size={16} />, run: connFileApi.importDbeaver },
  { kind: "ardm", label: "backup.importArdm", hint: "backup.importArdmHint", icon: <FileInput size={16} />, run: connFileApi.importArdm },
];

/** 选择来源后关闭对话框，再弹出选择文件；导入的结果用提示显示。 */
export default function ImportOthersDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();

  const start = async (src: Source) => {
    onClose();
    try {
      const r = await src.run();
      if (!r) return;
      if (r.imported) toast.success(t("backup.imported", { count: r.imported }));
      for (const f of r.failed) toast.error(t("backup.skipped", { name: f.name, error: errorMessage(f.error) }));
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <Dialog open={open} onClose={onClose} title={t("backup.importOthers")} width="max-w-md">
      <p className="mb-2 text-sm text-muted">{t("backup.importOthersHint")}</p>
      <div className="mb-2 flex flex-col gap-1">
        {SOURCES.map((src) => (
          <button key={src.kind} className="flex items-center gap-3 rounded-lg px-2 py-2 text-left hover:bg-subtle" onClick={() => start(src)}>
            <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-subtle text-muted">{src.icon}</span>
            <span className="min-w-0 flex-1">
              <span className="block text-sm font-medium">{t(src.label)}</span>
              <span className="block text-xs text-muted">{t(src.hint)}</span>
            </span>
            <ChevronRight size={14} className="shrink-0 text-muted" />
          </button>
        ))}
      </div>
    </Dialog>
  );
}
