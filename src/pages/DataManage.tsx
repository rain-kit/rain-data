import {
  ArrowLeft,
  ArrowRight,
  ArrowRightLeft,
  Bookmark,
  ChevronRight,
  CopyPlus,
  DatabaseZap,
  Ellipsis,
  Folder,
  FolderInput,
  FolderOpen,
  FolderPlus,
  GitCompareArrows,
  Pencil,
  Play,
  Plus,
  ScrollText,
  Search,
  Trash2,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useObjectActions, type ObjTarget } from "../components/ObjectActions";
import PageHeader from "../components/PageHeader";
import { endpointText } from "../components/TransferWizard";
import { Button, Card, Confirm, ContextMenu, cx, Dialog, Empty, Field, IconButton, Input, Menu, type MenuItem } from "../components/ui";
import { profileApi, runLogApi, syncApi } from "../lib/api";
import { fileName, fileStamp, formatDateTime, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useConns, useToast } from "../lib/store";
import type { ConnView, DataSyncConfig, Profile, ProfileGroup, RunLog, SchemaSyncConfig, TransferEndpoint, TransferReq } from "../lib/types";

type Kind = Profile["kind"];

const KINDS: Kind[] = ["transfer", "structureSync", "dataSync"];

const DRAG_THRESHOLD = 4;

const COLLAPSED_KEY = "dataManage.collapsedGroups";

function loadCollapsed(): Set<string> {
  try {
    const v = JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? "[]") as unknown;
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}

/** 拖动时放下的位置：配置行的上方或下方、某个分组（空为未分组）的末尾，或分组的上方或下方。 */
type Drop = { kind: "row"; id: string; group: string; after: boolean } | { kind: "into"; group: string } | { kind: "group"; id: string; after: boolean };

const TOOL = {
  transfer: { Icon: ArrowRightLeft, title: "transfer.dataTransfer", desc: "dataManage.transferDesc" },
  structureSync: { Icon: GitCompareArrows, title: "dataManage.schemaSync", desc: "dataManage.schemaSyncDesc" },
  dataSync: { Icon: DatabaseZap, title: "dataManage.dataSync", desc: "dataManage.dataSyncDesc" },
} as const satisfies Record<Kind, { Icon: typeof ArrowRightLeft; title: string; desc: string }>;

/** 顶栏“数据管理”下拉里的三种工具；runs 是三种工具共用的运行记录。 */
export type DataTool = Kind;
export type DataPage = DataTool | "runs";
export const dataTools = KINDS.map((kind) => ({ kind, ...TOOL[kind] }));

/** 一端的说明：连接名 · 数据库 · 模式；连接已被删除时为 null。 */
function endLabel(e: TransferEndpoint, conns: ConnView[]): string | null {
  return endpointText(e, conns) || null;
}

/** 配置的源和目标，连接已被删除的一端为 null。 */
function ends(p: Profile, conns: ConnView[]): [string | null, string | null] {
  if (p.kind === "transfer") {
    const c = p.config as TransferReq;
    return [endLabel(c.source, conns), endLabel(c.target, conns)];
  }
  if (p.kind === "structureSync") {
    const c = p.config as SchemaSyncConfig;
    return [c.source.snapshot ? fileName(c.source.snapshot) : endLabel(c.source, conns), endLabel(c.target, conns)];
  }
  const c = p.config as DataSyncConfig;
  return [endLabel(c.source, conns), endLabel(c.target, conns)];
}

