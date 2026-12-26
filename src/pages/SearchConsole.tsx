import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import type { ChangeSet } from "@codemirror/state";
import { Columns2, Eraser, History as HistoryIcon, ListVideo, Play, Rows2, Save, Square, Terminal, WandSparkles } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import HistoryDialog from "../components/HistoryDialog";
import { ResizeHandle, useStoredSize, type SizeSpec } from "../components/Resizer";
import SavedQueryDialog, { type SavedQueryTask } from "../components/SavedQueryDialog";
import SearchResults, { MAX_RESULTS, type ResultItem, type ResultLayout } from "../components/SearchResults";
import SqlEditor, { type SqlEditorHandle } from "../components/SqlEditor";
import { Button, Confirm, Dialog, Field, IconButton, Input, Segmented } from "../components/ui";
import { ErrorCode, errorCode, errorMessage, fileApi } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { hotkey, useKeymap, withHotkey } from "../lib/keys";
import { savedQueries, type SavedRef } from "../lib/savedQueries";
import {
  curlOf,
  filterFields,
  formatBody,
  notifySearchChanged,
  QUERY_MODE_LABEL,
  queryExample,
  queryModes,
  queryPath,
  searchApi,
  SearchError,
  searchStore,
  splitQueries,
  useSearchStore,
  type ConsoleRequest,
  type QueryMode,
} from "../lib/search";
import { useSettings, useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

const OUTPUT: SizeSpec = { key: "search.console.output", initial: 0.55, min: 0.15, max: 0.85 };
const NO_TABLES: Record<string, string[]> = {};
const EXAMPLE = "GET /_cluster/health\n\nGET /_cat/indices?v\n";
const LAYOUT_KEY = "search.console.layout";

let resultSeq = 0;

/** 搜索引擎的控制台：一个标签里写多个 REST 请求，Ctrl+Enter 执行光标所在的请求；Ctrl+S 保存为查询。 */
export default function SearchConsole({
  conn,
  initialText,
  initialMode = "rest",
  initialDirty,
  saved,
  name,
  append,
  active,
  onBusy,
  onDirty,
  onDraft,
  onMode,
  onSaved,
}: {
  conn: ConnView;
  initialText?: string;
  initialMode?: QueryMode;
  /** 恢复的标签上次有未保存的修改。 */
  initialDirty?: boolean;
  /** 关联的保存的查询。 */
  saved?: SavedRef;
  /** 标签标题，另存时作为默认名称。 */
  name: string;
  /** 追加到末尾的请求（从文档页、对象树打开），n 变化时追加。 */
  append?: { text: string; n: number };
  active: boolean;
  onBusy: (busy: boolean) => void;
  onDirty: (dirty: boolean) => void;
  /** 当前模式的编辑内容。 */
  onDraft?: (text: string) => void;
  onMode?: (mode: QueryMode) => void;
  onSaved: (saved: SavedRef) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const km = useKeymap();
  const { settings } = useSettings();
  const store = useSearchStore();
  const editor = useRef<SqlEditorHandle>(null);
  const doc = useRef(initialText ?? (initialMode === "rest" ? EXAMPLE : queryExample(initialMode)));
  const [running, setRunning] = useState(false);
  const [results, setResults] = useState<ResultItem[]>([]);
  const [layout, setLayoutState] = useState<ResultLayout>(() => (localStorage.getItem(LAYOUT_KEY) === "column" ? "column" : "row"));
  const setLayout = (l: ResultLayout) => {
    setLayoutState(l);
    localStorage.setItem(LAYOUT_KEY, l);
  };
  const [historyOpen, setHistoryOpen] = useState(false);
  const [confirm, setConfirm] = useState<{ list: ConsoleRequest[]; deletes: string[] } | null>(null);
  const [typed, setTyped] = useState("");
  const [height, setHeight, commitHeight] = useStoredSize(OUTPUT);
  const stopRef = useRef(false);
  const current = useRef<string | null>(null);
  const indices = useMemo(() => store.lists[conn.id]?.indices.map((i) => i.name) ?? [], [store.lists[conn.id]]);
  const info = useDb().states[conn.id]?.info?.search;
  const modes = queryModes(info?.features);
  const [mode, setModeState] = useState<QueryMode>(initialMode);
  const modeRef = useRef(mode);
  modeRef.current = mode;
  /** 各模式的编辑内容，切换模式时保存和恢复。 */
  const drafts = useRef<Partial<Record<QueryMode, string>>>({});
  const switchMode = (next: QueryMode, text?: string) => {
    drafts.current[mode] = doc.current;
    const firstIndex = indices.find((i) => !i.startsWith("."));
    doc.current = text ?? drafts.current[next] ?? (next === "rest" ? EXAMPLE : queryExample(next, firstIndex));
    ranges.current.clear();
    setFocused(null);
    setModeState(next);
    onMode?.(next);
    onDraft?.(doc.current);
  };
  // 恢复的标签或保存的查询用的模式，这个连接不支持时换成 REST。
  useEffect(() => {
    if (info && !modes.includes(mode)) switchMode("rest");
  }, [info, mode]);

  /** 保存的查询里的模式和内容，null 表示不知道（恢复的标签上次有未保存的修改）。 */
  const linked = !!saved;
  const savedDoc = useRef<{ mode: QueryMode; text: string } | null>(initialDirty && linked ? null : { mode: initialMode, text: doc.current });
  /** 只比较保存时那个模式的内容，切换到别的模式看看不算修改。 */
  const changed = () => {
    const s = savedDoc.current;
    return !s || (s.mode === modeRef.current ? doc.current : drafts.current[s.mode]) !== s.text;
  };
  const [dirty, setDirty] = useState(!!initialDirty && linked);
  // 保存的查询被删除后不再关联，也就没有未保存的修改。
  useEffect(() => {
    setDirty(linked && changed());
  }, [linked]);
  useEffect(() => onDirty(dirty), [dirty]);
  const indexTables = useMemo(() => Object.fromEntries(indices.map((i) => [i, [] as string[]])), [indices]);
  const fieldsOf = (index: string) => searchStore.loadMapping(conn.id, index).then((m) => filterFields(m.fields).map((f) => ({ path: f.path, type: f.type })));

  useEffect(() => onBusy(running), [running]);
  useEffect(() => {
    searchStore.loadIndices(conn.id).catch(() => {});
  }, [conn.id]);
  useEffect(() => {
    if (active) requestAnimationFrame(() => editor.current?.focus());
  }, [active, mode]);

  // 追加请求：放在末尾，空一行，选中并滚动到那里。
  const appended = useRef(0);
  useEffect(() => {
    if (!append || append.n === appended.current) return;
    appended.current = append.n;
    if (mode !== "rest") {
      const cur = drafts.current.rest ?? doc.current;
      return switchMode("rest", cur.trim() ? `${cur.trimEnd()}\n\n${append.text}` : append.text);
    }
    const v = editor.current?.view();
    if (!v) return;
    const end = v.state.doc.length;
    const cur = v.state.doc.toString();
    const sep = !cur.trim() ? "" : cur.endsWith("\n\n") ? "" : cur.endsWith("\n") ? "\n" : "\n\n";
    const insert = sep + append.text;
    v.dispatch({ changes: { from: end, insert }, selection: { anchor: end + sep.length }, scrollIntoView: true });
    v.focus();
  }, [append?.n]);

  const update = (key: number, patch: Partial<ResultItem>) => setResults((l) => l.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  /** 每栏结果对应的请求在编辑器里的范围，随编辑移动。 */
  const ranges = useRef(new Map<number, { from: number; to: number }>());
  useEffect(() => {
    const keys = new Set(results.map((r) => r.key));
    for (const k of ranges.current.keys()) if (!keys.has(k)) ranges.current.delete(k);
  }, [results]);
  const mapRanges = (changes: ChangeSet) => {
    for (const [k, r] of ranges.current) ranges.current.set(k, { from: changes.mapPos(r.from, -1), to: changes.mapPos(r.to, 1) });
  };

  /** 新的一栏：同一个请求有未固定的结果时替换它，否则加在最后；超过上限时关掉最早的未固定的一栏。 */
  const place = (item: ResultItem, from: number) =>
    setResults((l) => {
      const same = l.findIndex((x) => !x.pinned && ranges.current.get(x.key)?.from === from);
      let next = same >= 0 ? l.map((x, i) => (i === same ? item : x)) : [...l, item];
      while (next.length > MAX_RESULTS) {
        const i = next.findIndex((x) => !x.pinned && x.key !== item.key);
        if (i < 0) break;
        next = next.filter((_, j) => j !== i);
      }
      return next;
    });

  /** 光标所在的请求对应的一栏。 */
  const [focused, setFocused] = useState<number | null>(null);
  const followCursor = () => {
    const head = editor.current?.view()?.state.selection.main.head;
    let hit: number | null = null;
    if (head !== undefined) for (const [k, r] of ranges.current) if (r.from <= head && head <= r.to && (hit === null || k > hit)) hit = k;
    setFocused(hit);
    // 在编辑器的更新回调里，不能同步再发起更新。
    if (marked.current) {
      marked.current = false;
      queueMicrotask(() => editor.current?.markFocus(null));
    }
  };
  const marked = useRef(false);
  const focusResult = (key: number) => {
    setFocused(key);
    const r = ranges.current.get(key);
    marked.current = !!r;
    editor.current?.markFocus(r ?? null);
  };

  const exec = async (list: ConsoleRequest[]) => {
    stopRef.current = false;
    setRunning(true);
    let changed = false;
    try {
      for (const r of list) {
        if (stopRef.current) break;
        const call = { id: crypto.randomUUID(), method: r.method, path: r.path, body: r.body ?? null, ndjson: r.ndjson };
        const key = ++resultSeq;
        place({ key, call, read: r.read, running: true }, r.from);
        ranges.current.set(key, { from: r.from, to: r.to });
        setFocused(key);
        editor.current?.markRunning({ from: r.from, to: r.to });
        current.current = call.id;
        try {
          const res = await searchApi.request(conn.id, call);
          update(key, { running: false, ...res });
          if (!r.read && res.status < 300) changed = true;
        } catch (e) {
          if (errorCode(e) === SearchError.cancelled) {
            update(key, { running: false, error: t("search.console.cancelled") });
            break;
          }
          update(key, { running: false, error: errorMessage(e) });
          editor.current?.markError({ from: r.from, to: r.to });
          break;
        }
      }
    } finally {
      current.current = null;
      editor.current?.markRunning(null);
      setRunning(false);
      if (changed) notifySearchChanged(conn.id);
    }
  };

  /** 要执行的请求：全部，或光标所在的（有选区时是和选区有交集的）。 */
  const pick = async (all: boolean): Promise<ConsoleRequest[] | null> => {
    const v = editor.current?.view();
    if (!v) return null;
    editor.current?.markError(null);
    let list: ConsoleRequest[];
    if (mode !== "rest") {
      const path = queryPath(mode, info?.distribution ?? "elasticsearch");
      list = splitQueries(doc.current).map((q) => ({ method: "POST", path, body: JSON.stringify({ query: q.query }), ndjson: false, from: q.from, to: q.to, line: 0, read: true }));
    } else
      try {
        list = await searchApi.split(doc.current);
      } catch (e) {
        toast.error(e);
        return null;
      }
    if (!all) {
      const sel = v.state.selection.main;
      if (sel.empty) {
        const head = sel.head;
        const hit = list.find((r) => r.from <= head && head <= r.to) ?? [...list].reverse().find((r) => r.from <= head);
        list = hit ? [hit] : [];
      } else list = list.filter((r) => r.to > sel.from && r.from < sel.to);
    }
    return list;
  };

  const run = async (all: boolean) => {
    if (running) return;
    const list = await pick(all);
    if (!list?.length) return;
    const bad = list.find((r) => r.error);
    if (bad) {
      editor.current?.markError({ from: bad.from, to: bad.to });
      return toast.error(`${t("err.searchBodyInvalid")}${bad.error ? `：${bad.error}` : ""}`);
    }
    const deletes = [...new Set(list.map((r) => r.deleteIndex).filter((x): x is string => !!x))];
    const writes = !!conn.production && list.some((r) => !r.read);
    if (deletes.length || writes) {
      setTyped("");
      return setConfirm({ list, deletes });
    }
    exec(list);
  };

  const stop = async () => {
    stopRef.current = true;
    const id = current.current;
    if (id) await searchApi.cancel(conn.id, id).catch(toast.error);
  };

  /** 把请求体格式化成缩进两格的 JSON（NDJSON 每行一个）。 */
  const format = async () => {
    const v = editor.current?.view();
    if (!v || mode !== "rest") return;
    let list: ConsoleRequest[];
    try {
      list = await searchApi.split(doc.current);
    } catch (e) {
      return toast.error(e);
    }
    const changes = list
      // 请求体里有注释行时保持原样，格式化会把注释去掉。
      .filter((r) => r.body && !r.error && !/^\s*(#|\/\/)/m.test(v.state.sliceDoc(r.from, r.to)))
      .map((r) => {
        const text = v.state.sliceDoc(r.from, r.to);
        const nl = text.indexOf("\n");
        return { from: r.from, to: r.to, insert: `${nl < 0 ? text : text.slice(0, nl)}\n${formatBody(r.body!, r.ndjson)}` };
      });
    if (changes.length) v.dispatch({ changes });
  };

  const copyCurl = async () => {
    const list = await pick(false);
    const r = list?.[0];
    if (!r) return;
    writeText(curlOf(conn, r.method, r.path, r.body, r.ndjson)).then(() => toast.success(t("common.copied")), toast.error);
  };

  // 搜索引擎没有数据库一层，查询保存在连接的 main 下；保存时可以换到别的搜索引擎连接。
  const [queryTask, setQueryTask] = useState<SavedQueryTask | null>(null);
  const saveAsQuery = () => {
    const here = { connId: conn.id, database: "main" };
    setQueryTask({
      title: t("savedQuery.saveTitle"),
      name: saved?.name ?? name,
      location: here,
      submit: async (queryName, at = here) => {
        const text = doc.current;
        const m = modeRef.current;
        const q = await savedQueries.save({ id: "", connId: at.connId, database: at.database, name: queryName, sql: text, mode: m });
        savedDoc.current = { mode: m, text };
        setDirty(false);
        onSaved({ id: q.id, name: q.name });
        toast.success(t("query.saved"));
      },
    });
  };

  /** 关联了保存的查询时更新它（已被删除时改为另存），否则另存为查询。 */
  const saveQuery = async () => {
    if (!saved) return saveAsQuery();
    try {
      const text = doc.current;
      const m = modeRef.current;
      await savedQueries.save({ id: saved.id, connId: conn.id, database: "main", name: saved.name, sql: text, mode: m });
      savedDoc.current = { mode: m, text };
      setDirty(false);
      toast.success(t("query.saved"));
    } catch (e) {
      if (errorCode(e) === ErrorCode.savedQueryNotFound) saveAsQuery();
      else toast.error(e);
    }
  };

  const save = async (item: ResultItem) => {
    try {
      const name = item.call.path.replace(/^\/+/, "").replace(/[^\w.-]+/g, "_").slice(0, 60) || "response";
      if (!item.truncated) {
        const path = await fileApi.saveText(`${name}.json`, item.body ?? "");
        if (path) toast.success(t("search.console.saved", { path }));
        return;
      }
      const path = await fileApi.exportPick(name, "json");
      if (!path) return;
      const bytes = await searchApi.saveResponse(conn.id, { ...item.call, id: crypto.randomUUID() }, path);
      toast.success(t("search.console.savedSize", { path, size: formatBytes(bytes) }));
    } catch (e) {
      toast.error(e);
    }
  };

  /** 从历史里插入到末尾。 */
  const insert = (text: string) => {
    const v = editor.current?.view();
    if (!v) return;
    const end = v.state.doc.length;
    const cur = v.state.doc.toString();
    const sep = !cur.trim() ? "" : cur.endsWith("\n\n") ? "" : cur.endsWith("\n") ? "\n" : "\n\n";
    v.dispatch({ changes: { from: end, insert: `${sep}${text.trim()}\n` }, selection: { anchor: end + sep.length }, scrollIntoView: true });
    v.focus();
  };

  const deleteNames = confirm?.deletes.join(", ") ?? "";

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        {modes.length > 1 && (
          <>
            <Segmented value={mode} onChange={(m) => m !== mode && !running && switchMode(m)} options={modes.map((m) => ({ value: m, label: QUERY_MODE_LABEL[m] }))} />
            <span className="mx-1 h-4 w-px bg-line" />
          </>
        )}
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
        <span className="mx-1 h-4 w-px bg-line" />
        <IconButton label={withHotkey(t("common.save"), km, "save")} size="sm" onClick={saveQuery}>
          <Save size={15} />
        </IconButton>
        <IconButton label={t("query.format")} size="sm" disabled={mode !== "rest"} onClick={format}>
          <WandSparkles size={15} />
        </IconButton>
        <IconButton label={t("search.console.copyCurl")} size="sm" onClick={copyCurl}>
          <Terminal size={15} />
        </IconButton>
        <IconButton label={t("search.console.clear")} size="sm" disabled={!results.some((r) => !r.pinned)} onClick={() => setResults((l) => l.filter((r) => r.pinned))}>
          <Eraser size={15} />
        </IconButton>
        <IconButton
          label={t(layout === "row" ? "search.console.layoutColumn" : "search.console.layoutRow")}
          size="sm"
          onClick={() => setLayout(layout === "row" ? "column" : "row")}
        >
          {layout === "row" ? <Rows2 size={15} /> : <Columns2 size={15} />}
        </IconButton>
        <IconButton label={t("history.title")} size="sm" onClick={() => setHistoryOpen(true)}>
          <HistoryIcon size={15} />
        </IconButton>
        <div className="ml-auto truncate text-xs text-muted">{running ? t("query.running") : ""}</div>
        <ConnFlags conn={conn} />
      </div>

      <div className="relative min-h-0 flex-1">
        <SqlEditor
          key={mode}
          ref={editor}
          kind={conn.kind}
          language={mode === "rest" ? "search" : "sql"}
          searchIndices={indices}
          searchFields={fieldsOf}
          initial={doc.current}
          tables={mode === "rest" ? NO_TABLES : indexTables}
          fontSize={settings?.editor.fontSize ?? 13}
          fontFamily={settings?.editor.fontFamily}
          placeholder={t(mode === "rest" ? "search.console.placeholder" : "search.console.queryPlaceholder", { run: hotkey(km, "run") || "Ctrl+Enter", mode: QUERY_MODE_LABEL[mode] })}
          onChange={(v) => {
            doc.current = v;
            onDraft?.(v);
            if (linked) setDirty(changed());
          }}
          onChanges={mapRanges}
          onCursor={followCursor}
          onRun={() => run(false)}
          onRunAll={() => run(true)}
          onFormat={format}
          onSave={saveQuery}
          onStop={running ? stop : undefined}
        />
      </div>

      <div className="relative flex shrink-0 flex-col border-t border-line" style={{ height: `${height * 100}%` }}>
        <ResizeHandle spec={OUTPUT} side="top" size={height} onChange={setHeight} onCommit={commitHeight} />
        <SearchResults
          kind={conn.kind}
          items={results}
          layout={layout}
          focused={focused}
          onFocus={focusResult}
          onPin={(key) => update(key, { pinned: !results.find((r) => r.key === key)?.pinned })}
          onClose={(key) => setResults((l) => l.filter((r) => r.key !== key))}
          onSave={save}
        />
      </div>

      <HistoryDialog open={historyOpen} connId={conn.id} onClose={() => setHistoryOpen(false)} onPick={insert} dbLabel={() => ""} />
      <SavedQueryDialog task={queryTask} onClose={() => setQueryTask(null)} />
      {confirm && !confirm.deletes.length && (
        <Confirm
          open
          title={t("search.console.productionTitle")}
          message={t("search.console.productionMessage", { name: conn.name })}
          confirmText={t("query.run")}
          danger
          onConfirm={() => exec(confirm.list)}
          onClose={() => setConfirm(null)}
        />
      )}
      {confirm && confirm.deletes.length > 0 && (
        <Dialog
          open
          onClose={() => setConfirm(null)}
          title={t("search.index.delete")}
          footer={
            <>
              <Button onClick={() => setConfirm(null)}>{t("common.cancel")}</Button>
              <Button
                variant="danger"
                disabled={typed !== deleteNames}
                onClick={() => {
                  const list = confirm.list;
                  setConfirm(null);
                  exec(list);
                }}
              >
                {t("query.run")}
              </Button>
            </>
          }
        >
          <div className="flex flex-col gap-3 text-sm">
            <p>{t("search.console.deleteMessage", { names: deleteNames })}</p>
            <Field label={t("search.index.typeName")}>
              <Input mono autoFocus value={typed} placeholder={deleteNames} onChange={(e) => setTyped(e.target.value)} />
            </Field>
          </div>
        </Dialog>
      )}
    </div>
  );
}
