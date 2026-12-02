import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Eraser, Loader2, Play, Square } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import { textareaClass } from "../components/KvDialogs";
import { ResizeHandle, useStoredSize, type SizeSpec } from "../components/Resizer";
import { RespTree, respText } from "../components/RespView";
import SqlEditor, { type SqlEditorHandle } from "../components/SqlEditor";
import { Button, Confirm, cx, Field, IconButton, Segmented, Select } from "../components/ui";
import { ErrorCode, errorCode, errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatClock, formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, useKeymap } from "../lib/keys";
import { kvApi, labelToBytes, type Resp } from "../lib/kv";
import { useKvSession } from "../lib/kvSession";
import { isCancelled } from "../lib/session";
import { useSettings, useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

const OUTPUT: SizeSpec = { key: "kv.lua.output", initial: 0.4, min: 0.15, max: 0.85 };
const MAX_ENTRIES = 50;
const NO_TABLES: Record<string, string[]> = {};

/** 脚本和参数的草稿，关闭程序后恢复。 */
export interface LuaDraft {
  script: string;
  /** 每行一个，可以用 \xNN 写二进制。 */
  keys: string;
  argv: string;
}

interface Entry {
  id: number;
  db: number;
  at: number;
  running?: boolean;
  value?: Resp;
  error?: string;
  elapsedMs?: number;
}

let entrySeq = 0;

/** 每行一个值，空行忽略。 */
const lines = (s: string) =>
  s
    .split(/\r?\n/)
    .filter((l) => l !== "")
    .map(labelToBytes);

/** 出错信息里的 `user_script:3:` 是脚本的行号。 */
const errorLine = (msg: string) => {
  const m = /user_script:(\d+)/.exec(msg);
  return m ? Number(m[1]) : null;
};

/** Lua 脚本标签：编辑脚本，填写 KEYS 和 ARGV，用 EVAL 在独占的连接上执行。 */
export default function LuaTab({ conn, database: initialDb, initial, active, onBusy, onDraft }: {
  conn: ConnView;
  database: number;
  initial?: LuaDraft;
  active: boolean;
  onBusy: (busy: boolean) => void;
  onDraft: (d: LuaDraft) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const { settings } = useSettings();
  const db = useDb();
  const session = useKvSession(conn.id, initialDb);
  const editor = useRef<SqlEditorHandle>(null);
  const draft = useRef<LuaDraft>(initial ?? { script: t("kv.lua.sample"), keys: "", argv: "" });
  const [keys, setKeys] = useState(draft.current.keys);
  const [argv, setArgv] = useState(draft.current.argv);
  const [running, setRunning] = useState(false);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [view, setView] = useState<"text" | "tree">("text");
  const [confirm, setConfirm] = useState(false);
  const [height, setHeight, commitHeight] = useStoredSize(OUTPUT);
  const outRef = useRef<HTMLDivElement>(null);
  const databases = db.states[conn.id]?.info?.databases ?? [];
  const current = session.database;

  useEffect(() => onBusy(running), [running]);
  useEffect(() => {
    if (active) requestAnimationFrame(() => editor.current?.focus());
  }, [active]);
  useEffect(() => {
    const el = outRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [entries]);

  const save = (patch: Partial<LuaDraft>) => {
    draft.current = { ...draft.current, ...patch };
    onDraft(draft.current);
  };
  const update = (id: number, patch: Partial<Entry>) => setEntries((l) => l.map((e) => (e.id === id ? { ...e, ...patch } : e)));

  const markLine = (msg: string) => {
    const n = errorLine(msg);
    const v = editor.current?.view();
    if (!n || !v || n > v.state.doc.lines) return;
    const line = v.state.doc.line(n);
    editor.current?.markError({ from: line.from, to: line.to });
  };

  const exec = async () => {
    const script = draft.current.script;
    editor.current?.markError(null);
    const entry: Entry = { id: ++entrySeq, db: session.database, at: Date.now(), running: true };
    setEntries((l) => [...l, entry].slice(-MAX_ENTRIES));
    setRunning(true);
    try {
      const res = await session.call((sid) => kvApi.eval(sid, script, lines(keys), lines(argv)));
      update(entry.id, { running: false, value: res.value, elapsedMs: res.elapsedMs });
      if (res.value.type === "error") markLine(res.value.value);
    } catch (e) {
      if (isCancelled(e)) setEntries((l) => l.filter((x) => x.id !== entry.id));
      else {
        const msg = errorCode(e) === ErrorCode.kvCancelled ? t("kv.console.cancelled") : errorMessage(e);
        update(entry.id, { running: false, error: msg });
        markLine(msg);
      }
    } finally {
      setRunning(false);
    }
  };

  const run = () => {
    if (running || !draft.current.script.trim()) return;
    if (conn.production && !conn.readOnly) setConfirm(true);
    else exec();
  };

  const stop = async () => {
    const sid = session.currentId();
    if (sid) await kvApi.cancel(sid).catch(toast.error);
  };

  const switchDb = async (n: string) => {
    try {
      await session.switchDatabase(Number(n));
    } catch (e) {
      toast.error(e);
    }
  };

  const more = (n: number) => t("kv.more", { count: n });
  const entryText = (e: Entry) => e.error ?? (e.value ? respText(e.value, more) : "");

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <Button size="sm" variant="primary" icon={<Play size={13} />} disabled={running} onClick={run} title={hotkey(km, "run")}>
          {t("query.run")}
        </Button>
        <Button
          size="sm"
          variant={running ? "danger" : "secondary"}
          icon={<Square size={11} className={running ? undefined : "text-red-500"} />}
          disabled={!running}
          onClick={stop}
          title={hotkey(km, "stop")}
        >
          {t("query.stop")}
        </Button>
        {databases.length > 1 && (
          <div className="ml-2 w-32">
            <Select
              value={String(current)}
              disabled={running}
              options={(databases.includes(String(current)) ? databases : [String(current), ...databases]).map((d) => ({ value: d, label: t("kv.dbName", { n: d }) }))}
              onChange={switchDb}
            />
          </div>
        )}
        <span className="mx-1 h-4 w-px bg-line" />
        <Segmented
          className="h-7"
          value={view}
          options={[
            { value: "text", label: t("kv.console.viewText") },
            { value: "tree", label: t("kv.console.viewTree") },
          ]}
          onChange={setView}
        />
        <IconButton label={t("kv.console.clear")} size="sm" disabled={!entries.length} onClick={() => setEntries([])}>
          <Eraser size={15} />
        </IconButton>
        <div className="ml-auto truncate text-xs text-muted">{running ? t("kv.lua.running") : conn.readOnly ? t("kv.lua.readOnly") : ""}</div>
        <ConnFlags conn={conn} />
      </div>

      <div className="flex min-h-0 flex-1">
        <div className="relative min-w-0 flex-1">
          <SqlEditor
            ref={editor}
            kind={conn.kind}
            language="lua"
            initial={draft.current.script}
            tables={NO_TABLES}
            fontSize={settings?.editor.fontSize ?? 13}
            fontFamily={settings?.editor.fontFamily}
            placeholder={t("kv.lua.placeholder")}
            onChange={(script) => save({ script })}
            onRun={run}
            onRunAll={run}
            onStop={running ? stop : undefined}
          />
        </div>
        <div className="flex w-72 shrink-0 flex-col gap-3 overflow-y-auto border-l border-line p-3">
          <Field label="KEYS" hint={t("kv.lua.keysHint")}>
            <textarea
              className={cx(textareaClass, "h-32")}
              spellCheck={false}
              placeholder="user:1"
              value={keys}
              onChange={(e) => {
                setKeys(e.target.value);
                save({ keys: e.target.value });
              }}
            />
          </Field>
          <Field label="ARGV" hint={t("kv.lua.argvHint")}>
            <textarea
              className={cx(textareaClass, "h-32")}
              spellCheck={false}
              value={argv}
              onChange={(e) => {
                setArgv(e.target.value);
                save({ argv: e.target.value });
              }}
            />
          </Field>
          <div className="text-xs text-muted">{t("kv.lua.hint")}</div>
        </div>
      </div>

      <div className="relative flex shrink-0 flex-col border-t border-line" style={{ height: `${height * 100}%` }}>
        <ResizeHandle spec={OUTPUT} side="top" size={height} onChange={setHeight} onCommit={commitHeight} />
        <div ref={outRef} className="selectable min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-[12.5px] leading-5">
          {entries.length === 0 ? (
            <div className="pt-6 text-center font-sans text-xs text-muted">{t("kv.lua.empty")}</div>
          ) : (
            entries.map((e) => (
              <div key={e.id} className="group border-b border-line/60 py-1.5 last:border-b-0">
                <div className="flex items-center gap-2 text-muted">
                  <span className="shrink-0 select-none">{t("kv.dbName", { n: e.db })}&gt; EVAL</span>
                  <span className="flex-1" />
                  {e.running && <Loader2 size={12} className="shrink-0 animate-spin" />}
                  <span className="shrink-0 font-sans text-[11px] tabular-nums">
                    {formatClock(e.at)}
                    {e.elapsedMs !== undefined && ` · ${formatDuration(e.elapsedMs)}`}
                  </span>
                  <IconButton
                    label={t("common.copy")}
                    size="sm"
                    className="size-5 opacity-0 group-hover:opacity-100"
                    onClick={() => writeText(entryText(e)).then(() => toast.success(t("common.copied")), toast.error)}
                  >
                    <Copy size={12} />
                  </IconButton>
                </div>
                {e.error ? (
                  <div className="whitespace-pre-wrap break-all text-red-600 dark:text-red-400">{e.error}</div>
                ) : e.value ? (
                  view === "text" ? (
                    <pre className={cx("break-all whitespace-pre-wrap", e.value.type === "error" && "text-red-600 dark:text-red-400")}>{respText(e.value, more)}</pre>
                  ) : (
                    <div>
                      <RespTree value={e.value} />
                    </div>
                  )
                ) : null}
              </div>
            ))
          )}
        </div>
      </div>
      <Confirm
        open={confirm}
        title={t("kv.console.productionTitle")}
        message={t("kv.lua.productionMessage", { name: conn.name })}
        confirmText={t("query.run")}
        danger
        onConfirm={exec}
        onClose={() => setConfirm(false)}
      />
    </div>
  );
}
