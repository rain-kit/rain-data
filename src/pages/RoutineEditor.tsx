import { Check, CircleX, Loader2, Lock, Play, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import ObjectIcon from "../components/ObjectIcon";
import { isCallable, NEW_ROUTINE_TITLE, useObjectActions, type RoutineKind } from "../components/ObjectActions";
import SqlEditor, { type SqlEditorHandle } from "../components/SqlEditor";
import { Button, Confirm, IconButton } from "../components/ui";
import { errorMessage, routineApi } from "../lib/api";
import { useDb } from "../lib/db";
import { formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, useKeymap } from "../lib/keys";
import { objLabel } from "../lib/objects";
import { useSettings, useToast } from "../lib/store";
import type { ApiErrorBody, ConnView, ObjRef } from "../lib/types";

interface Props {
  conn: ConnView;
  database: string;
  schema: string;
  kind: RoutineKind;
  /** 为 null 时新建，编辑器里是模板。 */
  obj: ObjRef | null;
  /** 新建触发器时所属的表。 */
  table?: string;
  onDirty: (dirty: boolean) => void;
  /** 保存后的对象，改名或改参数后与原来不同。 */
  onSaved: (obj: ObjRef) => void;
}

/** 出错位置标到所在的单词结尾。 */
function wordEnd(doc: string, from: number) {
  let to = from;
  while (to < doc.length && /[\w$.`"]/.test(doc[to])) to++;
  return Math.max(to, from + 1);
}

/** 函数、存储过程、包、类型、触发器、事件编辑器：编辑完整的 CREATE 语句，保存时替换原来的定义。 */
export default function RoutineEditor({ conn, database, schema, kind, obj, table, onDirty, onSaved }: Props) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const actions = useObjectActions();
  const db = useDb();
  const { settings } = useSettings();
  const ro = !!conn.readOnly;
  const target = { conn, database, schema };
  const editor = useRef<SqlEditorHandle>(null);
  const [source, setSource] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const doc = useRef("");
  const saved = useRef("");
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState<ApiErrorBody | null>(null);

  useEffect(() => {
    // 恢复的标签打开时连接可能还没打开。
    const read = () => (obj ? routineApi.load(conn.id, database, schema, obj).then((d) => d.source) : routineApi.template(conn.id, database, schema, kind, table));
    db.open(conn.id)
      .then(read)
      .then(
      (s) => {
        doc.current = s;
        saved.current = obj ? s : "";
        setDirty(!obj);
        setSource(s);
      },
      (e) => setLoadError(errorMessage(e)),
    );
  }, [conn.id, database, schema]);

  useEffect(() => onDirty(dirty), [dirty]);

  const onChange = (v: string) => {
    doc.current = v;
    setDirty(v !== saved.current);
  };

  const requestSave = () => {
    if (!dirty || ro || saving) return;
    if (conn.production) setConfirm(true);
    else save();
  };
  const save = async () => {
    const text = doc.current;
    setSaving(true);
    setError(null);
    editor.current?.markError(null);
    try {
      const r = await routineApi.save(conn.id, { database, schema, original: obj, source: text });
      saved.current = text;
      setDirty(doc.current !== text);
      toast.success(t("routine.saved", { time: formatDuration(r.elapsedMs) }));
      onSaved(r.obj);
      actions.notify(target, null);
    } catch (e) {
      const err = e as ApiErrorBody;
      setError(err);
      if (err.position !== undefined) editor.current?.markError({ from: err.position, to: wordEnd(text, err.position) });
    } finally {
      setSaving(false);
    }
  };

  const saveRef = useRef(requestSave);
  saveRef.current = requestSave;

  if (loadError && source === null)
    return <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">{loadError}</div>;
  if (source === null)
    return (
      <div className="flex flex-1 items-center justify-center text-xs text-muted">
        <Loader2 size={14} className="mr-1.5 animate-spin" />
        {t("common.loading")}
      </div>
    );

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <ObjectIcon kind={kind} />
        <span className="max-w-72 truncate text-[13px] font-medium" title={obj ? objLabel(obj) : undefined}>
          {obj ? objLabel(obj) : t(NEW_ROUTINE_TITLE[kind])}
        </span>
        <Button
          size="sm"
          variant="primary"
          icon={saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />}
          disabled={!dirty || ro || saving}
          onClick={requestSave}
          title={hotkey(km, "save")}
        >
          {t("design.save")}
        </Button>
        {isCallable(kind) && (
          <Button
            size="sm"
            icon={<Play size={13} />}
            disabled={!obj || dirty}
            onClick={() => obj && actions.callRoutine(target, obj)}
            title={!obj || dirty ? t("routine.saveFirst") : undefined}
          >
            {t("obj.callRoutine")}
          </Button>
        )}
        {ro && (
          <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted">
            <Lock size={13} className="shrink-0" />
            <span className="truncate">{t("design.readOnly")}</span>
          </span>
        )}
        <span className="flex-1" />
        <ConnFlags conn={conn} />
      </div>

      <div className="relative min-h-0 flex-1">
        <SqlEditor
          ref={editor}
          kind={conn.kind}
          initial={source}
          tables={{}}
          fontSize={settings?.editor.fontSize ?? 13}
          fontFamily={settings?.editor.fontFamily}
          onChange={onChange}
          onRun={() => {}}
          onRunAll={() => {}}
          onSave={() => saveRef.current()}
        />
      </div>

      {error && (
        <div className="flex max-h-40 shrink-0 items-start gap-2 overflow-auto border-t border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] text-red-600 dark:text-red-400">
          <CircleX size={14} className="mt-0.5 shrink-0" />
          <div className="min-w-0 flex-1 whitespace-pre-wrap selectable">{error.i18n ? tm(error) : errorMessage(error)}</div>
          <IconButton label={t("common.close")} size="sm" onClick={() => setError(null)}>
            <X size={13} />
          </IconButton>
        </div>
      )}

      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("routine.productionConfirm", { name: conn.name })}
        confirmText={t("design.save")}
        danger
        onConfirm={save}
        onClose={() => setConfirm(false)}
      />
    </div>
  );
}
