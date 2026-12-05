import { useEffect, useState } from "react";
import HostKeyDialog from "./components/HostKeyDialog";
import PasswordDialog from "./components/PasswordDialog";
import Toaster from "./components/Toaster";
import TopBar, { type View } from "./components/TopBar";
import UpdateDialog from "./components/UpdateDialog";
import { events } from "./lib/api";
import { RunHub } from "./lib/runs";
import type { DataPage } from "./pages/DataManage";
import ToolsDialog from "./components/ToolsDialog";
import Settings, { type SettingsSection } from "./pages/Settings";
import Workbench from "./pages/Workbench";

/** 主界面右侧的信息面板是否显示。 */
const INFO_KEY = "info.open";
/** 主界面左侧的连接树是否显示。 */
const TREE_KEY = "tree.open";

export default function App() {
  const [view, setView] = useState<View>("main");
  const [dataKind, setDataKind] = useState<DataPage>("transfer");
  /** 打开设置时直接进入的分类；不指定则停在上次看的分类。 */
  const [section, setSection] = useState<SettingsSection | null>(null);
  const [infoOpen, setInfoOpen] = useState(() => localStorage.getItem(INFO_KEY) !== "0");
  const [toolsOpen, setToolsOpen] = useState(false);
  const toggleInfo = (open: boolean) => {
    setInfoOpen(open);
    localStorage.setItem(INFO_KEY, open ? "1" : "0");
  };
  const [treeOpen, setTreeOpen] = useState(() => localStorage.getItem(TREE_KEY) !== "0");
  const toggleTree = (open: boolean) => {
    setTreeOpen(open);
    localStorage.setItem(TREE_KEY, open ? "1" : "0");
  };
  const openSettings = (id?: SettingsSection) => {
    setSection(id ?? null);
    setView("settings");
  };
  const openData = (kind: DataPage) => {
    setSection(null);
    setDataKind(kind);
    setView("data");
  };

  // macOS 的数据管理在屏幕顶部菜单栏里。
  useEffect(() => events.onDataMenu(openData), []);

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
        onOpenData={openData}
        onOpenTools={() => setToolsOpen(true)}
      />
      {/* 打开设置或数据管理时主界面只隐藏不卸载，打开的标签保持不变。 */}
      <Workbench
        view={view}
        dataKind={dataKind}
        onView={setView}
        onSettings={openSettings}
        infoOpen={infoOpen}
        onInfoOpen={toggleInfo}
        treeOpen={treeOpen}
        onTreeOpen={toggleTree}
      />
      {view === "settings" && (
        <main className="flex min-h-0 flex-1 flex-col">
          <Settings section={section} onBack={() => setView("main")} />
        </main>
      )}
      <ToolsDialog open={toolsOpen} onClose={() => setToolsOpen(false)} />
      <PasswordDialog />
      <HostKeyDialog />
      <UpdateDialog />
      <Toaster />
    </div>
    </RunHub>
  );
}
