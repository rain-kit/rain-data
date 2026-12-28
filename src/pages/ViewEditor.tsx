import { AlertTriangle, Check, Loader2, Lock, Play, Square, WandSparkles } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { formatScript } from "../lib/sqlFormat";
import ConnFlags from "../components/ConnFlags";
import { useObjectActions } from "../components/ObjectActions";
import { ResizeHandle, useStoredSize, type SizeSpec } from "../components/Resizer";
import ResultGrid from "../components/ResultGrid";
import SqlEditor, { SqlViewer, type SqlEditorHandle } from "../components/SqlEditor";
import { Button, Confirm, Field, IconButton, Input, Segmented, Select } from "../components/ui";
import { errorMessage, tabApi, viewApi } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, isHotkey, useKeymap, withHotkey } from "../lib/keys";
import { isRelation } from "../lib/objects";
import { isCancelled, useTabSession } from "../lib/session";
import { useSettings, useToast } from "../lib/store";
import type { ApiErrorBody, ConnView, PageResult, ViewDef } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  /** 为空时新建视图。 */
  view: string;
  onDirty: (dirty: boolean) => void;
  /** 保存后的视图名（新建或改名）。 */
  onSaved: (name: string) => void;
}

const PANEL: SizeSpec = { key: "view.panel", initial: 0.4, min: 0.15, max: 0.8 };
const newView = (): ViewDef => ({ name: "", columns: "", definition: "SELECT\n  ", algorithm: "", definer: "", security: "", checkOption: "" });

