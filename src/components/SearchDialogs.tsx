import { Braces, Eraser, FileDown, FileUp, Loader2, Plug, Plus, RefreshCw, Settings2, Trash2, Unplug, Wrench } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { enc, notifySearchChanged, searchApi, searchStore, type AliasInfo, type IndexInfo, type SearchHit } from "../lib/search";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";
import { ExportDocs, ImportDocs, type DocExportTask } from "./SearchTransfer";
import { Button, Confirm, Dialog, Field, Input, Select, SwitchRow, TextArea, type MenuItem } from "./ui";

type IndexOpKind = "open" | "close" | "refresh" | "flush" | "clearCache";

/** 搜索引擎的修改对话框：索引、别名和文档。 */
export type SearchTask =
  | { type: "createIndex"; conn: ConnView }
  | { type: "deleteIndex"; conn: ConnView; index: string }
  | { type: "indexOp"; conn: ConnView; index: string; op: IndexOpKind }
  | { type: "forceMerge"; conn: ConnView; index: string }
  | { type: "emptyIndex"; conn: ConnView; index: string }
  | { type: "editSettings"; conn: ConnView; index: string }
  | { type: "editMapping"; conn: ConnView; index: string }
  | { type: "addAlias"; conn: ConnView; index?: string }
  | { type: "deleteAlias"; conn: ConnView; alias: AliasInfo }
  /** hit 为空时新建文档。 */
  | { type: "editDoc"; conn: ConnView; index: string; hit?: SearchHit; /** 文档原文，没有时用 hit 里的。 */ text?: string; onSaved?: (id: string) => void }
  | { type: "deleteDocs"; conn: ConnView; hits: SearchHit[]; onDone?: () => void }
  | ({ type: "exportDocs" } & DocExportTask)
  | { type: "importDocs"; conn: ConnView; index?: string; onDone?: () => void };

