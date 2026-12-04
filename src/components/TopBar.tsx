import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ArrowRightLeft, ChevronDown, Copy, Minus, PanelRight, ScrollText, Settings, Square, Wrench, X } from "lucide-react";
import { useEffect, useState } from "react";
import { isMac, isWindows } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useUpdate } from "../lib/store";
import { useRunHub } from "../lib/runs";
import { dataTools, type DataPage } from "../pages/DataManage";
import { Button, cx, IconButton, Menu } from "./ui";

/** data 是数据管理页：数据传输、结构同步、数据同步和保存的配置。 */
export type View = "main" | "data" | "settings";

function WindowControls() {
  const { t } = useI18n();
  const win = getCurrentWindow();
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    win.isMaximized().then(setMaximized);
    const un = win.onResized(() => win.isMaximized().then(setMaximized));
    return () => {
      un.then((f) => f());
    };
  }, [win]);
  const btn = "flex h-full w-11.5 items-center justify-center text-muted transition-colors hover:text-ink";
  return (
    <div className="flex h-full">
      <button className={cx(btn, "hover:bg-subtle")} onClick={() => win.minimize()} title={t("window.minimize")}>
        <Minus size={16} strokeWidth={1.5} />
      </button>
      <button className={cx(btn, "hover:bg-subtle")} onClick={() => win.toggleMaximize()} title={t(maximized ? "window.restore" : "window.maximize")}>
        {maximized ? <Copy size={12} strokeWidth={1.5} className="-scale-x-100" /> : <Square size={12} strokeWidth={1.5} />}
      </button>
      <button className={cx(btn, "hover:bg-red-600 hover:text-white")} onClick={() => win.close()} title={t("common.close")}>
        <X size={17} strokeWidth={1.5} />
      </button>
    </div>
  );
}

/** 正在运行或收到后台的任务。数字可点，回到对应向导。 */
function TaskBadge() {
  const { t } = useI18n();
  const { tasks } = useRunHub();
  const running = tasks.filter((task) => task.progress !== null);
  const parked = tasks.filter((task) => task.hidden);
  if (!running.length && !parked.length) return null;
  const pct = running.length ? Math.round((running.reduce((sum, task) => sum + (task.progress ?? 0), 0) / running.length) * 100) : null;
  const label = pct !== null ? `${running.length} · ${pct}%` : String(parked.length);
  const cls = "ml-1 rounded-md bg-accent/15 px-1.5 py-0.5 text-[11px] font-medium text-accent tabular-nums";
  if (!parked.length) return <span className={cls}>{label}</span>;
  if (parked.length === 1)
    return (
      <span
        role="button"
        title={t("run.restore")}
        className={cls}
        onClick={(e) => {
          e.stopPropagation();
          parked[0].restore();
        }}
      >
        {label}
      </span>
    );
  return (
    <span onClick={(e) => e.stopPropagation()}>
      <Menu
        trigger={(open) => (
          <span role="button" title={t("run.restore")} className={cls} onClick={open}>
            {label}
          </span>
        )}
        items={parked.map((task) => ({
          label: task.progress !== null ? `${task.title} · ${Math.round(task.progress * 100)}%` : task.title,
          onClick: task.restore,
        }))}
      />
    </span>
  );
}

/** 数据管理按钮，点开后在按钮下方选择工具或运行记录。 */
function DataMenu({ view, dataKind, onOpenData }: { view: View; dataKind: DataPage; onOpenData: (kind: DataPage) => void }) {
  const { t } = useI18n();
  return (
    <Menu
      align="start"
      panelClassName="w-96"
      trigger={(toggle, isOpen) => (
        <Button
          variant="ghost"
          size="sm"
          icon={<ArrowRightLeft size={14} />}
          title={t("dataManage.hint")}
          onClick={toggle}
          className={cx("h-8 text-muted hover:text-ink", (view === "data" || isOpen) && "bg-subtle text-ink")}
        >
          {t("dataManage.title")}
          <ChevronDown size={14} className={cx("transition-transform", isOpen && "rotate-180")} />
          <TaskBadge />
        </Button>
      )}
      items={[
        ...dataTools.map((tool) => {
          const Icon = tool.Icon;
          return {
            label: t(tool.title),
            desc: t(tool.desc),
            icon: <Icon size={15} />,
            checked: view === "data" && dataKind === tool.kind,
            onClick: () => onOpenData(tool.kind),
          };
        }),
        {
          label: t("dataManage.runs"),
          desc: t("dataManage.runsDesc"),
          icon: <ScrollText size={15} />,
          divider: true,
          checked: view === "data" && dataKind === "runs",
          onClick: () => onOpenData("runs"),
        },
      ]}
    />
  );
}

