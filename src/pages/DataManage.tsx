import { ArrowLeft, ArrowRight, ArrowRightLeft, Bookmark, CopyPlus, DatabaseZap, Ellipsis, GitCompareArrows, Pencil, Play, Plus, ScrollText, Search, Trash2, TriangleAlert } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useObjectActions, type ObjTarget } from "../components/ObjectActions";
import PageHeader from "../components/PageHeader";
import { endpointText } from "../components/TransferWizard";
import { Button, Card, Confirm, cx, Dialog, Empty, Field, IconButton, Input, Menu } from "../components/ui";
import { profileApi, runLogApi, syncApi } from "../lib/api";
import { fileName, fileStamp, formatDateTime, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useConns, useToast } from "../lib/store";
import type { ConnView, DataSyncConfig, Profile, RunLog, SchemaSyncConfig, TransferEndpoint, TransferReq } from "../lib/types";

type Kind = Profile["kind"];

const KINDS: Kind[] = ["transfer", "structureSync", "dataSync"];

const DRAG_THRESHOLD = 4;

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

  useEffect(() => {
    const load = () => profileApi.listAll().then(setProfiles).catch(toast.error);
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
  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    return ofKind.filter((p) => !s || p.name.toLowerCase().includes(s));
  }, [ofKind, q]);

  // ---------- 拖动排序 ----------

  const [dragging, setDragging] = useState<string | null>(null);
  const [dropAt, setDropAt] = useState<{ id: string; after: boolean } | null>(null);
  /** 拖动结束后紧接着的 click 不打开配置。 */
  const justDragged = useRef(false);

  /** 先改本地顺序，拖动时界面不闪动；保存后按后端的结果重新读取。 */
  const reorder = async (ids: string[]) => {
    const rank = new Map(ids.map((id, i) => [id, i]));
    setProfiles((list) => list && [...list].sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity)));
    try {
      await profileApi.reorder(ids);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 按下鼠标后移动超过阈值开始拖动，松开时放下，Esc 取消。搜索时不能拖动。 */
  const startDrag = (p: Profile, e: React.PointerEvent) => {
    if (e.button !== 0 || q.trim()) return;
    const order = ofKind.map((x) => x.id);
    const sx = e.clientX;
    const sy = e.clientY;
    let active = false;
    let at: { id: string; after: boolean } | null = null;
    const target = (x: number, y: number) => {
      const row = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-profile]");
      const id = row?.dataset.profile;
      if (!row || !id || id === p.id || !order.includes(id)) return null;
      const rect = row.getBoundingClientRect();
      return { id, after: y >= rect.top + rect.height / 2 };
    };
    const onMove = (ev: PointerEvent) => {
      if (!active) {
        if (Math.abs(ev.clientX - sx) + Math.abs(ev.clientY - sy) < DRAG_THRESHOLD) return;
        active = true;
        setDragging(p.id);
      }
      at = target(ev.clientX, ev.clientY);
      setDropAt(at);
    };
    const end = (commit: boolean) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("keydown", onKey);
      if (active) {
        justDragged.current = true;
        setTimeout(() => (justDragged.current = false));
        if (commit && at) {
          const ids = order.filter((id) => id !== p.id);
          ids.splice(ids.indexOf(at.id) + (at.after ? 1 : 0), 0, p.id);
          if (ids.some((id, i) => id !== order[i])) reorder(ids);
        }
      }
      setDragging(null);
      setDropAt(null);
    };
    const onUp = () => end(true);
    const onKey = (ev: KeyboardEvent) => ev.key === "Escape" && end(false);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("keydown", onKey);
  };
  let list: ReactNode;
  if (!profiles) list = null;
  else if (!ofKind.length)
    list = (
      <Card>
        <Empty compact icon={<Bookmark size={20} />} title={t("profile.none")} desc={t("dataManage.noProfilesDesc")} />
      </Card>
    );
  else if (!shown.length) list = <div className="px-1 py-6 text-center text-xs text-muted">{t("dataManage.noMatch")}</div>;
  else
    list = (
      <Card className={cx("divide-y divide-line overflow-hidden", dragging && "cursor-grabbing")}>
        {shown.map((p) => {
          const [src, dst] = ends(p, conns);
          const missing = src === null || dst === null;
          const end = (label: string | null) => label ?? <span className="text-red-600 dark:text-red-400">{t("dataManage.connDeleted")}</span>;
          const Icon = TOOL[p.kind].Icon;
          return (
            <div
              key={p.id}
              data-profile={p.id}
              className={cx(
                "group flex items-center gap-3 px-4 py-2.5 select-none",
                !dragging && "cursor-pointer hover:bg-subtle/60",
                dragging === p.id && "opacity-50",
                dropAt?.id === p.id && (dropAt.after ? "shadow-[inset_0_-2px_0_var(--color-accent)]" : "shadow-[inset_0_2px_0_var(--color-accent)]"),
              )}
              onPointerDown={(e) => startDrag(p, e)}
              onClick={() => !justDragged.current && open(p)}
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
                      items={[
                        { label: t("dataManage.run"), icon: <Play size={14} />, disabled: missing, onClick: () => open(p, true) },
                        { label: t("dataManage.open"), icon: <ArrowRight size={14} />, onClick: () => open(p) },
                        { label: t("dataManage.duplicate"), icon: <CopyPlus size={14} />, onClick: () => duplicate(p) },
                        { label: t("obj.rename"), icon: <Pencil size={14} />, onClick: () => setRenaming({ p, name: p.name }) },
                        { label: t("profile.delete"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => setDeleting(p) },
                      ]}
                    />
                  </div>
                </div>
              );
            })}
      </Card>
    );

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
      <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-8 [scrollbar-gutter:stable_both-edges]">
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
    </>
  );
}