/** 索引名不能包含的字符，也不能以 -、_、+ 开头。 */
const BAD_INDEX = /[\\/*?"<>| ,#:A-Z]/;
export const indexNameError = (name: string): boolean => !name || name === "." || name === ".." || BAD_INDEX.test(name) || /^[-_+]/.test(name);

function parseJson(text: string): { ok: true; value: unknown } | { ok: false } {
  if (!text.trim()) return { ok: true, value: undefined };
  try {
    return { ok: true, value: JSON.parse(text) };
  } catch {
    return { ok: false };
  }
}

/** 写请求带上 refresh=wait_for，保存后刷新列表时能看到。 */
const docPath = (index: string, id: string | undefined, query: Record<string, string | number | undefined>) => {
  const q = Object.entries({ ...query, refresh: "wait_for" })
    .filter(([, v]) => v !== undefined && v !== "")
    .map(([k, v]) => `${k}=${encodeURIComponent(String(v))}`)
    .join("&");
  return `/${enc(index)}/_doc${id ? `/${enc(id)}` : ""}?${q}`;
};

export default function SearchDialog({ task, onClose }: { task: SearchTask | null; onClose: () => void }) {
  if (!task) return null;
  switch (task.type) {
    case "createIndex":
      return <CreateIndex task={task} onClose={onClose} />;
    case "deleteIndex":
      return <DeleteIndex task={task} onClose={onClose} />;
    case "indexOp":
      return <IndexOp task={task} onClose={onClose} />;
    case "forceMerge":
      return <ForceMerge task={task} onClose={onClose} />;
    case "emptyIndex":
      return <EmptyIndex task={task} onClose={onClose} />;
    case "editSettings":
      return <EditSettings task={task} onClose={onClose} />;
    case "editMapping":
      return <EditMapping task={task} onClose={onClose} />;
    case "addAlias":
      return <AddAlias task={task} onClose={onClose} />;
    case "deleteAlias":
      return <DeleteAlias task={task} onClose={onClose} />;
    case "editDoc":
      return <EditDoc task={task} onClose={onClose} />;
    case "deleteDocs":
      return <DeleteDocs task={task} onClose={onClose} />;
    case "exportDocs":
      return <ExportDocs task={task} onClose={onClose} />;
    case "importDocs":
      return <ImportDocs conn={task.conn} index={task.index} onClose={onClose} onDone={task.onDone} />;
  }
}

type Props<T extends SearchTask["type"]> = { task: Extract<SearchTask, { type: T }>; onClose: () => void };

/** 执行一次修改：成功后关闭对话框，失败时提示并留在对话框里。 */
function useSubmit(onClose: () => void) {
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const submit = async (fn: () => Promise<unknown>, ok?: string) => {
    if (busy) return;
    setBusy(true);
    try {
      await fn();
      if (ok) toast.success(ok);
      onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };
  return { busy, submit };
}

function Footer({ busy, onClose, onOk, okText, danger, disabled }: { busy: boolean; onClose: () => void; onOk: () => void; okText: ReactNode; danger?: boolean; disabled?: boolean }) {
  const { t } = useI18n();
  return (
    <>
      <Button onClick={onClose} disabled={busy}>
        {t("common.cancel")}
      </Button>
      <Button
        variant={danger ? "danger" : "primary"}
        icon={busy ? <Loader2 size={14} className="animate-spin" /> : undefined}
        disabled={busy || disabled}
        onClick={onOk}
      >
        {okText}
      </Button>
    </>
  );
}

function CreateIndex({ task, onClose }: Props<"createIndex">) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const [name, setName] = useState("");
  const [shards, setShards] = useState("1");
  const [replicas, setReplicas] = useState("1");
  const [mappings, setMappings] = useState("");
  const [errors, setErrors] = useState<Record<string, string>>({});

  const ok = () => {
    const e: Record<string, string> = {};
    const n = name.trim();
    if (indexNameError(n)) e.name = t("search.index.nameInvalid");
    if (!/^\d+$/.test(shards) || Number(shards) < 1) e.shards = t("search.index.numberInvalid");
    if (!/^\d+$/.test(replicas)) e.replicas = t("search.index.numberInvalid");
    const m = parseJson(mappings);
    if (!m.ok) e.mappings = t("err.searchBodyInvalid");
    setErrors(e);
    if (Object.keys(e).length || !m.ok) return;
    const body: Record<string, unknown> = { settings: { number_of_shards: Number(shards), number_of_replicas: Number(replicas) } };
    if (m.value !== undefined) body.mappings = m.value;
    submit(async () => {
      await searchApi.exec(task.conn.id, "PUT", `/${enc(n)}`, body);
      notifySearchChanged(task.conn.id);
    }, t("search.index.created", { name: n }));
  };

  return (
    <Dialog open onClose={busy ? undefined : onClose} title={t("search.index.create")} width="max-w-lg" footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("search.create")} />}>
      <div className="flex flex-col gap-3">
        <Field label={t("search.index.name")} error={errors.name} hint={t("search.index.nameHint")}>
          <Input mono autoFocus value={name} invalid={!!errors.name} onChange={(e) => setName(e.target.value)} />
        </Field>
        <div className="flex gap-3">
          <Field label={t("search.index.shards")} error={errors.shards} className="flex-1">
            <Input mono value={shards} invalid={!!errors.shards} onChange={(e) => setShards(e.target.value)} />
          </Field>
          <Field label={t("search.index.replicas")} error={errors.replicas} className="flex-1">
            <Input mono value={replicas} invalid={!!errors.replicas} onChange={(e) => setReplicas(e.target.value)} />
          </Field>
        </div>
        <Field label={t("search.index.mappings")} error={errors.mappings} hint={t("search.index.mappingsHint")}>
          <TextArea
            rows={8}
            className="font-mono text-[13px]"
            placeholder={'{\n  "properties": {\n    "title": { "type": "text" }\n  }\n}'}
            value={mappings}
            invalid={!!errors.mappings}
            onChange={(e) => setMappings(e.target.value)}
          />
        </Field>
      </div>
    </Dialog>
  );
}

