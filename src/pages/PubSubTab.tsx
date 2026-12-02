import { Download, Eraser, Pause, Play, Plus, Radio, Search, Send, Square, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import ConnFlags from "../components/ConnFlags";
import { CellFormat, CellFormatSwitch, MemberTable, blobText, type MemberRow } from "../components/KeyMembers";
import { Button, Confirm, Dialog, Empty, IconButton, Input, Segmented, Tag } from "../components/ui";
import { errorMessage, fileApi } from "../lib/api";
import { csvField } from "../lib/copyAs";
import { useDb } from "../lib/db";
import { fileStamp, formatClockMs, formatDateTimeMs, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { bytesLabel, kvApi, labelToBytes, type Bytes, type MonitorLine, type PubMessage, type ValueFormat, type WatchEvent } from "../lib/kv";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

/** 最多保留的消息或命令条数，更早的丢掉。 */
const MAX_ROWS = 10000;
const keepLast = <T,>(l: T[]) => (l.length > MAX_ROWS ? l.slice(-MAX_ROWS) : l);
/** 含通配符时按模式订阅（PSUBSCRIBE）。 */
const isPattern = (s: string) => /[*?[]/.test(s);

type Mode = "subscribe" | "monitor";

/** 键值数据库的发布订阅和 MONITOR：两个页面同时保留，切换时不会停止。 */
export default function PubSubTab({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  const [mode, setMode] = useState<Mode>("subscribe");
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-3 border-b border-line px-3">
        <Segmented
          value={mode}
          onChange={setMode}
          options={[
            { value: "subscribe", label: t("kv.pubsub.subscribe") },
            { value: "monitor", label: "MONITOR" },
          ]}
        />
        <div className="ml-auto" />
        <ConnFlags conn={conn} />
      </div>
      <div className={mode === "subscribe" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
        <Subscribe conn={conn} />
      </div>
      <div className={mode === "monitor" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
        <Monitor conn={conn} />
      </div>
    </div>
  );
}

/** 收到的条目：暂停时先存起来，继续时再显示；只保留最近 MAX_ROWS 条。 */
function useFeed<T>() {
  const [rows, setRows] = useState<T[]>([]);
  const [paused, setPausedState] = useState(false);
  const pausedRef = useRef(false);
  const held = useRef<T[]>([]);
  const [heldCount, setHeldCount] = useState(0);
  const [dropped, setDropped] = useState(0);
  const append = (items: T[]) => setRows((l) => keepLast(l.concat(items)));
  const push = (items: T[], lost: number) => {
    if (lost) setDropped((d) => d + lost);
    if (!items.length) return;
    if (!pausedRef.current) return append(items);
    held.current = keepLast(held.current.concat(items));
    setHeldCount(held.current.length);
  };
  const setPaused = (v: boolean) => {
    pausedRef.current = v;
    setPausedState(v);
    if (v || !held.current.length) return;
    append(held.current);
    held.current = [];
    setHeldCount(0);
  };
  const clear = () => {
    setRows([]);
    held.current = [];
    setHeldCount(0);
    setDropped(0);
  };
  return { rows, paused, setPaused, heldCount, dropped, push, clear };
}

/** 订阅或 MONITOR 的生命周期：每次开始换一个代号，已停止的那次推送来的事件不再处理；关闭标签时停止。 */
function useWatch(connId: string, onItems: (e: Exclude<WatchEvent, { kind: "closed" }>) => void) {
  const db = useDb();
  const [id, setIdState] = useState<string | null>(null);
  const idRef = useRef<string | null>(null);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const gen = useRef(0);
  const onItemsRef = useRef(onItems);
  onItemsRef.current = onItems;
  const setId = (v: string | null) => {
    idRef.current = v;
    setIdState(v);
  };

  const stop = () => {
    gen.current++;
    const cur = idRef.current;
    setId(null);
    if (cur) kvApi.watchStop(cur).catch(() => {});
  };

  const start = async (open: (onEvent: (e: WatchEvent) => void) => Promise<string>) => {
    stop();
    const mine = gen.current;
    let ended = false;
    setError(null);
    setStarting(true);
    try {
      if (!(await db.open(connId)) || gen.current !== mine) return;
      const wid = await open((e) => {
        if (gen.current !== mine) return;
        if (e.kind !== "closed") return onItemsRef.current(e);
        ended = true;
        setId(null);
        setError(e.error ? errorMessage(e.error) : null);
      });
      if (gen.current !== mine) kvApi.watchStop(wid).catch(() => {});
      else if (!ended) setId(wid);
    } catch (e) {
      if (gen.current === mine) setError(errorMessage(e));
    } finally {
      if (gen.current === mine) setStarting(false);
    }
  };

  useEffect(() => db.onClosed((c) => c === connId && stop()), [connId]);
  useEffect(
    () => () => {
      gen.current++;
      if (idRef.current) kvApi.watchStop(idRef.current).catch(() => {});
    },
    [],
  );
  return { id, idRef, starting, error, start, stop };
}

type FeedControl = Pick<ReturnType<typeof useFeed<unknown>>, "paused" | "setPaused" | "heldCount" | "clear">;

/** 暂停、清空和导出；放在两个页面的工具栏里。 */
function FeedTools({ feed, total, onExport }: { feed: FeedControl; total: number; onExport: () => void }) {
  const { t } = useI18n();
  return (
    <>
      <IconButton label={feed.paused ? t("kv.pubsub.resume") : t("kv.pubsub.pause")} size="sm" onClick={() => feed.setPaused(!feed.paused)}>
        {feed.paused ? <Play size={14} /> : <Pause size={14} />}
      </IconButton>
      <IconButton label={t("kv.pubsub.clear")} size="sm" disabled={!total && !feed.heldCount} onClick={feed.clear}>
        <Eraser size={14} />
      </IconButton>
      <IconButton label={t("kv.pubsub.export")} size="sm" disabled={!total} onClick={onExport}>
        <Download size={14} />
      </IconButton>
    </>
  );
}

function FeedStatus({ shown, total, heldCount, dropped }: { shown: number; total: number; heldCount: number; dropped: number }) {
  const { t } = useI18n();
  const parts = [shown === total ? t("kv.pubsub.count", { count: formatNumber(total) }) : t("kv.pubsub.matched", { shown: formatNumber(shown), count: formatNumber(total) })];
  if (heldCount) parts.push(t("kv.pubsub.held", { count: formatNumber(heldCount) }));
  if (dropped) parts.push(t("kv.pubsub.dropped", { count: formatNumber(dropped) }));
  return (
    <span className="ml-auto shrink-0 tabular-nums" title={t("kv.pubsub.keepHint", { count: formatNumber(MAX_ROWS) })}>
      {parts.join(" · ")}
    </span>
  );
}

const matches = (q: string, values: string[]) => {
  const s = q.trim().toLowerCase();
  return !s || values.some((v) => v.toLowerCase().includes(s));
};

async function exportCsv(name: string, head: string[], rows: string[][], toast: ReturnType<typeof useToast>, t: ReturnType<typeof useI18n>["t"]) {
  const text = [head, ...rows].map((r) => r.map(csvField).join(",")).join("\r\n");
  try {
    const path = await fileApi.saveText(`${name}-${fileStamp(Date.now())}.csv`, "\ufeff" + text);
    if (path) toast.success(t("kv.pubsub.exported", { path }));
  } catch (e) {
    toast.error(e);
  }
}

// ---------- 订阅 ----------

interface Target {
  text: string;
  pattern: boolean;
}

let msgSeq = 0;
type Msg = PubMessage & { id: number };

function Subscribe({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  const toast = useToast();
  const [targets, setTargets] = useState<Target[]>([]);
  const [input, setInput] = useState("");
  const [q, setQ] = useState("");
  const [fmt, setFmt] = useState<ValueFormat>("text");
  const [channelsOpen, setChannelsOpen] = useState(false);
  const feed = useFeed<Msg>();
  const watch = useWatch(conn.id, (e) => e.kind === "messages" && feed.push(e.items.map((m) => ({ ...m, id: ++msgSeq })), e.dropped));
  const running = !!watch.id;

  const split = (list: Target[]) => ({
    channels: list.filter((x) => !x.pattern).map((x) => labelToBytes(x.text)),
    patterns: list.filter((x) => x.pattern).map((x) => labelToBytes(x.text)),
  });

  const start = () => {
    const { channels, patterns } = split(targets);
    watch.start((onEvent) => kvApi.subscribe(conn.id, channels, patterns, onEvent));
  };

  const update = async (list: Target[], add: boolean) => {
    const wid = watch.idRef.current;
    if (!wid || !list.length) return true;
    const { channels, patterns } = split(list);
    try {
      await kvApi.watchUpdate(wid, channels, patterns, add);
      return true;
    } catch (e) {
      toast.error(e);
      return false;
    }
  };

  const add = async (texts: string[]) => {
    const fresh = [...new Set(texts.map((s) => s.trim()).filter(Boolean))]
      .filter((s) => !targets.some((x) => x.text === s))
      .map((text) => ({ text, pattern: isPattern(text) }));
    if (!fresh.length || !(await update(fresh, true))) return;
    setTargets((l) => [...l, ...fresh]);
  };

  const remove = async (x: Target) => {
    if (!(await update([x], false))) return;
    setTargets((l) => l.filter((y) => y.text !== x.text));
  };

  const visible = useMemo(
    () => feed.rows.filter((m) => matches(q, [bytesLabel(m.channel), m.pattern ? bytesLabel(m.pattern) : "", blobText(m.payload, "text")])).reverse(),
    [feed.rows, q],
  );
  const columns = [{ label: t("kv.pubsub.time") }, { label: t("kv.pubsub.channel") }, { label: t("kv.pubsub.pattern") }, { label: t("kv.pubsub.message") }];
  const rows = useMemo<MemberRow[]>(
    () => visible.map((m) => ({ id: String(m.id), cells: [formatClockMs(m.at), { plain: m.channel }, m.pattern ? { plain: m.pattern } : "", { blob: m.payload }] })),
    [visible],
  );

  const exportRows = () =>
    exportCsv(
      "messages",
      columns.map((c) => c.label),
      visible.map((m) => [formatDateTimeMs(m.at), bytesLabel(m.channel), m.pattern ? bytesLabel(m.pattern) : "", blobText(m.payload, fmt)]),
      toast,
      t,
    );

  return (
    <>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        {running ? (
          <Button size="sm" variant="danger" icon={<Square size={11} />} onClick={watch.stop}>
            {t("kv.pubsub.stop")}
          </Button>
        ) : (
          <Button size="sm" variant="primary" icon={<Play size={13} />} disabled={!targets.length || watch.starting} onClick={start}>
            {t("kv.pubsub.start")}
          </Button>
        )}
        <Input
          className="h-7 w-72 font-mono text-xs"
          placeholder={t("kv.pubsub.addPlaceholder")}
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter" || !input.trim()) return;
            e.preventDefault();
            add([input]).then(() => setInput(""));
          }}
        />
        <Button size="sm" icon={<Plus size={13} />} disabled={!input.trim()} onClick={() => add([input]).then(() => setInput(""))}>
          {t("kv.pubsub.add")}
        </Button>
        <Button size="sm" icon={<Radio size={13} />} onClick={() => setChannelsOpen(true)}>
          {t("kv.pubsub.activeChannels")}
        </Button>
        <span className="ml-auto truncate text-xs text-muted">
          {watch.starting
            ? t("kv.pubsub.starting")
            : running
              ? t("kv.pubsub.running", { count: targets.length })
              : watch.error
                ? ""
                : t("kv.pubsub.stopped")}
        </span>
      </div>
      {(targets.length > 0 || watch.error) && (
        <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-line px-3 py-1.5">
          {targets.map((x) => (
            <span key={x.text} className="flex max-w-80 items-center gap-1 rounded bg-subtle py-0.5 pr-0.5 pl-1.5 font-mono text-xs">
              <span className="truncate" title={x.text}>
                {x.text}
              </span>
              {x.pattern && <Tag>{t("kv.pubsub.patternTag")}</Tag>}
              <button type="button" className="rounded p-0.5 text-muted hover:bg-line hover:text-ink" aria-label={t("common.delete")} onClick={() => remove(x)}>
                <X size={11} />
              </button>
            </span>
          ))}
          {watch.error && (
            <span className="flex items-center gap-2 text-xs text-red-600 dark:text-red-400">
              {watch.error}
              {targets.length > 0 && (
                <button type="button" className="text-accent hover:underline" onClick={start}>
                  {t("kv.pubsub.restart")}
                </button>
              )}
            </span>
          )}
        </div>
      )}
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
        <FeedTools feed={feed} total={feed.rows.length} onExport={exportRows} />
        <Input
          className="h-7 w-56 text-xs"
          placeholder={t("kv.pubsub.filter")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={12} className="mr-1.5 text-muted" />}
        />
        <CellFormatSwitch value={fmt} onChange={setFmt} />
        <FeedStatus shown={visible.length} total={feed.rows.length} heldCount={feed.heldCount} dropped={feed.dropped} />
      </div>
      <CellFormat.Provider value={fmt}>
        {feed.rows.length === 0 ? (
          <div className="min-h-0 flex-1">
            <Empty icon={<Radio size={22} />} title={t("kv.pubsub.noMessages")} desc={t("kv.pubsub.noMessagesDesc")} />
          </div>
        ) : (
          <MemberTable columns={columns} rows={rows} ro empty={t("kv.pubsub.noMatch")} />
        )}
      </CellFormat.Provider>
      <Publish conn={conn} />
      <ActiveChannels conn={conn} open={channelsOpen} onClose={() => setChannelsOpen(false)} onPick={(names) => add(names)} />
    </>
  );
}

/** 页面底部的发布栏。 */
function Publish({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [channel, setChannel] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const ro = !!conn.readOnly;

  const send = async () => {
    setBusy(true);
    try {
      if (!(await db.open(conn.id))) return;
      const n = await kvApi.publish(conn.id, labelToBytes(channel), labelToBytes(message));
      toast.success(t("kv.pubsub.published", { count: n }));
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };
  const submit = () => {
    if (!channel || busy || ro) return;
    if (conn.production) setConfirm(true);
    else send();
  };

  return (
    <div className="flex shrink-0 items-center gap-2 border-t border-line px-3 py-2" title={ro ? t("kv.pubsub.readOnly") : undefined}>
      <Input className="h-7 w-56 font-mono text-xs" placeholder={t("kv.pubsub.channel")} value={channel} disabled={ro} onChange={(e) => setChannel(e.target.value)} />
      <Input
        className="h-7 font-mono text-xs"
        placeholder={t("kv.pubsub.messagePlaceholder")}
        value={message}
        disabled={ro}
        onChange={(e) => setMessage(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Enter") return;
          e.preventDefault();
          submit();
        }}
      />
      <Button size="sm" variant="primary" icon={<Send size={13} />} disabled={!channel || busy || ro} onClick={submit}>
        {t("kv.pubsub.publish")}
      </Button>
      <Confirm
        open={confirm}
        title={t("kv.console.productionTitle")}
        message={t("kv.pubsub.productionPublish", { name: conn.name })}
        confirmText={t("kv.pubsub.publish")}
        danger
        onConfirm={send}
        onClose={() => setConfirm(false)}
      />
    </div>
  );
}

/** 有订阅者的频道（PUBSUB CHANNELS），可以选中后订阅。 */
function ActiveChannels({ conn, open, onClose, onPick }: { conn: ConnView; open: boolean; onClose: () => void; onPick: (names: string[]) => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [pattern, setPattern] = useState("");
  const [list, setList] = useState<[Bytes, number][] | null>(null);
  const [loading, setLoading] = useState(false);
  const [picked, setPicked] = useState<Set<string>>(new Set());

  const load = async () => {
    setLoading(true);
    try {
      if (!(await db.open(conn.id))) return;
      setList(await kvApi.channels(conn.id, pattern.trim() || "*"));
      setPicked(new Set());
    } catch (e) {
      toast.error(e);
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => {
    if (open) load();
  }, [open]);

  const toggle = (name: string) =>
    setPicked((s) => {
      const n = new Set(s);
      if (!n.delete(name)) n.add(name);
      return n;
    });

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t("kv.pubsub.activeChannels")}
      width="max-w-lg"
      divided
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant="primary"
            disabled={!picked.size}
            onClick={() => {
              onPick([...picked]);
              onClose();
            }}
          >
            {t("kv.pubsub.subscribePicked", { count: picked.size })}
          </Button>
        </>
      }
    >
      <div className="flex items-center gap-2">
        <Input
          className="h-8 font-mono text-xs"
          placeholder={t("kv.pubsub.channelPattern")}
          value={pattern}
          onChange={(e) => setPattern(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && load()}
        />
        <Button size="sm" disabled={loading} onClick={load}>
          {t("common.refresh")}
        </Button>
      </div>
      <div className="mt-3 max-h-80 overflow-y-auto rounded-lg border border-line">
        {!list || !list.length ? (
          <div className="px-3 py-8 text-center text-xs text-muted">{loading ? t("common.loading") : t("kv.pubsub.noChannels")}</div>
        ) : (
          list.map(([name, subs]) => {
            const label = bytesLabel(name);
            return (
              <label key={label} className="flex cursor-pointer items-center gap-2 border-b border-line/60 px-3 py-1.5 text-xs last:border-b-0 hover:bg-subtle">
                <input type="checkbox" checked={picked.has(label)} onChange={() => toggle(label)} />
                <span className="min-w-0 flex-1 truncate font-mono" title={label}>
                  {label}
                </span>
                <span className="shrink-0 text-muted tabular-nums">{t("kv.pubsub.subscribers", { count: subs })}</span>
              </label>
            );
          })
        )}
      </div>
      <div className="mt-2 text-xs text-muted">{t("kv.pubsub.channelsHint")}</div>
    </Dialog>
  );
}

// ---------- MONITOR ----------

let lineSeq = 0;
type Line = MonitorLine & { id: number };

function Monitor({ conn }: { conn: ConnView }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [q, setQ] = useState("");
  const [confirm, setConfirm] = useState(false);
  const feed = useFeed<Line>();
  const watch = useWatch(conn.id, (e) => e.kind === "monitor" && feed.push(e.items.map((m) => ({ ...m, id: ++lineSeq })), e.dropped));
  const running = !!watch.id;
  const cluster = db.states[conn.id]?.info?.kv?.mode === "cluster";

  const start = () => watch.start((onEvent) => kvApi.monitor(conn.id, onEvent));

  const visible = useMemo(() => feed.rows.filter((m) => matches(q, [m.command, m.client, m.db])).reverse(), [feed.rows, q]);
  const columns = [{ label: t("kv.pubsub.time") }, { label: t("kv.pubsub.db"), numeric: true }, { label: t("kv.pubsub.client") }, { label: t("kv.pubsub.command") }];
  const rows = useMemo<MemberRow[]>(() => visible.map((m) => ({ id: String(m.id), cells: [formatClockMs(m.at), m.db, m.client, m.command] })), [visible]);

  const exportRows = () =>
    exportCsv(
      "monitor",
      columns.map((c) => c.label),
      visible.map((m) => [formatDateTimeMs(m.at), m.db, m.client, m.command]),
      toast,
      t,
    );

  return (
    <>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
        {running ? (
          <Button size="sm" variant="danger" icon={<Square size={11} />} onClick={watch.stop}>
            {t("kv.pubsub.stop")}
          </Button>
        ) : (
          <Button size="sm" variant="primary" icon={<Play size={13} />} disabled={watch.starting} onClick={() => (conn.production ? setConfirm(true) : start())}>
            {t("kv.pubsub.start")}
          </Button>
        )}
        <FeedTools feed={feed} total={feed.rows.length} onExport={exportRows} />
        <Input
          className="h-7 w-64 text-xs"
          placeholder={t("kv.pubsub.monitorFilter")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={12} className="mr-1.5 text-muted" />}
        />
        {watch.error && (
          <span className="flex min-w-0 items-center gap-2 text-red-600 dark:text-red-400">
            <span className="truncate" title={watch.error}>
              {watch.error}
            </span>
            <button type="button" className="shrink-0 text-accent hover:underline" onClick={start}>
              {t("kv.pubsub.restart")}
            </button>
          </span>
        )}
        {running && <span className="shrink-0 text-amber-700 dark:text-amber-400">{t("kv.pubsub.monitorRunning")}</span>}
        <FeedStatus shown={visible.length} total={feed.rows.length} heldCount={feed.heldCount} dropped={feed.dropped} />
      </div>
      {feed.rows.length === 0 ? (
        <div className="min-h-0 flex-1">
          <Empty
            icon={<Radio size={22} />}
            title={t("kv.pubsub.noCommands")}
            desc={t("kv.pubsub.monitorHint") + (cluster ? " " + t("kv.pubsub.monitorCluster") : "")}
          />
        </div>
      ) : (
        <MemberTable columns={columns} rows={rows} ro empty={t("kv.pubsub.noMatch")} />
      )}
      <Confirm
        open={confirm}
        title={t("kv.pubsub.monitorConfirmTitle")}
        message={t("kv.pubsub.monitorConfirm", { name: conn.name })}
        confirmText={t("kv.pubsub.start")}
        danger
        onConfirm={start}
        onClose={() => setConfirm(false)}
      />
    </>
  );
}