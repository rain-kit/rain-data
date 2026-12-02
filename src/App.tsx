import { useEffect, useState } from "react";
import HostKeyDialog from "./components/HostKeyDialog";
import PasswordDialog from "./components/PasswordDialog";
import Toaster from "./components/Toaster";
import TopBar, { type View } from "./components/TopBar";
import UpdateDialog from "./components/UpdateDialog";
import { RunHub } from "./lib/runs";
import type { DataPage } from "./pages/DataManage";
import Settings, { type SettingsSection } from "./pages/Settings";
import Workbench from "./pages/Workbench";

export default function App() {
  const [view, setView] = useState<View>("main");
  const [dataKind, setDataKind] = useState<DataPage>("transfer");
  /** 打开设置时直接进入的分类；不指定则停在上次看的分类。 */
  const [section, setSection] = useState<SettingsSection | null>(null);
  const openSettings = (id?: SettingsSection) => {
    setSection(id ?? null);
    setView("settings");
  };

  // 设置页和数据管理页按 Esc 回到主界面；对话框自己处理 Esc。
  useEffect(() => {
    if (view === "main") return;
    const fn = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (document.querySelector('[role="dialog"]')) return;
      setView("main");
    };
    window.addEventListener("keydown", fn);
    return () => window.removeEventListener("keydown", fn);
  }, [view]);

  return (
    <RunHub>
    <div className="flex h-full flex-col" onContextMenu={(e) => import.meta.env.PROD && e.preventDefault()}>
      <TopBar
        view={view}
        dataKind={dataKind}
        onChange={(v) => {
          setSection(null);
          setView(v);
        }}
        onOpenData={(kind) => {
          setSection(null);
          setDataKind(kind);
          setView("data");
        }}
      />
      {/* 打开设置或数据管理时主界面只隐藏不卸载，打开的标签保持不变。 */}
      <Workbench view={view} dataKind={dataKind} onView={setView} onSettings={openSettings} />
      {view === "settings" && (
        <main className="flex min-h-0 flex-1 flex-col">
          <Settings section={section} onBack={() => setView("main")} />
        </main>
      )}
      <PasswordDialog />
      <HostKeyDialog />
      <UpdateDialog />
      <Toaster />
    </div>
    </RunHub>
  );
}