/** 删除索引要输入索引名确认。 */
function DeleteIndex({ task, onClose }: Props<"deleteIndex">) {
  const { t, tx } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const [typed, setTyped] = useState("");
  const ok = () =>
    submit(async () => {
      await searchApi.exec(task.conn.id, "DELETE", `/${enc(task.index)}`);
      notifySearchChanged(task.conn.id);
    }, t("search.index.deleted", { name: task.index }));
  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={t("search.index.delete")}
      footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("common.delete")} danger disabled={typed !== task.index} />}
    >
      <div className="flex flex-col gap-3 text-sm">
        <p>{tx("search.index.deleteMessage", { name: <span className="font-mono font-medium text-ink">{task.index}</span> })}</p>
        <Field label={t("search.index.typeName")}>
          <Input mono autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} onKeyDown={(e) => e.key === "Enter" && typed === task.index && ok()} />
        </Field>
      </div>
    </Dialog>
  );
}

const OP_PATH: Record<IndexOpKind, string> = { open: "_open", close: "_close", refresh: "_refresh", flush: "_flush", clearCache: "_cache/clear" };

/** 索引的修改菜单，对象树和索引列表共用。 */
export function indexMenu(t: ReturnType<typeof useI18n>["t"], conn: ConnView, ix: IndexInfo, setTask: (task: SearchTask) => void): MenuItem[] {
  const ro = !!conn.readOnly;
  const closed = ix.status === "close";
  const index = ix.name;
  const op = (op: IndexOpKind) => () => setTask({ type: "indexOp", conn, index, op });
  return [
    { label: t("search.alias.add"), icon: <Plus size={14} />, divider: true, disabled: ro, onClick: () => setTask({ type: "addAlias", conn, index }) },
    { label: t("search.index.settings"), icon: <Settings2 size={14} />, onClick: () => setTask({ type: "editSettings", conn, index }) },
    { label: t("search.index.mapping"), icon: <Braces size={14} />, disabled: closed, onClick: () => setTask({ type: "editMapping", conn, index }) },
    closed
      ? { label: t("search.index.openIndex"), icon: <Plug size={14} />, divider: true, disabled: ro, onClick: op("open") }
      : { label: t("search.index.closeIndex"), icon: <Unplug size={14} />, divider: true, disabled: ro, onClick: op("close") },
    { label: t("search.index.refreshIndex"), icon: <RefreshCw size={14} />, disabled: ro || closed, onClick: op("refresh") },
    {
      label: t("search.index.maintain"),
      icon: <Wrench size={14} />,
      disabled: ro || closed,
      items: [
        { label: t("search.index.flushIndex"), onClick: op("flush") },
        { label: t("search.index.forceMerge"), onClick: () => setTask({ type: "forceMerge", conn, index }) },
        { label: t("search.index.clearCache"), onClick: op("clearCache") },
      ],
    },
    { label: t("search.transfer.export"), icon: <FileDown size={14} />, divider: true, disabled: closed, onClick: () => setTask({ type: "exportDocs", conn, index }) },
    { label: t("search.transfer.import"), icon: <FileUp size={14} />, disabled: ro || closed, onClick: () => setTask({ type: "importDocs", conn, index }) },
    { label: t("search.index.empty"), icon: <Eraser size={14} />, divider: true, danger: true, disabled: ro || closed, onClick: () => setTask({ type: "emptyIndex", conn, index }) },
    { label: t("search.index.delete"), icon: <Trash2 size={14} />, danger: true, disabled: ro, onClick: () => setTask({ type: "deleteIndex", conn, index }) },
  ];
}

/** 打开、刷新、flush 和清缓存直接执行，关闭索引先确认。 */
function IndexOp({ task, onClose }: Props<"indexOp">) {
  const { t } = useI18n();
  const toast = useToast();
  const run = async () => {
    try {
      await searchApi.exec(task.conn.id, "POST", `/${enc(task.index)}/${OP_PATH[task.op]}`);
      toast.success(t(`search.index.${task.op}Done`, { name: task.index }));
      if (task.op === "open" || task.op === "close") notifySearchChanged(task.conn.id);
      else searchStore.loadIndices(task.conn.id, true).catch(() => {});
    } catch (e) {
      toast.error(e);
    }
  };
  useEffect(() => {
    if (task.op === "close") return;
    run();
    onClose();
  }, []);
  if (task.op !== "close") return null;
  return (
    <Confirm
      open
      title={t("search.index.closeIndex")}
      message={t("search.index.closeMessage", { name: task.index })}
      confirmText={t("search.index.closeIndex")}
      danger
      onConfirm={run}
      onClose={onClose}
    />
  );
}

