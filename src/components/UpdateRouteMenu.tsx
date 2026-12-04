import { Globe, Network } from "lucide-react";
import type { ReactNode } from "react";
import { proxyLabel } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useSettings } from "../lib/store";
import { Menu } from "./ui";

/** 检查更新、直接更新前选择访问 GitHub 的方式：设置里配置了默认代理时可选直接访问或经代理，没有配置时直接访问。 */
export default function UpdateRouteMenu({ onPick, children }: { onPick: (proxy: boolean) => void; children: (open: () => void) => ReactNode }) {
  const { t } = useI18n();
  const { settings } = useSettings();
  const proxy = proxyLabel(settings?.proxy);
  if (!proxy) return <>{children(() => onPick(false))}</>;
  return (
    <Menu
      trigger={children}
      items={[
        { label: t("update.direct"), icon: <Globe size={14} />, onClick: () => onPick(false) },
        { label: t("update.viaProxy", { proxy }), icon: <Network size={14} />, onClick: () => onPick(true) },
      ]}
    />
  );
}
