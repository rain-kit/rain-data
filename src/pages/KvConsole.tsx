import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { CircleDot, Copy, Eraser, History as HistoryIcon, ListVideo, Loader2, Play, Radio, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import HistoryDialog from "../components/HistoryDialog";
import { ResizeHandle, useStoredSize, type SizeSpec } from "../components/Resizer";
import { RespTree, respText } from "../components/RespView";
import SqlEditor, { type SqlEditorHandle } from "../components/SqlEditor";
import { Button, Confirm, cx, IconButton, Segmented, Select } from "../components/ui";
import { ErrorCode, errorCode, errorMessage } from "../lib/api";
import { useDb } from "../lib/db";
import { formatClock, formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, useKeymap } from "../lib/keys";
import { isBinary, kvApi, type CmdRange, type CommandDoc, type KeyEntry, type Resp } from "../lib/kv";
import { useKvSession } from "../lib/kvSession";
import { useKv } from "../lib/kvStore";
import { commandAt, type RedisCompleter } from "../lib/redisComplete";
import { isCancelled } from "../lib/session";
import { useSettings, useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

const OUTPUT: SizeSpec = { key: "kv.console.output", initial: 0.55, min: 0.15, max: 0.85 };
/** 输出里最多保留的条数，更早的丢掉。 */
const MAX_ENTRIES = 500;
const VIEW_KEY = "kv.console.view";
/** 命令行不补全表名；用同一个对象，避免每次渲染都重新配置编辑器。 */
const NO_TABLES: Record<string, string[]> = {};
const MAX_KEY_COMPLETIONS = 200;

/** 各连接的命令说明，连接关闭时丢掉（重新连接可能换了服务器版本）。 */
const docsCache = new Map<string, Promise<CommandDoc[]>>();
function loadDocs(connId: string): Promise<CommandDoc[]> {
  let p = docsCache.get(connId);
  if (!p) {
    p = kvApi.commandDocs(connId);
    p.catch(() => docsCache.delete(connId));
    docsCache.set(connId, p);
  }
  return p;
}

interface Entry {
  id: number;
  cmd: string;
  db: number;
  at: number;
  running?: boolean;
  value?: Resp;
  error?: string;
  /** 是订阅、MONITOR 这类命令行里不能执行的命令。 */
  streaming?: boolean;
  elapsedMs?: number;
}

interface Props {
  conn: ConnView;
  database: number;
  initialText?: string;
  /** 打开后立即执行全部内容。 */
  autoRun?: boolean;
  active: boolean;
  onBusy: (busy: boolean) => void;
  /** 在事务中时关闭标签前要确认。 */
  onDirty?: (dirty: boolean) => void;
  onDraft?: (text: string) => void;
  onOpenPubSub?: () => void;
}

let entrySeq = 0;

/** 键值数据库的命令行：每行一条命令，结果按 redis-cli 的格式或树形显示。 */
export default function KvConsole({ conn, database: initialDb, initialText, autoRun, active, onBusy, onDirty, onDraft, onOpenPubSub }: Props) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const { settings } = useSettings();
  const db = useDb();
  const session = useKvSession(conn.id, initialDb);
  const editor = useRef<SqlEditorHandle>(null);
  const doc = useRef(initialText ?? "");
  const [running, setRunning] = useState(false);
  const [multi, setMulti] = useState(false);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [view, setView] = useState<"text" | "tree">(() => (localStorage.getItem(VIEW_KEY) === "tree" ? "tree" : "text"));
  const [confirm, setConfirm] = useState<{ ranges: CmdRange[]; danger: string[]; writes: boolean } | null>(null);
  const [height, setHeight, commitHeight] = useStoredSize(OUTPUT);
  const stopRef = useRef(false);
  const outRef = useRef<HTMLDivElement>(null);

  const databases = db.states[conn.id]?.info?.databases ?? [];
  const current = session.database;

  const kv = useKv();
  const docs = useRef<CommandDoc[]>([]);
  const loadedKeys = useRef<KeyEntry[]>([]);
  loadedKeys.current = kv.scanOf(conn.id, current)?.keys ?? [];
  const completer = useMemo<RedisCompleter>(
    () => ({
      commands: () => docs.current,
      keys: (prefix) => {
        const out: string[] = [];
        for (const e of loadedKeys.current) {
          if (isBinary(e.key) || !e.key.startsWith(prefix)) continue;
          out.push(e.key);
          if (out.length >= MAX_KEY_COMPLETIONS) break;
        }
        return out;
      },
    }),
    [],
  );
  /** 光标所在行的命令，显示它的参数写法。 */
  const [hintName, setHintName] = useState<string | null>(null);
  const hint = hintName ? docs.current.find((d) => d.name === hintName) : undefined;

  useEffect(() => onBusy(running), [running]);
  useEffect(() => onDirty?.(multi), [multi]);
  useEffect(() => {
    let live = true;
    db.open(conn.id).then((info) => {
      if (info)
        loadDocs(conn.id).then(
          (d) => live && (docs.current = d),
          () => {},
        );
    });
    return () => {
      live = false;
    };
  }, [conn.id]);
  useEffect(() => db.onClosed((id) => docsCache.delete(id)), []);
  useEffect(() => {
    if (active) requestAnimationFrame(() => editor.current?.focus());
  }, [active]);
  useEffect(() => localStorage.setItem(VIEW_KEY, view), [view]);
  useEffect(() => {
    const el = outRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [entries]);

  const update = (id: number, patch: Partial<Entry>) => setEntries((l) => l.map((e) => (e.id === id ? { ...e, ...patch } : e)));

  const exec = async (ranges: CmdRange[]) => {
    const text = doc.current;
    stopRef.current = false;
    setRunning(true);
    let dbNo = session.database;
    try {
      for (const r of ranges) {
        if (stopRef.current) break;
        const cmd = text.slice(r.start, r.end).trim();
        const entry: Entry = { id: ++entrySeq, cmd, db: dbNo, at: Date.now(), running: true };
        setEntries((l) => [...l, entry].slice(-MAX_ENTRIES));
        editor.current?.markRunning({ from: r.start, to: r.end });
        try {
          const res = await session.call((sid) => kvApi.exec(sid, cmd));
          update(entry.id, { running: false, value: res.value, elapsedMs: res.elapsedMs });
          if (res.db !== dbNo) session.setDatabase(res.db);
          dbNo = res.db;
          setMulti(res.multi);
        } catch (e) {
          // 停止或断开时连接已经关闭，服务器丢弃了事务。
          const sid = session.currentId();
          if (sid)
            kvApi.tabMulti(sid).then(
              (m) => m !== null && setMulti(m),
              () => setMulti(false),
            );
          if (isCancelled(e)) {
            setEntries((l) => l.filter((x) => x.id !== entry.id));
            break;
          }
          const msg = errorCode(e) === ErrorCode.kvCancelled ? t("kv.console.cancelled") : errorMessage(e);
          update(entry.id, { running: false, error: msg, streaming: errorCode(e) === ErrorCode.kvCommandUnsupported });
          editor.current?.markError({ from: r.start, to: r.end });
          break;
        }
      }
    } finally {
      editor.current?.markRunning(null);
      setRunning(false);
    }
  };

  const run = async (all: boolean) => {
    if (running) return;
    const v = editor.current?.view();
    if (!v) return;
    editor.current?.markError(null);
    let ranges: CmdRange[];
    try {
      ranges = await kvApi.split(doc.current);
    } catch (e) {
      return toast.error(e);
    }
    if (!all) {
      const sel = v.state.selection.main;
      if (sel.empty) {
        const line = v.state.doc.lineAt(sel.head);
        ranges = ranges.filter((r) => r.start <= line.to && r.end >= line.from).slice(0, 1);
      } else ranges = ranges.filter((r) => r.end > sel.from && r.start < sel.to);
    }
    if (!ranges.length) return;
    const bad = ranges.find((r) => r.invalid);
    if (bad) {
      editor.current?.markError({ from: bad.start, to: bad.end });
      return toast.error(t("err.kvCommandInvalid"));
    }
    const danger = [...new Set(ranges.filter((r) => r.danger).map((r) => r.name.toUpperCase()))];
    const writes = !!conn.production && ranges.some((r) => r.write);
    if (danger.length || writes) return setConfirm({ ranges, danger, writes });
    exec(ranges);
  };

  useEffect(() => {
    if (autoRun && initialText) run(true);
  }, []);

  const stop = async () => {
    stopRef.current = true;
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

  /** 插入到当前行之后（当前行为空时插入到当前行）。 */
  const insertCommand = (cmd: string) => {
    const v = editor.current?.view();
    if (!v) return;
    const line = v.state.doc.lineAt(v.state.selection.main.head);
    const blank = !line.text.trim();
    const text = (blank ? "" : "\n") + cmd.trim();
    const at = blank ? line.from : line.to;
    v.dispatch({
      changes: { from: at, to: blank ? line.to : at, insert: text },
      selection: { anchor: at + text.length },
      scrollIntoView: true,
    });
    v.focus();
  };

  const more = (n: number) => t("kv.more", { count: n });
  const entryText = (e: Entry) => e.error ?? (e.value ? respText(e.value, more) : "");

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <Button size="sm" variant="primary" icon={<Play size={13} />} disabled={running} onClick={() => run(false)} title={hotkey(km, "run")}>
          {t("query.run")}
        </Button>
        <Button size="sm" icon={<ListVideo size={14} />} disabled={running} onClick={() => run(true)} title={hotkey(km, "runAll")}>
          {t("query.runAll")}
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
              disabled={running || multi}
              options={(databases.includes(String(current)) ? databases : [String(current), ...databases]).map((d) => ({
                value: d,
                label: t("kv.dbName", { n: d }),
              }))}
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
        <IconButton label={t("history.title")} size="sm" onClick={() => setHistoryOpen(true)}>
          <HistoryIcon size={15} />
        </IconButton>
        <div className="ml-auto truncate text-xs text-muted">{running ? t("query.running") : ""}</div>
        {multi && (
          <span
            className="flex shrink-0 items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] text-amber-700 dark:text-amber-400"
            title={t("kv.console.multiHint")}
          >
            <CircleDot size={11} />
            {t("kv.console.multi")}
          </span>
        )}
        <ConnFlags conn={conn} />
      </div>

      <div className="relative min-h-0 flex-1">
        <SqlEditor
          ref={editor}
          kind={conn.kind}
          language="redis"
          initial={doc.current}
          tables={NO_TABLES}
          fontSize={settings?.editor.fontSize ?? 13}
          fontFamily={settings?.editor.fontFamily}
          placeholder={
            hotkey(km, "run") && hotkey(km, "runAll")
              ? t("kv.console.placeholder", { run: hotkey(km, "run"), runAll: hotkey(km, "runAll") })
              : t("kv.console.placeholderPlain")
          }
          onChange={(v) => {
            doc.current = v;
            onDraft?.(v);
          }}
          onRun={() => run(false)}
          onRunAll={() => run(true)}
          onStop={running ? stop : undefined}
          redis={completer}
          onCursor={(before) => setHintName(commandAt(docs.current, before)?.doc.name ?? null)}
        />
        {hint && (
          <div className="pointer-events-none absolute inset-x-0 bottom-0 flex h-6 items-center gap-2 border-t border-line bg-surface/95 px-3 text-[11.5px] text-muted">
            <span className="shrink-0 font-mono font-medium text-ink">{hint.name}</span>
            <span className="min-w-0 truncate font-mono" title={hint.syntax}>
              {hint.syntax}
            </span>
            {hint.summary && <span className="ml-auto max-w-[40%] shrink-0 truncate">{hint.summary}</span>}
          </div>
        )}
      </div>

      <div className="relative flex shrink-0 flex-col border-t border-line" style={{ height: `${height * 100}%` }}>
        <ResizeHandle spec={OUTPUT} side="top" size={height} onChange={setHeight} onCommit={commitHeight} />
        <div ref={outRef} className="selectable min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-[12.5px] leading-5">
          {entries.length === 0 ? (
            <div className="pt-6 text-center font-sans text-xs text-muted">{t("kv.console.empty")}</div>
          ) : (
            entries.map((e) => (
              <div key={e.id} className="group border-b border-line/60 py-1.5 last:border-b-0">
                <div className="flex items-center gap-2 text-muted">
                  <span className="shrink-0 select-none">{t("kv.dbName", { n: e.db })}&gt;</span>
                  <span className="min-w-0 flex-1 truncate text-ink" title={e.cmd}>
                    {e.cmd}
                  </span>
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
                  <>
                    <div className={cx("whitespace-pre-wrap break-all text-red-600 dark:text-red-400")}>{e.error}</div>
                    {e.streaming && onOpenPubSub && (
                      <Button size="sm" className="mt-1 font-sans" icon={<Radio size={13} />} onClick={onOpenPubSub}>
                        {t("kv.pubsub.open")}
                      </Button>
                    )}
                  </>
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

      <HistoryDialog
        open={historyOpen}
        connId={conn.id}
        onClose={() => setHistoryOpen(false)}
        onPick={insertCommand}
        dbLabel={(d) => t("kv.dbName", { n: d })}
      />
      <Confirm
        open={!!confirm}
        title={confirm?.danger.length ? t("kv.console.dangerTitle") : t("kv.console.productionTitle")}
        message={
          confirm?.danger.length
            ? t("kv.console.dangerMessage", { names: confirm.danger.join(", ") })
            : t("kv.console.productionMessage", { name: conn.name })
        }
        confirmText={t("query.run")}
        danger
        onConfirm={() => confirm && exec(confirm.ranges)}
        onClose={() => setConfirm(null)}
      />
    </div>
  );
}