/** 合并段可能执行很久：关闭对话框后在后台等待，完成时提示。 */
function ForceMerge({ task, onClose }: Props<"forceMerge">) {
  const { t } = useI18n();
  const toast = useToast();
  const [segments, setSegments] = useState("1");
  const [expunge, setExpunge] = useState(false);
  const [flush, setFlush] = useState(true);
  const [error, setError] = useState("");
  const ok = () => {
    const n = segments.trim();
    if (!expunge && n && (!/^\d+$/.test(n) || Number(n) < 1)) return setError(t("search.index.numberInvalid"));
    const q = expunge ? "only_expunge_deletes=true" : n ? `max_num_segments=${n}` : "";
    const path = `/${enc(task.index)}/_forcemerge?${[q, flush ? "" : "flush=false"].filter(Boolean).join("&")}`;
    onClose();
    toast.info(t("search.index.forceMergeStarted", { name: task.index }));
    searchApi
      .exec(task.conn.id, "POST", path)
      .then(() => {
        toast.success(t("search.index.forceMergeDone", { name: task.index }));
        searchStore.loadIndices(task.conn.id, true).catch(() => {});
      })
      .catch(toast.error);
  };
  return (
    <Dialog open onClose={onClose} title={t("search.index.forceMerge")} footer={<Footer busy={false} onClose={onClose} onOk={ok} okText={t("search.index.forceMergeRun")} />}>
      <div className="flex flex-col gap-3">
        <p className="text-sm text-muted">{t("search.index.forceMergeDesc", { name: task.index })}</p>
        <Field label={t("search.index.maxSegments")} error={error} hint={t("search.index.maxSegmentsHint")}>
          <Input mono autoFocus value={segments} disabled={expunge} invalid={!!error} onChange={(e) => setSegments(e.target.value)} />
        </Field>
        <SwitchRow title={t("search.index.expungeDeletes")} desc={t("search.index.expungeDeletesDesc")} checked={expunge} onChange={setExpunge} />
        <SwitchRow title={t("search.index.flushAfter")} checked={flush} onChange={setFlush} />
      </div>
    </Dialog>
  );
}

/** 清空索引：按条件删除全部文档，保留映射和设置。要输入索引名确认。 */
function EmptyIndex({ task, onClose }: Props<"emptyIndex">) {
  const { t, tx } = useI18n();
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const [typed, setTyped] = useState("");
  const ok = async () => {
    if (busy || typed !== task.index) return;
    setBusy(true);
    try {
      const r = await searchApi.exec<{ deleted?: number; failures?: unknown[] }>(
        task.conn.id,
        "POST",
        `/${enc(task.index)}/_delete_by_query?conflicts=proceed&refresh=true`,
        { query: { match_all: {} } },
      );
      toast.success(t("search.index.emptied", { name: task.index, count: r?.deleted ?? 0 }));
      searchStore.loadIndices(task.conn.id, true).catch(() => {});
      onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={t("search.index.empty")}
      footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("search.index.empty")} danger disabled={typed !== task.index} />}
    >
      <div className="flex flex-col gap-3 text-sm">
        <p>{tx("search.index.emptyMessage", { name: <span className="font-mono font-medium text-ink">{task.index}</span> })}</p>
        <Field label={t("search.index.typeName")}>
          <Input mono autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} onKeyDown={(e) => e.key === "Enter" && ok()} />
        </Field>
      </div>
    </Dialog>
  );
}