/** 数据管理页：当前选中的一种工具和它保存的配置，或三种工具合在一起的运行记录。 */
export default function DataManage({ source, kind, onBack }: { source: () => ObjTarget | null; kind: DataPage; onBack: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const actions = useObjectActions();
  const { conns } = useConns();
  const [profiles, setProfiles] = useState<Profile[] | null>(null);
  const [q, setQ] = useState("");
  const [renaming, setRenaming] = useState<{ p: Profile; name: string } | null>(null);
  const [deleting, setDeleting] = useState<Profile | null>(null);
  const [runs, setRuns] = useState<RunLog[] | null>(null);
  const [viewing, setViewing] = useState<RunLog | null>(null);
  const [clearing, setClearing] = useState(false);
  const [groups, setGroups] = useState<ProfileGroup[]>([]);
  const [collapsed, setCollapsed] = useState(loadCollapsed);
  /** 新建（group 为 null）或重命名分组的对话框。 */
  const [groupEdit, setGroupEdit] = useState<{ group: ProfileGroup | null; name: string } | null>(null);
  const [deletingGroup, setDeletingGroup] = useState<ProfileGroup | null>(null);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);

  useEffect(() => {
    const load = () => {
      profileApi.listAll().then(setProfiles).catch(toast.error);
      profileApi.groups().then(setGroups).catch(toast.error);
    };
    load();
    return profileApi.onChanged(load);
  }, []);

  useEffect(() => {
    const load = () => runLogApi.list().then(setRuns).catch(toast.error);
    load();
    return runLogApi.onChanged(load);
  }, []);

  useEffect(() => {
    setQ("");
  }, [kind]);

  const create = (kind: Kind) => {
    const target = source();
    if (kind === "transfer") actions.open({ type: "dataTransfer", target });
    else if (kind === "structureSync") actions.open({ type: "schemaSync", target });
    else actions.open({ type: "dataSync", target });
  };

  const open = (p: Profile, direct = false) => {
    if (p.kind === "transfer") actions.open({ type: "dataTransfer", target: null, profile: p as Profile<TransferReq>, direct });
    else if (p.kind === "structureSync") actions.open({ type: "schemaSync", target: null, profile: p as Profile<SchemaSyncConfig>, direct });
    else actions.open({ type: "dataSync", target: null, profile: p as Profile<DataSyncConfig>, direct });
  };

  const viewLog = async (id: string) => {
    try {
      setViewing(await runLogApi.get(id));
    } catch (e) {
      toast.error(e);
    }
  };

  const saveLog = async () => {
    if (!viewing) return;
    try {
      const path = await syncApi.saveLog(`run-${fileStamp(viewing.startedAt)}`, viewing.log ?? "");
      if (path) toast.success(t("transfer.logSaved", { file: fileName(path) }));
    } catch (e) {
      toast.error(e);
    }
  };

  const clearRuns = async () => {
    try {
      await runLogApi.clear();
    } catch (e) {
      toast.error(e);
    }
  };

  const duplicate = async (p: Profile) => {
    try {
      const copy = await profileApi.save({ ...p, id: "", name: t("dataManage.copyName", { name: p.name }) });
      toast.success(t("profile.saved", { name: copy.name }));
    } catch (e) {
      toast.error(e);
    }
  };

  const rename = async () => {
    const r = renaming;
    const name = r?.name.trim();
    if (!r || !name) return;
    setRenaming(null);
    if (name === r.p.name) return;
    try {
      await profileApi.save({ ...r.p, name });
    } catch (e) {
      toast.error(e);
    }
  };

  const remove = async () => {
    if (!deleting) return;
    try {
      await profileApi.remove(deleting.id);
    } catch (e) {
      toast.error(e);
    }
  };

  const tool = kind === "runs" ? null : kind;
  const ofKind = useMemo(() => (profiles ?? []).filter((p) => p.kind === tool), [profiles, tool]);
  const kindGroups = useMemo(() => groups.filter((g) => g.kind === tool), [groups, tool]);
  /** 配置所在的分组，分组已经不存在时算作未分组。 */
  const groupOf = useMemo(() => {
    const ids = new Set(kindGroups.map((g) => g.id));
    return (p: Profile) => (p.group && ids.has(p.group) ? p.group : "");
  }, [kindGroups]);
  const searching = !!q.trim();
  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    return ofKind.filter((p) => !s || p.name.toLowerCase().includes(s));
  }, [ofKind, q]);

  // ---------- 分组 ----------

  const toggleGroup = (id: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...next]));
      return next;
    });

  const saveGroup = async () => {
    const edit = groupEdit;
    const name = edit?.name.trim();
    if (!edit || !name || !tool) return;
    if (edit.group?.name === name) return setGroupEdit(null);
    try {
      await profileApi.saveGroup({ id: edit.group?.id ?? "", name, kind: edit.group?.kind ?? tool });
      setGroupEdit(null);
    } catch (e) {
      toast.error(e);
    }
  };

  const removeGroup = async () => {
    if (!deletingGroup) return;
    if (collapsed.has(deletingGroup.id)) toggleGroup(deletingGroup.id);
    try {
      await profileApi.removeGroup(deletingGroup.id);
    } catch (e) {
      toast.error(e);
    }
  };

  // ---------- 拖动排序 ----------

  const [dragging, setDragging] = useState<string | null>(null);
  const [dropAt, setDropAt] = useState<Drop | null>(null);
  /** 拖动结束后紧接着的 click 不打开配置、不折叠分组。 */
  const justDragged = useRef(false);

  /** 先改本地的顺序和分组，拖动时界面不闪动；保存后按后端的结果重新读取。 */
  const reorder = async (items: { id: string; group: string }[]) => {
    const rank = new Map(items.map((x, i) => [x.id, i]));
    const group = new Map(items.map((x) => [x.id, x.group]));
    setProfiles(
      (list) =>
        list &&
        list
          .map((p) => (group.has(p.id) ? { ...p, group: group.get(p.id) } : p))
          .sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity)),
    );
    try {
      await profileApi.reorder(items);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 把配置 id 放到 at 指的位置：某一行的上方或下方，或某个分组的末尾。 */
  const moveProfile = (id: string, at: Exclude<Drop, { kind: "group" }>) => {
    const before = ofKind.map((x) => ({ id: x.id, group: groupOf(x) }));
    const items = before.filter((x) => x.id !== id);
    if (at.kind === "row") {
      items.splice(items.findIndex((x) => x.id === at.id) + (at.after ? 1 : 0), 0, { id, group: at.group });
    } else {
      const last = items.map((x) => x.group).lastIndexOf(at.group);
      items.splice(last < 0 ? items.length : last + 1, 0, { id, group: at.group });
    }
    if (items.some((x, i) => x.id !== before[i].id || x.group !== before[i].group)) reorder(items);
  };

  const moveGroup = async (id: string, at: { id: string; after: boolean }) => {
    const before = kindGroups.map((g) => g.id);
    const ids = before.filter((x) => x !== id);
    ids.splice(ids.indexOf(at.id) + (at.after ? 1 : 0), 0, id);
    if (ids.every((x, i) => x === before[i])) return;
    const rank = new Map(ids.map((x, i) => [x, i]));
    setGroups((list) => [...list].sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity)));
    try {
      await profileApi.reorderGroups(ids);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 按下鼠标后移动超过阈值开始拖动，松开时放到 find 找到的位置，Esc 取消。搜索时不能拖动。 */
  const startDrag = <T extends Drop>(e: React.PointerEvent, id: string, find: (el: Element, x: number, y: number) => T | null, commit: (at: T) => void) => {
    if (e.button !== 0 || searching) return;
    const sx = e.clientX;
    const sy = e.clientY;
    let active = false;
    let at: T | null = null;
    const onMove = (ev: PointerEvent) => {
      if (!active) {
        if (Math.abs(ev.clientX - sx) + Math.abs(ev.clientY - sy) < DRAG_THRESHOLD) return;
        active = true;
        setDragging(id);
      }
      const el = document.elementFromPoint(ev.clientX, ev.clientY);
      at = el && find(el, ev.clientX, ev.clientY);
      setDropAt(at);
    };
    const end = (ok: boolean) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("keydown", onKey, true);
      if (active) {
        justDragged.current = true;
        setTimeout(() => (justDragged.current = false));
        if (ok && at) commit(at);
      }
      setDragging(null);
      setDropAt(null);
    };
    const onUp = () => end(true);
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key !== "Escape") return;
      // 只取消拖动，不让页面当成返回。
      ev.preventDefault();
      ev.stopImmediatePropagation();
      end(false);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("keydown", onKey, true);
  };

  /** 拖动配置：放在另一行上时插到它的上方或下方并进入它的分组，放在分组的其他位置时放到这个分组的末尾。 */
  const dragProfile = (p: Profile, e: React.PointerEvent) =>
    startDrag<Exclude<Drop, { kind: "group" }>>(
      e,
      p.id,
      (el, _x, y) => {
        const row = el.closest<HTMLElement>("[data-profile]");
        if (row) {
          const id = row.dataset.profile!;
          if (id === p.id) return null;
          const rect = row.getBoundingClientRect();
          return { kind: "row", id, group: row.dataset.group ?? "", after: y >= rect.top + rect.height / 2 };
        }
        const box = el.closest<HTMLElement>("[data-group-box]");
        return box ? { kind: "into", group: box.dataset.groupBox ?? "" } : null;
      },
      (at) => moveProfile(p.id, at),
    );

  /** 拖动分组：放在另一个分组上半部分时插到它的上方，下半部分时插到下方。 */
  const dragGroup = (g: ProfileGroup, e: React.PointerEvent) =>
    startDrag<Extract<Drop, { kind: "group" }>>(
      e,
      g.id,
      (el, _x, y) => {
        const box = el.closest<HTMLElement>("[data-group-box]");
        const id = box?.dataset.groupBox;
        if (!box || !id || id === g.id) return null;
        const rect = box.getBoundingClientRect();
        return { kind: "group", id, after: y >= rect.top + rect.height / 2 };
      },
      (at) => moveGroup(g.id, at),
    );

  // ---------- 菜单 ----------

  const openMenu = (e: React.MouseEvent, items: MenuItem[]) => {
    e.preventDefault();
    e.stopPropagation();
    setMenu({ at: { x: e.clientX, y: e.clientY }, items });
  };

  const newGroupItem = (divider = false): MenuItem => ({
    label: t("dataManage.newGroup"),
    icon: <FolderPlus size={14} />,
    divider,
    onClick: () => setGroupEdit({ group: null, name: "" }),
  });

  const profileItems = (p: Profile): MenuItem[] => {
    const [src, dst] = ends(p, conns);
    const current = groupOf(p);
    const items: MenuItem[] = [
      { label: t("dataManage.run"), icon: <Play size={14} />, disabled: src === null || dst === null, onClick: () => open(p, true) },
      { label: t("dataManage.open"), icon: <ArrowRight size={14} />, onClick: () => open(p) },
      { label: t("dataManage.duplicate"), icon: <CopyPlus size={14} />, onClick: () => duplicate(p) },
      { label: t("obj.rename"), icon: <Pencil size={14} />, onClick: () => setRenaming({ p, name: p.name }) },
    ];
    if (kindGroups.length)
      items.push({
        label: t("dataManage.moveTo"),
        icon: <FolderInput size={14} />,
        divider: true,
        items: [
          ...kindGroups.map((g) => ({ label: g.name, checked: g.id === current, disabled: g.id === current, onClick: () => moveProfile(p.id, { kind: "into", group: g.id }) })),
          {
            label: t("dataManage.ungrouped"),
            checked: !current,
            disabled: !current,
            divider: true,
            onClick: () => moveProfile(p.id, { kind: "into", group: "" }),
          },
        ],
      });
    items.push({ label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => setDeleting(p) });
    return items;
  };

  const groupItems = (g: ProfileGroup): MenuItem[] => [
    { label: t("dataManage.renameGroup"), icon: <Pencil size={14} />, onClick: () => setGroupEdit({ group: g, name: g.name }) },
    { label: t("dataManage.deleteGroup"), icon: <Trash2 size={14} />, danger: true, onClick: () => setDeletingGroup(g) },
    newGroupItem(true),
  ];

  /** 页面空白处的右键菜单，输入框里保留系统菜单。 */
  const onPageMenu = (e: React.MouseEvent) => {
    if (!tool || (e.target as HTMLElement).closest("input, textarea")) return;
    openMenu(e, [newGroupItem(), { label: t("dataManage.new"), icon: <Plus size={14} />, onClick: () => create(tool) }]);
  };

  // ---------- 列表 ----------

  const row = (p: Profile) => {
    const [src, dst] = ends(p, conns);
    const missing = src === null || dst === null;
    const end = (label: string | null) => label ?? <span className="text-red-600 dark:text-red-400">{t("dataManage.connDeleted")}</span>;
    const Icon = TOOL[p.kind].Icon;
    return (
      <div
        key={p.id}
        data-profile={p.id}
        data-group={groupOf(p)}
        className={cx(
          "group flex items-center gap-3 px-4 py-2.5 select-none",
          !dragging && "cursor-pointer hover:bg-subtle/60",
          dragging === p.id && "opacity-50",
          dropAt?.kind === "row" && dropAt.id === p.id && (dropAt.after ? "shadow-[inset_0_-2px_0_var(--color-accent)]" : "shadow-[inset_0_2px_0_var(--color-accent)]"),
        )}
        onPointerDown={(e) => dragProfile(p, e)}
        onClick={() => !justDragged.current && open(p)}
        onContextMenu={(e) => openMenu(e, profileItems(p))}
      >
        <span className="shrink-0 text-muted">
          <Icon size={16} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5">
            <span className="truncate text-sm font-medium">{p.name}</span>
            {missing && (
              <span title={t("dataManage.connDeletedHint")}>
                <TriangleAlert size={13} className="shrink-0 text-amber-500" />
              </span>
            )}
          </div>
          <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-xs text-muted">
            <span className="truncate">{end(src)}</span>
            <ArrowRight size={12} className="shrink-0" />
            <span className="truncate">{end(dst)}</span>
          </div>
        </div>
        <span className="shrink-0 text-xs text-muted tabular-nums">{t("dataManage.updated", { time: formatDateTime(p.updatedAt) })}</span>
        <div className="flex shrink-0 items-center" onClick={(e) => e.stopPropagation()} onPointerDown={(e) => e.stopPropagation()}>
          <IconButton label={t("dataManage.run")} size="sm" disabled={missing} onClick={() => open(p, true)}>
            <Play size={14} />
          </IconButton>
          <Menu
            trigger={(toggle) => (
              <IconButton label={t("dataManage.more")} size="sm" onClick={toggle}>
                <Ellipsis size={15} />
              </IconButton>
            )}
            items={profileItems(p)}
          />
        </div>
      </div>
    );
  };

  /** 一个分组（group 为 null 时是未分组的配置）：外层带 data-group-box，拖动配置放在这里时进入这个分组。 */
  const section = (group: ProfileGroup | null, items: Profile[]) => {
    const id = group?.id ?? "";
    const into = dropAt?.kind === "into" && dropAt.group === id;
    const line = dropAt?.kind === "group" && dropAt.id === id ? (dropAt.after ? "after" : "before") : null;
    const expanded = searching || !group || !collapsed.has(id);
    const FolderIcon = expanded ? FolderOpen : Folder;
    const empty = (text: string) => <div className="px-4 py-3 text-center text-xs text-muted">{text}</div>;
    return (
      <div key={id || "-"} data-group-box={id} className={cx("relative", dragging === id && "opacity-50")}>
        {line && <div className={cx("pointer-events-none absolute inset-x-2 h-0.5 rounded-full bg-accent", line === "before" ? "-top-2" : "-bottom-2")} />}
        <Card className={cx("overflow-hidden", into && "ring-2 ring-accent")}>
          {group ? (
            <div
              className={cx("group flex items-center gap-2 px-4 py-2 select-none", !dragging && "cursor-pointer hover:bg-subtle/60")}
              onPointerDown={(e) => dragGroup(group, e)}
              onClick={() => !justDragged.current && !searching && toggleGroup(id)}
              onContextMenu={(e) => openMenu(e, groupItems(group))}
            >
              <ChevronRight size={14} className={cx("shrink-0 text-muted transition-transform", expanded && "rotate-90")} />
              <FolderIcon size={15} className="shrink-0 text-accent" />
              <span className="truncate text-sm font-semibold">{group.name}</span>
              <span className="text-xs text-muted tabular-nums">{items.length}</span>
              <div className="ml-auto flex shrink-0 items-center" onClick={(e) => e.stopPropagation()} onPointerDown={(e) => e.stopPropagation()}>
                <Menu
                  trigger={(toggle) => (
                    <IconButton label={t("dataManage.more")} size="sm" onClick={toggle}>
                      <Ellipsis size={15} />
                    </IconButton>
                  )}
                  items={groupItems(group)}
                />
              </div>
            </div>
          ) : (
            !!kindGroups.length && (
              <div className="flex items-center gap-2 px-4 py-2 select-none" onContextMenu={(e) => openMenu(e, [newGroupItem()])}>
                <span className="text-sm font-semibold text-muted">{t("dataManage.ungrouped")}</span>
                <span className="text-xs text-muted tabular-nums">{items.length}</span>
              </div>
            )
          )}
          {expanded &&
            (items.length ? (
              <div className={cx("divide-y divide-line", (group || kindGroups.length > 0) && "border-t border-line")}>{items.map(row)}</div>
            ) : (
              <div className="border-t border-line">{empty(t(group ? "dataManage.groupEmpty" : "dataManage.ungroupedEmpty"))}</div>
            ))}
        </Card>
      </div>
    );
  };

  let list: ReactNode;
  if (!profiles) list = null;
  else if (!ofKind.length && !kindGroups.length)
    list = (
      <Card>
        <Empty compact icon={<Bookmark size={20} />} title={t("profile.none")} desc={t("dataManage.noProfilesDesc")} />
      </Card>
    );
  else if (searching && !shown.length) list = <div className="px-1 py-6 text-center text-xs text-muted">{t("dataManage.noMatch")}</div>;
  else {
    const sections = kindGroups.map((g) => [g, shown.filter((p) => groupOf(p) === g.id)] as const).filter(([, items]) => !searching || items.length);
    const ungrouped = shown.filter((p) => !groupOf(p));
    list = (
      <div className={cx("flex flex-col gap-3", dragging && "cursor-grabbing")}>
        {sections.map(([g, items]) => section(g, items))}
        {(searching ? ungrouped.length > 0 : ungrouped.length > 0 || kindGroups.length > 0) && section(null, ungrouped)}
      </div>
    );
  }

  const runGroups = KINDS.filter((k) => runs?.some((r) => r.kind === k));
  const TitleIcon = tool ? TOOL[tool].Icon : ScrollText;
  return (
    <>
      <PageHeader
        title={
          <span className="flex items-center gap-2">
            <span className="text-accent">
              <TitleIcon size={18} />
            </span>
            {tool ? t(TOOL[tool].title) : t("dataManage.runs")}
          </span>
        }
        actions={
          <>
            {tool && (
              <Button size="sm" icon={<Plus size={13} />} onClick={() => create(tool)}>
                {t("dataManage.new")}
              </Button>
            )}
            {!tool && !!runs?.length && (
              <Button size="sm" variant="ghost" icon={<Trash2 size={13} />} onClick={() => setClearing(true)}>
                {t("dataManage.clearRuns")}
              </Button>
            )}
            <Button variant="ghost" icon={<ArrowLeft size={15} />} onClick={onBack}>
              {t("nav.main")}
            </Button>
          </>
        }
      />
      <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-8 [scrollbar-gutter:stable_both-edges]" onContextMenu={onPageMenu}>
        <div className="mx-auto flex max-w-4xl flex-col gap-6">
          <p className="text-sm leading-relaxed text-muted">{tool ? t(TOOL[tool].desc) : t("dataManage.runsDesc")}</p>

          {tool && <div className="flex flex-col gap-3">
            <div className="flex items-center gap-3 px-1">
              <h2 className="flex-1 text-sm font-semibold">{t("dataManage.profiles")}</h2>
              {!!ofKind.length && (
                <div className="relative w-56">
                  <Search size={14} className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
                  <Input className="pl-8" value={q} placeholder={t("dataManage.search")} onChange={(e) => setQ(e.target.value)} />
                </div>
              )}
            </div>
            {list}
          </div>}

          {!tool && (
            <div className="flex flex-col gap-6">
              {!runs ? null : !runs.length ? (
                <Card>
                  <Empty compact icon={<ScrollText size={20} />} title={t("dataManage.noRuns")} desc={t("dataManage.noRunsDesc")} />
                </Card>
              ) : (
                runGroups.map((k) => {
                  const items = runs.filter((r) => r.kind === k);
                  const RunIcon = TOOL[k].Icon;
                  return (
                    <section key={k}>
                      <h2 className="mb-1.5 flex items-center gap-1.5 px-1 text-sm font-semibold">
                        {t(TOOL[k].title)}
                        <span className="text-xs font-normal text-muted">{items.length}</span>
                      </h2>
                      <Card className="divide-y divide-line overflow-hidden">
                        {items.map((r) => (
                          <button key={r.id} className="flex w-full items-center gap-3 px-4 py-2.5 text-left hover:bg-subtle/60" onClick={() => viewLog(r.id)}>
                            <span className="shrink-0 text-muted">
                              <RunIcon size={16} />
                            </span>
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate text-sm font-medium">{r.profileName || t(TOOL[r.kind].title)}</span>
                                <span
                                  className={
                                    r.result === "success"
                                      ? "text-xs text-emerald-600 dark:text-emerald-400"
                                      : r.result === "failed"
                                        ? "text-xs text-red-600 dark:text-red-400"
                                        : "text-xs text-amber-600 dark:text-amber-400"
                                  }
                                >
                                  {t(`run.result.${r.result}`)}
                                </span>
                              </div>
                              <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-xs text-muted">
                                <span className="truncate">{r.source || "—"}</span>
                                <ArrowRight size={12} className="shrink-0" />
                                <span className="truncate">{r.target || "—"}</span>
                              </div>
                            </div>
                            <div className="shrink-0 text-right text-xs text-muted tabular-nums">
                              <div>{formatDateTime(r.startedAt)}</div>
                              <div>
                                {formatDuration(r.elapsedMs)} · {t("dataManage.rowsErrors", { rows: formatNumber(r.rows), errors: formatNumber(r.errors) })}
                              </div>
                            </div>
                          </button>
                        ))}
                      </Card>
                    </section>
                  );
                })
              )}
            </div>
          )}
        </div>
      </div>

      <Dialog
        open={!!renaming}
        onClose={() => setRenaming(null)}
        title={t("obj.rename")}
        footer={
          <>
            <Button onClick={() => setRenaming(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!renaming?.name.trim()} onClick={rename}>
              {t("common.save")}
            </Button>
          </>
        }
      >
        <Field label={t("profile.name")}>
          <Input
            autoFocus
            value={renaming?.name ?? ""}
            onChange={(e) => setRenaming((r) => r && { ...r, name: e.target.value })}
            onKeyDown={(e) => e.key === "Enter" && rename()}
          />
        </Field>
      </Dialog>
      <Confirm
        open={!!deleting}
        title={t("profile.delete")}
        message={t("profile.deleteMessage", { name: deleting?.name ?? "" })}
        danger
        onConfirm={remove}
        onClose={() => setDeleting(null)}
      />
      <Confirm
        open={clearing}
        title={t("dataManage.clearRunsTitle")}
        message={t("dataManage.clearRunsMessage")}
        danger
        confirmText={t("dataManage.clearRuns")}
        onConfirm={clearRuns}
        onClose={() => setClearing(false)}
      />
      <Dialog
        open={!!viewing}
        onClose={() => setViewing(null)}
        title={viewing ? `${t(TOOL[viewing.kind].title)} · ${viewing.profileName || t(`run.result.${viewing.result}`)}` : ""}
        width="max-w-3xl"
        divided
        footer={
          <>
            <Button onClick={() => setViewing(null)}>{t("common.close")}</Button>
            <Button variant="primary" disabled={!viewing?.log} onClick={saveLog}>
              {t("dataManage.saveLog")}
            </Button>
          </>
        }
      >
        {viewing?.log ? (
          <pre className="max-h-[60vh] max-w-full overflow-auto font-mono text-xs whitespace-pre">{viewing.log}</pre>
        ) : (
          <div className="text-sm text-muted">{t("dataManage.noLog")}</div>
        )}
      </Dialog>
      <Dialog
        open={!!groupEdit}
        onClose={() => setGroupEdit(null)}
        title={t(groupEdit?.group ? "dataManage.renameGroup" : "dataManage.newGroup")}
        footer={
          <>
            <Button onClick={() => setGroupEdit(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!groupEdit?.name.trim()} onClick={saveGroup}>
              {t("common.save")}
            </Button>
          </>
        }
      >
        <Field label={t("dataManage.groupName")}>
          <Input
            autoFocus
            value={groupEdit?.name ?? ""}
            onChange={(e) => setGroupEdit((g) => g && { ...g, name: e.target.value })}
            onKeyDown={(e) => e.key === "Enter" && saveGroup()}
          />
        </Field>
      </Dialog>
      <Confirm
        open={!!deletingGroup}
        title={t("dataManage.deleteGroup")}
        message={t("dataManage.deleteGroupMessage", { name: deletingGroup?.name ?? "" })}
        danger
        onConfirm={removeGroup}
        onClose={() => setDeletingGroup(null)}
      />
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
    </>
  );
}