/**
 * 窗口顶栏，同时作为拖动区域：左侧是名称（点击回到主界面）和数据管理，右侧是工具（打开工具窗口）、设置（再点一次回到主界面）和 Windows 的窗口按钮。
 * macOS 的数据管理在屏幕顶部菜单栏里，顶栏右侧只在有任务时显示任务数和进度。
 */
export default function TopBar({
  view,
  dataKind,
  onChange,
  onOpenData,
  onOpenTools,
  infoOpen,
  onToggleInfo,
}: {
  view: View;
  dataKind: DataPage;
  onChange: (v: View) => void;
  onOpenData: (kind: DataPage) => void;
  onOpenTools: () => void;
  /** 主界面右侧的信息面板是否显示，按钮只在主界面出现。 */
  infoOpen: boolean;
  onToggleInfo: () => void;
}) {
  const { t } = useI18n();
  const update = useUpdate().info;
  const iconSize = isMac ? 16 : 17;
  return (
    <header
      data-tauri-drag-region
      className={cx("flex shrink-0 items-center border-b border-line bg-surface/60", isMac ? "h-9.5 pr-3" : "h-12 gap-5")}
    >
      {/* macOS 左侧留出红绿灯按钮的位置。 */}
      <div data-tauri-drag-region className={cx("flex items-center", isMac ? "pl-22" : "gap-3 pl-4")}>
        {/* 不能放进拖动区域，否则按下鼠标就开始拖窗口，点击不生效。 */}
        <button
          onClick={() => onChange("main")}
          title={t("nav.backToMain")}
          className={cx(
            "flex items-center rounded-lg transition-colors hover:bg-subtle",
            isMac ? "-ml-2 h-7 px-2 text-[13px] text-ink/75 hover:text-ink" : "-ml-1.5 h-8 gap-2.5 px-1.5",
          )}
        >
          {!isMac && <img src="/logo.svg" alt="" className="pointer-events-none size-6" />}
          <span className={isMac ? "font-medium leading-none" : "font-bold tracking-tight"}>Rain Data</span>
        </button>
        {!isMac && <DataMenu view={view} dataKind={dataKind} onOpenData={onOpenData} />}
      </div>

      <div data-tauri-drag-region className="min-w-5 flex-1 self-stretch" />

      <div className="flex items-center gap-1">
        {isMac && <TaskBadge />}
        {view === "main" && (
          <IconButton
            size={isMac ? "sm" : "md"}
            label={t(infoOpen ? "info.hide" : "info.show")}
            onClick={onToggleInfo}
            className={cx(infoOpen && "bg-subtle text-ink")}
          >
            <PanelRight size={iconSize} />
          </IconButton>
        )}
        <IconButton size={isMac ? "sm" : "md"} label={t("nav.tools")} onClick={onOpenTools}>
          <Wrench size={iconSize} />
        </IconButton>
        <IconButton
          size={isMac ? "sm" : "md"}
          label={
            view === "settings"
              ? t("nav.backToMain")
              : update?.hasUpdate
                ? t("update.found", { version: update.latest ?? "" })
                : t("nav.settings")
          }
          onClick={() => onChange(view === "settings" ? "main" : "settings")}
          className={cx("relative", view === "settings" && "bg-subtle text-ink")}
        >
          {view === "settings" ? <X size={iconSize} /> : <Settings size={iconSize} />}
          {update?.hasUpdate && view !== "settings" && (
            <span className={cx("absolute size-2 rounded-full bg-red-500", isMac ? "top-1 right-1" : "top-1.5 right-1.5")} />
          )}
        </IconButton>
      </div>

      {!isMac &&
        (isWindows && isTauri() ? (
          <div className="h-full">
            <WindowControls />
          </div>
        ) : (
          <div className="w-1" />
        ))}
    </header>
  );
}