/** 不能修改、也不需要显示的设置（前缀以 . 结尾）。 */
const FIXED_SETTINGS = [
  "index.uuid",
  "index.creation_date",
  "index.provided_name",
  "index.version.",
  "index.number_of_shards",
  "index.history.uuid",
  "index.resize.",
  "index.routing.allocation.initial_recovery.",
  "index.verified_before_close",
  "index.routing_partition_size",
  "index.soft_deletes.enabled",
];
const isFixedSetting = (k: string) => FIXED_SETTINGS.some((p) => (p.endsWith(".") ? k.startsWith(p) : k === p));

/** 读出索引的 JSON（设置或映射），失败时提示并关闭对话框。 */
function useIndexJson<T>(task: { conn: ConnView; index: string }, path: string, pick: (v: Record<string, T>) => T | undefined, onClose: () => void) {
  const toast = useToast();
  const [value, setValue] = useState<T | null>(null);
  useEffect(() => {
    searchApi
      .get<Record<string, T>>(task.conn.id, path)
      .then((v) => setValue(pick(v) ?? null))
      .catch((e) => {
        toast.error(e);
        onClose();
      });
  }, []);
  return value;
}

/** 修改索引设置：只提交改过的项，删掉的项恢复默认值。 */
function EditSettings({ task, onClose }: Props<"editSettings">) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const ro = !!task.conn.readOnly;
  const loaded = useIndexJson<{ settings: Record<string, unknown> }>(task, `/${enc(task.index)}/_settings?flat_settings=true`, (v) => v[task.index] ?? Object.values(v)[0], onClose);
  const [orig, setOrig] = useState<Record<string, unknown> | null>(null);
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  useEffect(() => {
    if (!loaded) return;
    const o = Object.fromEntries(
      Object.entries(loaded.settings ?? {})
        .filter(([k]) => !isFixedSetting(k))
        .sort(([a], [b]) => a.localeCompare(b)),
    );
    setOrig(o);
    setText(JSON.stringify(o, null, 2));
  }, [loaded]);
  const ok = () => {
    if (!orig) return;
    const v = parseJson(text);
    if (!v.ok || typeof v.value !== "object" || v.value === null || Array.isArray(v.value)) return setError(t("err.searchBodyInvalid"));
    setError("");
    const next = v.value as Record<string, unknown>;
    const changed: Record<string, unknown> = {};
    for (const [k, x] of Object.entries(next)) if (JSON.stringify(x) !== JSON.stringify(orig[k])) changed[k] = x;
    for (const k of Object.keys(orig)) if (!(k in next)) changed[k] = null;
    if (!Object.keys(changed).length) return onClose();
    submit(async () => {
      await searchApi.exec(task.conn.id, "PUT", `/${enc(task.index)}/_settings`, changed);
      notifySearchChanged(task.conn.id);
    }, t("search.index.settingsSaved", { name: task.index }));
  };
  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={t("search.index.settingsTitle", { name: task.index })}
      width="max-w-2xl"
      footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("common.save")} disabled={!orig || ro} />}
    >
      {!orig ? (
        <Loading />
      ) : (
        <Field label={t("search.index.settings")} error={error} hint={t("search.index.settingsHint")}>
          <TextArea rows={20} autoFocus className="font-mono text-[13px]" value={text} readOnly={ro} invalid={!!error} onChange={(e) => setText(e.target.value)} />
        </Field>
      )}
    </Dialog>
  );
}