/** 出错位置标到所在的单词结尾。 */
function wordEnd(doc: string, from: number) {
  let to = from;
  while (to < doc.length && /[\w$.`"]/.test(doc[to])) to++;
  return Math.max(to, from + 1);
}

/** 视图编辑器：名称和选项、定义查询，预览查询结果和保存要执行的语句。 */
export default function ViewEditor({ conn, database, schema, view, onDirty, onSaved }: Props) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const db = useDb();
  const actions = useObjectActions();
  const { settings } = useSettings();
  const session = useTabSession(conn.id, database);
  const caps = conn.caps;
  const ro = !!conn.readOnly;
  const editor = useRef<SqlEditorHandle>(null);
  const [original, setOriginal] = useState<ViewDef | null>(null);
  const [initial, setInitial] = useState<ViewDef | null>(null);
  const [def, setDef] = useState<ViewDef | null>(null);
  /** 重新读取后加一，让编辑器用新的定义重建。 */
  const [version, setVersion] = useState(0);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [sub, setSub] = useState<"result" | "sql">("result");
  const [result, setResult] = useState<PageResult | { error: ApiErrorBody } | null>(null);
  const [running, setRunning] = useState(false);
  const [sql, setSql] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [height, setHeight, commitHeight] = useStoredSize(PANEL);
  const sid = useRef<string | null>(null);

  const defRef = useRef(def);
  defRef.current = def;
  /** saved 是刚保存的定义：保存期间又改过时保留新的内容。 */
  const load = async (name: string, saved?: ViewDef) => {
    try {
      await db.open(conn.id);
      const d = name ? await viewApi.load(conn.id, database, schema, name) : null;
      const init = d ?? newView();
      setOriginal(d);
      setInitial(init);
      if (saved && defRef.current !== saved) return;
      setDef(init);
      setVersion((v) => v + 1);
      setLoadError(null);
    } catch (e) {
      setLoadError(errorMessage(e));
    }
  };

  useEffect(() => {
    void load(view).then(() => db.loadObjects(conn.id, database, schema, false, true));
  }, [conn.id, database, schema]);

  const defKey = JSON.stringify(def);
  const dirty = !!def && defKey !== JSON.stringify(initial);
  useEffect(() => onDirty(dirty), [dirty]);

  useEffect(() => {
    if (sub !== "sql" || !def) return;
    let stale = false;
    const timer = setTimeout(() => {
      viewApi.sql(conn.id, { database, schema, original, view: def }).then(
        (s) => !stale && setSql({ sql: s }),
        (e) => !stale && setSql({ error: errorMessage(e) }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [sub, defKey]);

  const objects = db.objects[cacheKey(conn.id, database, schema)];
  const tables = useMemo(() => Object.fromEntries((objects ?? []).filter((o) => isRelation(o.kind)).map((o) => [o.name, [] as string[]])), [objects]);

  const set = (patch: Partial<ViewDef>) => setDef((d) => d && { ...d, ...patch });

  const preview = async () => {
    const text = editor.current?.view()?.state.doc.toString() ?? def?.definition ?? "";
    if (running || !text.trim()) return;
    editor.current?.markError(null);
    setSub("result");
    setRunning(true);
    try {
      const limit = settings?.data.pageSize ?? 200;
      const r = await session.call((id) => {
        sid.current = id;
        return tabApi.preview(id, text, limit);
      });
      setResult(r);
    } catch (e) {
      if (isCancelled(e)) return;
      const err = e as ApiErrorBody;
      setResult({ error: err });
      if (err.position !== undefined) editor.current?.markError({ from: err.position, to: wordEnd(text, err.position) });
    } finally {
      setRunning(false);
    }
  };
  const cancel = () => sid.current && tabApi.cancel(sid.current).catch(toast.error);

  const formatSql = async () => {
    const v = editor.current?.view();
    if (!v) return;
    const before = v.state.doc;
    try {
      const out = await formatScript(before.toString(), conn.kind);
      if (!v.state.doc.eq(before)) return;
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: out } });
    } catch (e) {
      toast.error(t("query.formatFailed", { cause: e instanceof Error ? e.message.split("\n")[0] : String(e) }));
    }
    v.focus();
  };

  const requestSave = () => {
    if (!dirty || ro || saving) return;
    if (conn.production) setConfirm(true);
    else save();
  };
  const save = async () => {
    if (!def) return;
    setSaving(true);
    try {
      const r = await viewApi.save(conn.id, { database, schema, original, view: def });
      toast.success(t("view.saved", { time: formatDuration(r.elapsedMs) }));
      const name = def.name.trim();
      onSaved(name);
      actions.notify({ conn, database, schema }, original && original.name !== name ? { type: "rename", name: original.name, to: name } : null);
      await load(name, def);
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const saveRef = useRef(requestSave);
  saveRef.current = requestSave;
  // 编辑器里按的已经由编辑器处理。
  const onKey = (e: React.KeyboardEvent) => {
    if (!e.defaultPrevented && isHotkey(e, km, "save")) {
      e.preventDefault();
      saveRef.current();
    }
  };

  if (loadError && !def)
    return <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{loadError}</div>;
  if (!def)
    return (
      <div className="flex flex-1 items-center justify-center text-xs text-muted">
        <Loader2 size={14} className="mr-1.5 animate-spin" />
        {t("common.loading")}
      </div>
    );

  const opt = (values: string[], none = t("obj.default")) => [{ value: "", label: none }, ...values.map((v) => ({ value: v, label: v }))];

  return (
    <div className="flex h-full min-h-0 flex-col" onKeyDown={onKey}>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="shrink-0 text-xs text-muted">{t("view.name")}</span>
        <div className="w-64 min-w-0">
          <Input className="h-7.5" value={def.name} autoFocus={!view} onChange={(e) => set({ name: e.target.value })} />
        </div>
        <Button size="sm" variant="primary" icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />} disabled={!dirty || ro || saving} onClick={requestSave}>
          {t("design.save")}
        </Button>
        <Button size="sm" icon={<Play size={13} />} disabled={running} onClick={preview} title={hotkey(km, "run")}>
          {t("view.preview")}
        </Button>
        {running && caps.cancel && (
          <Button size="sm" variant="danger" icon={<Square size={11} />} onClick={cancel}>
            {t("query.stop")}
          </Button>
        )}
        <IconButton label={withHotkey(t("query.format"), km, "format")} size="sm" onClick={formatSql}>
          <WandSparkles size={14} />
        </IconButton>
        {ro && (
          <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted">
            <Lock size={13} className="shrink-0" />
            <span className="truncate">{t("design.readOnly")}</span>
          </span>
        )}
        <span className="flex-1" />
        <ConnFlags conn={conn} />
      </div>

      <div className="grid shrink-0 grid-cols-[repeat(auto-fill,minmax(12rem,1fr))] gap-3 border-b border-line px-3 py-2.5">
        <Field label={t("view.columns")} hint={t("view.columnsHint")}>
          <Input mono value={def.columns} placeholder="a, b" onChange={(e) => set({ columns: e.target.value })} />
        </Field>
        {caps.viewOptions && (
          <>
            <Field label="ALGORITHM">
              <Select value={def.algorithm} options={opt(["UNDEFINED", "MERGE", "TEMPTABLE"])} onChange={(algorithm) => set({ algorithm })} />
            </Field>
            <Field label="DEFINER">
              <Input mono value={def.definer} placeholder="CURRENT_USER" onChange={(e) => set({ definer: e.target.value })} />
            </Field>
            <Field label="SQL SECURITY">
              <Select value={def.security} options={opt(["DEFINER", "INVOKER"])} onChange={(security) => set({ security })} />
            </Field>
          </>
        )}
        {caps.checkOption && (
          <Field label="CHECK OPTION">
            <Select value={def.checkOption} options={opt(["CASCADED", "LOCAL"], t("view.checkNone"))} onChange={(checkOption) => set({ checkOption })} />
          </Field>
        )}
      </div>

      <div className="relative min-h-0 flex-1">
        <SqlEditor
          key={version}
          ref={editor}
          kind={conn.kind}
          initial={def.definition}
          tables={tables}
          fontSize={settings?.editor.fontSize ?? 13}
          fontFamily={settings?.editor.fontFamily}
          placeholder={t("view.placeholder")}
          onChange={(definition) => set({ definition })}
          onRun={preview}
          onRunAll={preview}
          onSave={() => saveRef.current()}
          onFormat={formatSql}
          onStop={running && caps.cancel ? cancel : undefined}
        />
      </div>

      <div className="relative flex shrink-0 flex-col border-t border-line" style={{ height: `${height * 100}%` }}>
        <ResizeHandle spec={PANEL} side="top" size={height} onChange={setHeight} onCommit={commitHeight} />
        <div className="flex h-10 shrink-0 items-center border-b border-line px-2">
          <Segmented
            className="h-7.5"
            value={sub}
            onChange={setSub}
            options={[
              { value: "result", label: t("view.result") },
              { value: "sql", label: t("design.tab.sql") },
            ]}
          />
        </div>
        {sub === "result" ? (
          running && !result ? (
            <div className="flex flex-1 items-center justify-center text-xs text-muted">
              <Loader2 size={14} className="mr-1.5 animate-spin" />
              {t("query.running")}
            </div>
          ) : !result ? (
            <div className="px-4 py-6 text-center text-xs text-muted">{hotkey(km, "run") ? t("view.previewHint", { key: hotkey(km, "run") }) : t("view.previewHintPlain")}</div>
          ) : "error" in result ? (
            <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">
              {result.error.i18n ? tm(result.error) : errorMessage(result.error)}
            </div>
          ) : (
            <>
              <ResultGrid columns={result.columns} rows={result.rows} />
              <div className="flex h-7 shrink-0 items-center gap-3 border-t border-line px-3 text-xs text-muted">
                <span>{t("query.rows", { n: result.rows.length })}</span>
                <span>{formatDuration(result.elapsedMs)}</span>
                {result.hasMore && (
                  <span className="flex items-center gap-1 text-amber-600 dark:text-amber-400">
                    <AlertTriangle size={12} />
                    {t("view.more", { n: result.rows.length })}
                  </span>
                )}
                {running && <Loader2 size={12} className="ml-auto animate-spin" />}
              </div>
            </>
          )
        ) : !sql ? (
          <div className="flex flex-1 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        ) : "error" in sql ? (
          <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{sql.error}</div>
        ) : sql.sql.length === 0 ? (
          <div className="px-4 py-6 text-center text-xs text-muted">{t("design.noChanges")}</div>
        ) : (
          <SqlViewer kind={conn.kind} value={sql.sql.map((s) => (s.trimEnd().endsWith(";") ? s : `${s};`)).join("\n\n")} className="min-h-0 flex-1" />
        )}
      </div>

      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("view.productionConfirm", { name: conn.name })}
        confirmText={t("design.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirm(false)}
      />
    </div>
  );
}