/** 修改映射：提交整个映射，服务器合并新增的字段和可以修改的参数，已有字段的类型不能改。 */
function EditMapping({ task, onClose }: Props<"editMapping">) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const ro = !!task.conn.readOnly;
  const loaded = useIndexJson<{ mappings: unknown }>(task, `/${enc(task.index)}/_mapping`, (v) => v[task.index] ?? Object.values(v)[0], onClose);
  const [orig, setOrig] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  useEffect(() => {
    if (!loaded) return;
    const s = JSON.stringify(loaded.mappings ?? {}, null, 2);
    setOrig(s);
    setText(s);
  }, [loaded]);
  const ok = () => {
    const v = parseJson(text);
    if (!v.ok || typeof v.value !== "object" || v.value === null || Array.isArray(v.value)) return setError(t("err.searchBodyInvalid"));
    setError("");
    if (JSON.stringify(v.value, null, 2) === orig) return onClose();
    submit(async () => {
      await searchApi.exec(task.conn.id, "PUT", `/${enc(task.index)}/_mapping`, v.value);
      notifySearchChanged(task.conn.id);
    }, t("search.index.mappingSaved", { name: task.index }));
  };
  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={t("search.index.mappingTitle", { name: task.index })}
      width="max-w-2xl"
      footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("common.save")} disabled={orig === null || ro} />}
    >
      {orig === null ? (
        <Loading />
      ) : (
        <Field label={t("search.index.mapping")} error={error} hint={t("search.index.mappingHint")}>
          <TextArea rows={22} autoFocus className="font-mono text-[13px]" value={text} readOnly={ro} invalid={!!error} onChange={(e) => setText(e.target.value)} />
        </Field>
      )}
    </Dialog>
  );
}

function Loading() {
  const { t } = useI18n();
  return (
    <div className="flex items-center justify-center gap-2 py-16 text-xs text-muted">
      <Loader2 size={14} className="animate-spin" />
      {t("common.loading")}
    </div>
  );
}

function AddAlias({ task, onClose }: Props<"addAlias">) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const list = searchStore.get().lists[task.conn.id];
  const [index, setIndex] = useState(task.index ?? "");
  const [alias, setAlias] = useState("");
  const [filter, setFilter] = useState("");
  const [write, setWrite] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const ok = () => {
    const e: Record<string, string> = {};
    if (!index.trim()) e.index = t("search.alias.indexRequired");
    if (indexNameError(alias.trim())) e.alias = t("search.index.nameInvalid");
    const f = parseJson(filter);
    if (!f.ok) e.filter = t("err.searchBodyInvalid");
    setErrors(e);
    if (Object.keys(e).length || !f.ok) return;
    const add: Record<string, unknown> = { index: index.trim(), alias: alias.trim() };
    if (f.value !== undefined) add.filter = f.value;
    if (write) add.is_write_index = true;
    submit(async () => {
      await searchApi.exec(task.conn.id, "POST", "/_aliases", { actions: [{ add }] });
      notifySearchChanged(task.conn.id);
    }, t("search.alias.added", { name: alias.trim() }));
  };
  return (
    <Dialog open onClose={busy ? undefined : onClose} title={t("search.alias.add")} width="max-w-lg" footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("common.confirm")} />}>
      <div className="flex flex-col gap-3">
        <Field label={t("search.alias.index")} error={errors.index} hint={t("search.alias.indexHint")}>
          {list && !task.index ? (
            <Select
              value={index}
              placeholder={t("search.alias.pickIndex")}
              searchPlaceholder={t("search.indices.filter")}
              options={list.indices.map((i) => ({ value: i.name, label: i.name }))}
              onChange={setIndex}
            />
          ) : (
            <Input mono value={index} invalid={!!errors.index} onChange={(e) => setIndex(e.target.value)} />
          )}
        </Field>
        <Field label={t("search.alias.name")} error={errors.alias}>
          <Input mono autoFocus value={alias} invalid={!!errors.alias} onChange={(e) => setAlias(e.target.value)} />
        </Field>
        <Field label={t("search.alias.filter")} error={errors.filter} hint={t("search.alias.filterHint")}>
          <TextArea rows={4} className="font-mono text-[13px]" placeholder={'{ "term": { "user": "kimchy" } }'} value={filter} invalid={!!errors.filter} onChange={(e) => setFilter(e.target.value)} />
        </Field>
        <SwitchRow title={t("search.alias.writeIndex")} desc={t("search.alias.writeIndexDesc")} checked={write} onChange={setWrite} />
      </div>
    </Dialog>
  );
}

function DeleteAlias({ task, onClose }: Props<"deleteAlias">) {
  const { t } = useI18n();
  const toast = useToast();
  const { alias } = task;
  return (
    <Confirm
      open
      title={t("search.alias.delete")}
      message={t("search.alias.deleteMessage", { name: alias.name, indices: alias.indices.join(", ") })}
      confirmText={t("common.delete")}
      danger
      onConfirm={async () => {
        try {
          await searchApi.exec(task.conn.id, "POST", "/_aliases", { actions: [{ remove: { indices: alias.indices, alias: alias.name } }] });
          toast.success(t("search.alias.deleted", { name: alias.name }));
          notifySearchChanged(task.conn.id);
        } catch (e) {
          toast.error(e);
        }
      }}
      onClose={onClose}
    />
  );
}

/** 新建或修改文档。修改时带上打开时的 _seq_no 和 _primary_term，期间被别人改过时保存会失败。 */
function EditDoc({ task, onClose }: Props<"editDoc">) {
  const { t } = useI18n();
  const { busy, submit } = useSubmit(onClose);
  const hit = task.hit;
  const [id, setId] = useState(hit?._id ?? "");
  const [routing, setRouting] = useState(hit?._routing ?? "");
  const [text, setText] = useState(() => task.text ?? JSON.stringify(hit?._source ?? {}, null, 2));
  const [error, setError] = useState("");
  const ok = () => {
    const v = parseJson(text);
    if (!v.ok || typeof v.value !== "object" || v.value === null || Array.isArray(v.value)) return setError(t("search.doc.sourceInvalid"));
    setError("");
    const index = hit?._index ?? task.index;
    submit(async () => {
      const query = {
        routing: routing.trim() || undefined,
        if_seq_no: hit?._seq_no,
        if_primary_term: hit?._primary_term,
        // 新建时 ID 已经存在就报错，不覆盖原来的文档。
        op_type: !hit && id.trim() ? "create" : undefined,
      };
      const r = await searchApi.execText<{ _id?: string }>(task.conn.id, id.trim() ? "PUT" : "POST", docPath(index, id.trim() || undefined, query), text);
      task.onSaved?.(r?._id ?? id.trim());
    }, t(hit ? "search.doc.saved" : "search.doc.created"));
  };
  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={hit ? t("search.doc.editTitle", { id: hit._id }) : t("search.doc.newTitle", { index: task.index })}
      width="max-w-2xl"
      divided
      footer={<Footer busy={busy} onClose={onClose} onOk={ok} okText={t("common.save")} />}
    >
      <div className="flex flex-col gap-3">
        <div className="flex gap-3">
          <Field label="_id" hint={hit ? undefined : t("search.doc.idHint")} className="flex-1">
            <Input mono value={id} disabled={!!hit} onChange={(e) => setId(e.target.value)} />
          </Field>
          <Field label="_routing" className="w-48">
            <Input mono value={routing} disabled={!!hit} onChange={(e) => setRouting(e.target.value)} />
          </Field>
        </div>
        <Field label="_source" error={error}>
          <TextArea rows={18} autoFocus className="font-mono text-[13px]" value={text} invalid={!!error} onChange={(e) => setText(e.target.value)} />
        </Field>
      </div>
    </Dialog>
  );
}

function DeleteDocs({ task, onClose }: Props<"deleteDocs">) {
  const { t } = useI18n();
  const toast = useToast();
  const { hits } = task;
  return (
    <Confirm
      open
      title={t("search.doc.delete")}
      message={hits.length === 1 ? t("search.doc.deleteOne", { id: hits[0]._id }) : t("search.doc.deleteMany", { count: hits.length })}
      confirmText={t("common.delete")}
      danger
      onConfirm={async () => {
        let done = 0;
        try {
          for (const h of hits) {
            await searchApi.exec(task.conn.id, "DELETE", docPath(h._index, h._id, { routing: h._routing, if_seq_no: h._seq_no, if_primary_term: h._primary_term }));
            done++;
          }
          toast.success(t("search.doc.deleted", { count: done }));
        } catch (e) {
          toast.error(e);
        } finally {
          if (done) task.onDone?.();
        }
      }}
      onClose={onClose}
    />
  );
}
