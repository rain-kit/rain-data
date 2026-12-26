import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, ChevronLeft, ChevronRight, Copy, Loader2, Pencil, Plus, RefreshCw, Scissors, Trash2, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import ConnFlags from "../components/ConnFlags";
import HexView from "../components/HexView";
import KvDecode from "../components/KvDecode";
import {
  CellFormat,
  CellFormatSwitch,
  EditDialog,
  LoadMore,
  MemberList,
  SearchBox,
  StageBar,
  type EditReq,
  type MemberCell,
  type MemberRow,
} from "../components/KeyMembers";
import KeyTypeIcon from "../components/KeyTypeIcon";
import KvDialog, { textareaClass, type KvTask } from "../components/KvDialogs";
import { Button, Confirm, cx, Dialog, Empty, Field, IconButton, Input, Segmented, Select, Switch } from "../components/ui";
import { ErrorCode, errorCode } from "../lib/api";
import { useDb } from "../lib/db";
import { formatBytes, formatTtl, reformatJson, keepEol } from "../lib/format";
import { useI18n } from "../lib/i18n";
import {
  blobBinary,
  blobBytes,
  blobLabel,
  blobLen,
  blobTruncated,
  bytesId,
  bytesLabel,
  bytesOf,
  expectOf,
  base64Of,
  hexOf,
  isBinary,
  keyCommand,
  keyPrefix,
  kvApi,
  parseBase64,
  saveFormat,
  savedFormat,
  showBytes,
  toBytes,
  type Bytes,
  type Expect,
  type FieldValue,
  type KeyInfo,
  type KvBlob,
  type KvOp,
  type Members,
  type PendingEntry,
  type ScoredMember,
  type StreamConsumer,
  type StreamEntry,
  type StreamGroup,
  type ValueFormat,
} from "../lib/kv";
import { kvConfig } from "../lib/kvStore";
import type { TabFact } from "../lib/runStatus";
import { useToast } from "../lib/store";
import type { ConnView } from "../lib/types";

/** 每次读取的成员数。 */
const PAGE = 200;
/** list 每页的元素数。 */
const LIST_PAGE = 100;
const AUTO_REFRESH_MS = 5000;

interface Props {
  conn: ConnView;
  db: number;
  name: Bytes;
  keyType: string;
  onDirty: (dirty: boolean) => void;
  /** 键的类型和打开时不同（被删除后重建）。 */
  onType: (type: string) => void;
  onOpenConsole: (text: string) => void;
  /** 显示在底部栏的长度、编码和内存，没有时为 null。 */
  onFacts: (facts: TabFact[] | null) => void;
}

interface ViewCtx {
  conn: ConnView;
  db: number;
  name: Bytes;
  ro: boolean;
  info: KeyInfo;
  /** 提交暂存的修改，成功时返回 true。 */
  commit: (ops: KvOp[]) => Promise<boolean>;
  /** 生产环境上写入前确认，其他连接直接返回 true。 */
  confirmWrite: () => Promise<boolean>;
  setDirty: (dirty: boolean) => void;
  fail: (e: unknown) => void;
  /** 不经暂存直接修改后（如修剪 stream）重新读取类型、长度等信息。 */
  reloadInfo: () => void;
  /** 显示提交这些修改时会执行的命令。 */
  preview: (ops: KvOp[]) => void;
  /** 自动刷新时加一，视图保留当前的搜索、分页和已加载的数量重新读取。 */
  tick: number;
  /** 顶部一行右侧放视图自己的显示格式选择的位置。 */
  toolbar: HTMLElement | null;
  /** 这个键名前缀上次选择的显示格式。 */
  format: ValueFormat | undefined;
  setFormat: (f: ValueFormat) => void;
}

/** 键详情标签：类型、TTL、长度等信息，按类型查看和编辑值。 */
export default function KeyTab({ conn, db: dbNo, name, keyType, onDirty, onType, onOpenConsole, onFacts }: Props) {
  const { t, locale } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [info, setInfo] = useState<KeyInfo | null>(null);
  const [missing, setMissing] = useState(false);
  const [loading, setLoading] = useState(false);
  const [task, setTask] = useState<KvTask | null>(null);
  /** 重新读取时加一，值视图重新挂载并丢掉暂存的修改。 */
  const [version, setVersion] = useState(0);
  const [dirty, setDirtyState] = useState(false);
  const [discard, setDiscard] = useState<(() => void) | null>(null);
  const [asking, setAsking] = useState(false);
  const [previewText, setPreviewText] = useState<string | null>(null);
  const answer = useRef<((ok: boolean) => void) | null>(null);
  const [auto, setAuto] = useState(false);
  const [tick, setTick] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const [toolbar, setToolbar] = useState<HTMLDivElement | null>(null);
  const ro = !!conn.readOnly;

  useEffect(() => onDirty(dirty), [dirty]);

  // 长度、编码和内存显示在底部栏。
  useEffect(() => {
    if (!info || missing) return onFacts(null);
    const list: TabFact[] = [];
    if (info.len !== null)
      list.push({ label: info.type === "string" ? t("kv.info.size") : t("kv.info.len"), value: info.type === "string" ? formatBytes(info.len) : String(info.len) });
    if (info.encoding) list.push({ label: t("kv.info.encoding"), value: info.encoding });
    if (info.memory !== null) list.push({ label: t("kv.info.memory"), value: formatBytes(info.memory) });
    onFacts(list);
  }, [info, missing, locale]);

  const fail = (e: unknown) => {
    const code = errorCode(e);
    if (code === ErrorCode.kvKeyNotFound) setMissing(true);
    else if (code === ErrorCode.sessionNotFound) db.forget(conn.id);
    else toast.error(e);
  };

  const loadInfo = async () => {
    setLoading(true);
    try {
      if (!(await db.open(conn.id))) return;
      const i = await kvApi.keyInfo(conn.id, dbNo, name);
      setInfo(i);
      setMissing(false);
      if (i.type !== keyType) onType(i.type);
    } catch (e) {
      fail(e);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadInfo();
  }, [bytesId(name)]);

  const reload = () => {
    const go = () => {
      setDirtyState(false);
      setVersion((v) => v + 1);
      loadInfo();
    };
    if (dirty) setDiscard(() => go);
    else go();
  };

  const askProduction = () =>
    new Promise<boolean>((resolve) => {
      answer.current = resolve;
      setAsking(true);
    });
  const reply = (ok: boolean) => {
    answer.current?.(ok);
    answer.current = null;
  };

  const confirmWrite = async () => !conn.production || askProduction();

  // 有未提交的修改、打开了对话框、正在读取或标签不在前台时跳过这一次。
  const idle = useRef(false);
  idle.current = !dirty && !task && !discard && !asking && previewText === null && !loading;
  const latestInfo = useRef(loadInfo);
  latestInfo.current = loadInfo;
  useEffect(() => {
    if (!auto) return;
    const timer = setInterval(() => {
      if (!idle.current || document.hidden || !root.current?.offsetParent) return;
      latestInfo.current();
      setTick((n) => n + 1);
    }, AUTO_REFRESH_MS);
    return () => clearInterval(timer);
  }, [auto]);

  /** 修改过期时间，ms 为 null 时改为不过期；成功时返回 true。 */
  const saveTtl = async (ms: number | null) => {
    if (!(await confirmWrite())) return false;
    try {
      await kvApi.expire(conn.id, dbNo, name, ms);
      toast.success(t("kv.ttl.saved"));
      loadInfo();
      return true;
    } catch (e) {
      fail(e);
      return false;
    }
  };

  const commit = async (ops: KvOp[]) => {
    if (!ops.length) return true;
    if (!(await confirmWrite())) return false;
    try {
      await kvApi.apply(conn.id, dbNo, name, ops);
      toast.success(t("kv.stage.committed"));
      loadInfo();
      return true;
    } catch (e) {
      if (errorCode(e) === ErrorCode.kvKeyChanged) toast.error(t("err.kvKeyChanged"));
      else fail(e);
      return false;
    }
  };

  const preview = async (ops: KvOp[]) => {
    if (!ops.length) return;
    try {
      setPreviewText((await kvApi.preview(conn.id, dbNo, name, ops)).join("\n"));
    } catch (e) {
      fail(e);
    }
  };

  const prefix = keyPrefix(name, kvConfig(conn).separator);
  const [format, setFormatState] = useState(() => savedFormat(conn.id, prefix));
  useEffect(() => setFormatState(savedFormat(conn.id, prefix)), [conn.id, prefix]);
  const setFormat = (f: ValueFormat) => {
    setFormatState(f);
    saveFormat(conn.id, prefix, f);
  };

  const ctx: ViewCtx | null = info && { conn, db: dbNo, name, ro, info, commit, confirmWrite, setDirty: setDirtyState, fail, reloadInfo: loadInfo, preview, tick, toolbar, format, setFormat };
  const type = info?.type ?? keyType;
  const members = !!info && ["hash", "list", "set", "zset", "stream"].includes(info.type);

  return (
    <div ref={root} className="flex h-full min-h-0 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="shrink-0 rounded bg-subtle px-2 py-0.5 font-mono text-xs leading-4 font-medium text-muted">{type}</span>
        <span className="selectable min-w-0 truncate font-mono text-[13px] font-medium" title={bytesLabel(name)}>
          {bytesLabel(name)}
        </span>
        <IconButton label={t("kv.rename.menu")} size="sm" className="-ml-1.5 shrink-0" disabled={ro || !info} onClick={() => setTask({ type: "rename", conn, db: dbNo, key: name })}>
          <Pencil size={13} />
        </IconButton>
        {info && <TtlInput ttl={info.ttl} ro={ro} onSave={saveTtl} />}
        <div className="ml-auto flex shrink-0 items-center gap-0.5">
          <div ref={setToolbar} className="mr-2 flex items-center empty:hidden">
            {members && <CellFormatSwitch value={format ?? "text"} onChange={setFormat} />}
          </div>
          <div className="group relative">
            <IconButton label={t("common.refresh")} size="sm" className={cx(auto && "bg-green-500/10")} disabled={loading && !auto} onClick={reload}>
              <RefreshCw size={14} className={cx("text-green-600 dark:text-green-500", loading && "animate-spin")} />
            </IconButton>
            <div className="invisible absolute top-full right-0 z-30 pt-1.5 opacity-0 transition-opacity group-focus-within:visible group-focus-within:opacity-100 group-hover:visible group-hover:opacity-100">
              <label className="flex items-center gap-3 rounded-lg border border-line bg-surface px-3 py-2 text-xs whitespace-nowrap shadow-lg" title={t("kv.autoRefreshHint")}>
                <span className="flex items-center gap-1.5 text-ink">
                  <RefreshCw size={12} className="text-muted" />
                  {t("kv.autoRefresh")}
                </span>
                <Switch checked={auto} onChange={setAuto} label={t("kv.autoRefresh")} />
              </label>
            </div>
          </div>
          <IconButton label={t("common.delete")} size="sm" tone="danger" disabled={ro || !info} onClick={() => setTask({ type: "delete", conn, db: dbNo, keys: [name] })}>
            <Trash2 size={14} />
          </IconButton>
          <ConnFlags conn={conn} />
        </div>
      </div>

      {missing ? (
        <Empty icon={<KeyTypeIcon type={type} size={22} />} title={t("kv.missing")} desc={t("kv.missingDesc")} action={<Button onClick={reload}>{t("common.refresh")}</Button>} />
      ) : !ctx ? null : (
        <CellFormat.Provider value={format ?? "text"}>
          <div key={version} className="flex min-h-0 flex-1 flex-col">
            {ctx.info.type === "string" ? (
              <StringView ctx={ctx} />
            ) : ctx.info.type === "hash" ? (
              <HashView ctx={ctx} />
            ) : ctx.info.type === "list" ? (
              <ListView ctx={ctx} />
            ) : ctx.info.type === "set" ? (
              <SetView ctx={ctx} />
            ) : ctx.info.type === "zset" ? (
              <ZsetView ctx={ctx} />
            ) : ctx.info.type === "stream" ? (
              <StreamView ctx={ctx} />
            ) : (
              <Empty
                icon={<KeyTypeIcon type={type} size={22} />}
                title={t("kv.otherType", { type })}
                desc={t("kv.otherTypeDesc")}
                action={<Button onClick={() => onOpenConsole(keyCommand(type, name))}>{t("kv.openInConsole")}</Button>}
              />
            )}
          </div>
        </CellFormat.Provider>
      )}

      <KvDialog
        task={task}
        onClose={() => {
          if (task?.type === "ttl") loadInfo();
          setTask(null);
        }}
      />
      <Confirm
        open={!!discard}
        title={t("kv.stage.discardTitle")}
        message={t("tab.dirtyMessage")}
        confirmText={t("kv.stage.discard")}
        danger
        onConfirm={() => discard?.()}
        onClose={() => setDiscard(null)}
      />
      <Dialog
        open={previewText !== null}
        onClose={() => setPreviewText(null)}
        title={t("kv.stage.preview")}
        width="max-w-3xl"
        footer={
          <>
            <Button
              icon={<Copy size={14} />}
              onClick={() =>
                previewText &&
                writeText(previewText)
                  .then(() => toast.success(t("common.copied")))
                  .catch(toast.error)
              }
            >
              {t("common.copy")}
            </Button>
            <Button variant="primary" onClick={() => setPreviewText(null)}>
              {t("common.close")}
            </Button>
          </>
        }
      >
        <pre className="selectable mb-2 max-h-[60vh] overflow-auto rounded-lg border border-line bg-subtle/40 p-3 font-mono text-[13px] whitespace-pre-wrap break-all">{previewText}</pre>
        <div className="mb-1 text-xs text-muted">{t("kv.stage.previewHint")}</div>
      </Dialog>
      <Confirm
        open={asking}
        title={t("kv.stage.productionTitle")}
        message={t("kv.stage.productionMessage", { name: conn.name })}
        confirmText={t("kv.stage.commit")}
        danger
        onConfirm={() => reply(true)}
        onClose={() => {
          reply(false);
          setAsking(false);
        }}
      />
    </div>
  );
}

/** 过期时间输入框：剩余秒数，-1 表示不过期，旁边显示换算后的时长。点 ✓（或回车）才修改，点 ×（或 Esc）还原。 */
function TtlInput({ ttl, ro, onSave }: { ttl: number; ro: boolean; onSave: (ms: number | null) => Promise<boolean> }) {
  const { t } = useI18n();
  const current = ttl < 0 ? "-1" : String(Math.ceil(ttl / 1000));
  const [text, setText] = useState(current);
  const [saving, setSaving] = useState(false);
  // 输入框里改过的值不被刷新覆盖。
  const prev = useRef(current);
  useEffect(() => {
    setText((s) => (s.trim() === prev.current ? current : s));
    prev.current = current;
  }, [current]);
  const v = text.trim();
  const secs = /^(-1|[1-9]\d*)$/.test(v) ? Number(v) : null;
  const dirty = v !== current;
  const save = async () => {
    if (secs === null || !dirty || saving) return;
    setSaving(true);
    if (!(await onSave(secs < 0 ? null : secs * 1000))) setText(current);
    setSaving(false);
  };
  const btn = "flex w-7 items-center justify-center transition-colors disabled:pointer-events-none disabled:opacity-30";
  return (
    <div className="ml-2 flex shrink-0 items-center gap-2 text-xs">
      <div
        title={t("kv.ttl.inputHint")}
        className={cx(
          "flex h-7 items-stretch overflow-hidden rounded-md border bg-surface transition-colors focus-within:ring-3",
          secs === null ? "border-red-500 focus-within:ring-red-500/15" : "border-line focus-within:border-accent focus-within:ring-accent/15",
        )}
      >
        <span className="flex items-center border-r border-line bg-subtle px-2 text-muted">{t("kv.info.ttl")}</span>
        <input
          className="w-20 bg-transparent px-2 font-mono text-ink outline-none disabled:opacity-60"
          spellCheck={false}
          autoComplete="off"
          value={text}
          disabled={ro || saving}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") save();
            else if (e.key === "Escape") setText(current);
          }}
        />
        {!ro && (
          <>
            <button type="button" className={cx(btn, "text-muted hover:text-ink")} title={t("kv.ttl.revert")} disabled={!dirty || saving} onClick={() => setText(current)}>
              <X size={13} />
            </button>
            <button type="button" className={cx(btn, "text-accent hover:bg-accent/10")} title={t("kv.ttl.apply")} disabled={!dirty || secs === null || saving} onClick={save}>
              {saving ? <Loader2 size={13} className="animate-spin" /> : <Check size={14} />}
            </button>
          </>
        )}
      </div>
      <span className={cx("whitespace-nowrap", secs === null ? "text-red-600 dark:text-red-400" : "text-muted")}>
        {secs === null ? t("kv.ttl.invalid") : secs < 0 ? t("kv.noExpire") : formatTtl(secs * 1000)}
      </span>
    </div>
  );
}

// ---------- 暂存 ----------

/** 按 ID 暂存的修改；提交或撤销后清空。 */
function useStage<T>(setDirty: (v: boolean) => void) {
  const [map, setMap] = useState(new Map<string, T>());
  useEffect(() => setDirty(map.size > 0), [map]);
  return {
    map,
    put: (id: string, v: T) => setMap((m) => new Map(m).set(id, v)),
    drop: (id: string) =>
      setMap((m) => {
        const next = new Map(m);
        next.delete(id);
        return next;
      }),
    clear: () => setMap(new Map()),
  };
}

/** 提交时的忙碌状态，成功后调用 done。 */
function useCommit(ctx: ViewCtx) {
  const [busy, setBusy] = useState(false);
  const run = async (ops: KvOp[], done: () => void) => {
    setBusy(true);
    try {
      if (await ctx.commit(ops)) done();
    } finally {
      setBusy(false);
    }
  };
  return { busy, run };
}

/** 用游标分批读取（HSCAN、SSCAN、ZSCAN），去掉重复返回的成员。 */
function useScan<T>(fetch: (cursor: string, pattern: string) => Promise<Members<T>>, idOf: (x: T) => string, fail: (e: unknown) => void) {
  const [state, setState] = useState({ items: [] as T[], cursor: "0", done: false, loading: false, pattern: "" });
  const ref = useRef(state);
  ref.current = state;
  const gen = useRef(0);
  const ids = useRef(new Set<string>());
  const load = async (first: boolean, pattern?: string) => {
    const g = first ? ++gen.current : gen.current;
    const pat = pattern ?? ref.current.pattern;
    let cursor = first ? "0" : ref.current.cursor;
    let items = first ? [] : ref.current.items;
    if (first) ids.current = new Set();
    setState((s) => ({ ...s, loading: true, pattern: pat, ...(first ? { items: [], done: false } : {}) }));
    try {
      let got = 0;
      for (let i = 0; i < 20; i++) {
        const r = await fetch(cursor, pat);
        if (g !== gen.current) return;
        const fresh = r.items.filter((x) => {
          const id = idOf(x);
          if (ids.current.has(id)) return false;
          ids.current.add(id);
          return true;
        });
        items = [...items, ...fresh];
        got += fresh.length;
        cursor = r.cursor ?? "0";
        if (cursor === "0" || got >= PAGE) break;
      }
      setState({ items, cursor, done: cursor === "0", loading: false, pattern: pat });
    } catch (e) {
      if (g !== gen.current) return;
      setState((s) => ({ ...s, loading: false }));
      fail(e);
    }
  };
  /** 按当前的模式从头重新读取，至少读到已加载的数量；读完前保留原来的列表。 */
  const refresh = async () => {
    const g = ++gen.current;
    const pat = ref.current.pattern;
    const want = Math.max(PAGE, ref.current.items.length);
    const seen = new Set<string>();
    const items: T[] = [];
    let cursor = "0";
    try {
      for (let i = 0; i < 20 * Math.ceil(want / PAGE); i++) {
        const r = await fetch(cursor, pat);
        if (g !== gen.current) return;
        for (const x of r.items) {
          const id = idOf(x);
          if (seen.has(id)) continue;
          seen.add(id);
          items.push(x);
        }
        cursor = r.cursor ?? "0";
        if (cursor === "0" || items.length >= want) break;
      }
      ids.current = seen;
      setState({ items, cursor, done: cursor === "0", loading: false, pattern: pat });
    } catch (e) {
      if (g === gen.current) fail(e);
    }
  };
  return { ...state, load, refresh };
}

/** 自动刷新时（ctx.tick 变化）调用 f。 */
function useTick(ctx: ViewCtx, f: () => void) {
  useEffect(() => {
    if (ctx.tick) f();
  }, [ctx.tick]);
}

// ---------- string ----------

function StringView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const [value, setValue] = useState<KvBlob | null>(null);
  const [mode, setModeState] = useState<ValueFormat | "decode">(ctx.format ?? "text");
  const [draft, setDraft] = useState<Bytes>("");
  /** Base64 输入框的内容；格式不对时 draft 保持上一次正确的值。 */
  const [b64, setB64] = useState("");
  const { busy, run } = useCommit(ctx);

  const draftRef = useRef(draft);
  draftRef.current = draft;
  /** base 是开始读取（或保存）时的内容，期间又输入过时保留输入的内容。 */
  const load = async (first: boolean, base = draftRef.current) => {
    try {
      const v = await kvApi.string(ctx.conn.id, ctx.db, ctx.name);
      setValue(v);
      if (!first && draftRef.current !== base) return;
      setDraft(blobBytes(v));
      setB64(base64Of(bytesOf(blobBytes(v))));
      if (first && !ctx.format && blobBinary(v)) setModeState("hex");
    } catch (e) {
      ctx.fail(e);
    }
  };
  useEffect(() => {
    load(true);
  }, []);
  useTick(ctx, () => load(false));

  const setMode = (m: ValueFormat | "decode") => {
    if (m === "base64") setB64(base64Of(bytesOf(draft)));
    setModeState(m);
    if (m !== "decode") ctx.setFormat(m);
  };

  const original = value ? blobBytes(value) : "";
  const writable = !!value && !ctx.ro && !blobTruncated(value);
  const b64Bad = mode === "base64" && parseBase64(b64) === null;
  const changed = writable && bytesId(draft) !== bytesId(original);
  useEffect(() => ctx.setDirty(changed), [changed]);
  const canSave = changed && !b64Bad;

  const json = (() => {
    if (mode !== "json") return null;
    try {
      return reformatJson(bytesLabel(draft));
    } catch {
      return undefined;
    }
  })();

  const revert = () => {
    setDraft(original);
    setB64(base64Of(bytesOf(original)));
  };

  const ops = (): KvOp[] => [{ op: "set", value: draft, expect: value ? expectOf(value) : undefined }];
  const save = () => run(ops(), () => load(false, draft));

  if (!value) return null;
  const shown = changed ? draft : original;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {ctx.toolbar &&
        createPortal(
          <Select<ValueFormat | "decode">
            size="sm"
            className="w-24 shrink-0"
            value={mode}
            options={[
              { value: "text", label: t("kv.string.text") },
              { value: "json", label: "JSON" },
              { value: "hex", label: t("kv.string.hex") },
              { value: "base64", label: "Base64" },
              { value: "decode", label: t("kv.decode.title") },
            ]}
            onChange={setMode}
          />,
          ctx.toolbar,
        )}
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3">
        {blobTruncated(value) && <span className="truncate text-xs text-amber-700 dark:text-amber-400">{t("kv.string.partial", { size: formatBytes(blobLen(value)) })}</span>}
        {b64Bad && <span className="truncate text-xs text-red-600 dark:text-red-400">{t("kv.string.badBase64")}</span>}
        <div className="ml-auto flex items-center gap-2">
          <Button size="sm" disabled={!canSave || busy} onClick={() => ctx.preview(ops())}>
            {t("kv.stage.preview")}
          </Button>
          <Button size="sm" disabled={!changed || busy} onClick={revert}>
            {t("kv.stage.revert")}
          </Button>
          <Button size="sm" variant="primary" disabled={!canSave || busy} onClick={save}>
            {t("common.save")}
          </Button>
        </div>
      </div>
      {mode === "decode" ? (
        <KvDecode
          source={bytesId(shown)}
          load={() => (!changed && blobTruncated(value) ? kvApi.memberValue(ctx.conn.id, ctx.db, ctx.name, { kind: "value" }) : Promise.resolve(shown))}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-auto p-3">
          {mode === "hex" ? (
            <HexView hex={typeof shown === "string" ? hexOf(bytesOf(shown)) : shown.hex} len={changed ? bytesOf(draft).length : blobLen(value)} />
          ) : mode === "json" ? (
            json === undefined ? (
              <div className="text-xs text-muted">{t("kv.notJson")}</div>
            ) : (
              <pre className="selectable font-mono text-[12.5px] leading-5 whitespace-pre-wrap break-all">{json}</pre>
            )
          ) : mode === "base64" ? (
            <textarea
              className={cx(textareaClass, "h-full min-h-40")}
              spellCheck={false}
              readOnly={!writable}
              value={b64}
              onChange={(e) => {
                setB64(e.target.value);
                const u = parseBase64(e.target.value);
                if (u) setDraft(toBytes(u));
              }}
            />
          ) : (
            <textarea
              className={cx(textareaClass, "h-full min-h-40")}
              spellCheck={false}
              readOnly={!writable || isBinary(draft)}
              value={bytesLabel(draft).replace(/\r\n/g, "\n")}
              onChange={(e) => setDraft(keepEol(typeof original === "string" ? original : "", e.target.value))}
            />
          )}
        </div>
      )}
    </div>
  );
}

// ---------- hash ----------

function HashView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const scan = useScan<FieldValue>((c, p) => kvApi.hash(ctx.conn.id, ctx.db, ctx.name, c, p, PAGE), (x) => bytesId(x.field), ctx.fail);
  const stage = useStage<{ field: Bytes; value: Bytes | null; isNew: boolean; expect?: Expect }>(ctx.setDirty);
  const [edit, setEdit] = useState<EditReq | null>(null);
  const { busy, run } = useCommit(ctx);
  useEffect(() => {
    scan.load(true);
  }, []);
  useTick(ctx, scan.refresh);

  const loaded = new Set(scan.items.map((x) => bytesId(x.field)));
  const editValue = (field: Bytes, current: KvBlob | Bytes, staged: boolean, isNew: boolean, expect?: Expect) =>
    setEdit({
      title: t("kv.hash.edit"),
      field: { text: bytesLabel(field), editable: false, binary: isBinary(field) },
      value: {
        label: t("kv.value"),
        text: staged ? bytesLabel(current as Bytes) : blobLabel(current as KvBlob),
        binary: staged ? isBinary(current as Bytes) : blobBinary(current as KvBlob),
        full: !staged && blobTruncated(current as KvBlob) ? () => kvApi.memberValue(ctx.conn.id, ctx.db, ctx.name, { kind: "field", field }) : undefined,
      },
      onOk: ({ value }) => stage.put(bytesId(field), { field, value, isNew, expect }),
    });

  const rows: MemberRow[] = [
    ...[...stage.map]
      .filter(([, s]) => s.isNew)
      .map(([id, s]) => ({
        id: `n${id}`,
        state: "new" as const,
        cells: [{ plain: s.field }, { bytes: s.value ?? "" }],
        onEdit: () => editValue(s.field, s.value ?? "", true, true),
        onUndo: () => stage.drop(id),
        copy: async (fmt: ValueFormat) => showBytes(s.value ?? "", fmt),
      })),
    ...scan.items.map((x) => {
      const id = bytesId(x.field);
      const s = stage.map.get(id);
      return {
        id,
        state: s ? (s.value === null ? ("del" as const) : ("edit" as const)) : undefined,
        cells: [{ plain: x.field }, s?.value != null ? { bytes: s.value } : { blob: x.value }],
        onEdit: () => (s?.value != null ? editValue(x.field, s.value, true, false, s.expect) : editValue(x.field, x.value, false, false, expectOf(x.value))),
        onDelete: () => stage.put(id, { field: x.field, value: null, isNew: false }),
        onUndo: () => stage.drop(id),
        copy: async (fmt: ValueFormat) => {
          if (s?.value != null) return showBytes(s.value, fmt);
          const full = blobTruncated(x.value) ? await kvApi.memberValue(ctx.conn.id, ctx.db, ctx.name, { kind: "field", field: x.field }) : blobBytes(x.value);
          return showBytes(full, fmt);
        },
      };
    }),
  ];

  const ops = () => [...stage.map.values()].map((s): KvOp => (s.value === null ? { op: "hDel", field: s.field } : { op: "hSet", field: s.field, value: s.value, expect: s.expect }));
  const commit = () =>
    run(ops(), () => {
      stage.clear();
      scan.load(true);
    });

  return (
    <>
      <StageBar
        ro={ctx.ro}
        changes={stage.map.size}
        busy={busy}
        onPreview={() => ctx.preview(ops())}
        onAdd={() =>
          setEdit({
            title: t("kv.hash.add"),
            field: { text: "", editable: true, binary: false },
            value: { label: t("kv.value"), text: "", binary: false },
            onOk: ({ field, value }) => stage.put(bytesId(field), { field, value, isNew: !loaded.has(bytesId(field)) }),
          })
        }
        onCommit={commit}
        onRevert={stage.clear}
      >
        <SearchBox value={scan.pattern} placeholder={t("kv.hash.search")} onApply={(p) => scan.load(true, p)} />
      </StageBar>
      <MemberList
        ro={ctx.ro}
        columns={[{ label: t("kv.field"), weight: 2 }, { label: t("kv.value"), weight: 3 }]}
        rows={rows}
        footer={<LoadMore loading={scan.loading} done={scan.done} count={scan.items.length} onMore={() => scan.load(false)} />}
      />
      <EditDialog req={edit} onClose={() => setEdit(null)} />
    </>
  );
}

// ---------- list ----------

function ListView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const [start, setStart] = useState(0);
  const [items, setItems] = useState<KvBlob[]>([]);
  const [loading, setLoading] = useState(false);
  const stage = useStage<{ index: number; value: Bytes | null; expect: Expect }>(() => {});
  const [pushes, setPushes] = useState<{ id: number; value: Bytes; head: boolean }[]>([]);
  const pushSeq = useRef(0);
  const [edit, setEdit] = useState<EditReq | null>(null);
  const { busy, run } = useCommit(ctx);
  const len = ctx.info.len ?? 0;
  useEffect(() => ctx.setDirty(stage.map.size + pushes.length > 0), [stage.map, pushes]);

  const load = async (from: number) => {
    setLoading(true);
    try {
      setItems(await kvApi.list(ctx.conn.id, ctx.db, ctx.name, from, from + LIST_PAGE - 1));
      setStart(from);
    } catch (e) {
      ctx.fail(e);
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => {
    load(0);
  }, []);
  useTick(ctx, () => load(start));

  const editAt = (index: number, cur: KvBlob, staged: Bytes | null | undefined) =>
    setEdit({
      title: t("kv.list.edit", { index }),
      value: {
        label: t("kv.value"),
        text: staged != null ? bytesLabel(staged) : blobLabel(cur),
        binary: staged != null ? isBinary(staged) : blobBinary(cur),
        full: staged == null && blobTruncated(cur) ? () => kvApi.memberValue(ctx.conn.id, ctx.db, ctx.name, { kind: "index", index }) : undefined,
      },
      onOk: ({ value }) => stage.put(String(index), { index, value, expect: expectOf(cur) }),
    });

  const rows: MemberRow[] = [
    ...pushes.map((p) => ({
      id: `p${p.id}`,
      state: "new" as const,
      cells: [p.head ? t("kv.list.head") : t("kv.list.tail"), { bytes: p.value }],
      onUndo: () => setPushes((l) => l.filter((x) => x.id !== p.id)),
    })),
    ...items.map((v, i) => {
      const index = start + i;
      const s = stage.map.get(String(index));
      return {
        id: String(index),
        state: s ? (s.value === null ? ("del" as const) : ("edit" as const)) : undefined,
        cells: [String(index), s?.value != null ? { bytes: s.value } : { blob: v }],
        onEdit: () => editAt(index, v, s?.value),
        onDelete: () => stage.put(String(index), { index, value: null, expect: expectOf(v) }),
        onUndo: () => stage.drop(String(index)),
        copy: async (fmt: ValueFormat) => {
          if (s?.value != null) return showBytes(s.value, fmt);
          return showBytes(blobTruncated(v) ? await kvApi.memberValue(ctx.conn.id, ctx.db, ctx.name, { kind: "index", index }) : blobBytes(v), fmt);
        },
      };
    }),
  ];

  const ops = (): KvOp[] => [
    ...[...stage.map.values()].map(
      (s): KvOp => (s.value === null ? { op: "lDel", index: s.index, expect: s.expect } : { op: "lSet", index: s.index, value: s.value, expect: s.expect }),
    ),
    ...pushes.map((p): KvOp => ({ op: "push", value: p.value, head: p.head })),
  ];
  const commit = () =>
    run(ops(), () => {
      stage.clear();
      setPushes([]);
      load(start);
    });

  const end = Math.min(start + LIST_PAGE, len);
  return (
    <>
      <StageBar
        ro={ctx.ro}
        changes={stage.map.size + pushes.length}
        busy={busy}
        onPreview={() => ctx.preview(ops())}
        onAdd={() =>
          setEdit({
            title: t("kv.list.add"),
            value: { label: t("kv.value"), text: "", binary: false },
            head: false,
            onOk: ({ value, head }) => setPushes((l) => [...l, { id: ++pushSeq.current, value, head }]),
          })
        }
        onCommit={commit}
        onRevert={() => {
          stage.clear();
          setPushes([]);
        }}
      >
        <IconButton label={t("kv.page.prev")} size="sm" disabled={loading || start === 0} onClick={() => load(Math.max(0, start - LIST_PAGE))}>
          <ChevronLeft size={15} />
        </IconButton>
        <span className="text-xs text-muted tabular-nums">{len ? t("kv.page.range", { from: start + 1, to: end, total: len }) : t("kv.noMembers")}</span>
        <IconButton label={t("kv.page.next")} size="sm" disabled={loading || end >= len} onClick={() => load(start + LIST_PAGE)}>
          <ChevronRight size={15} />
        </IconButton>
      </StageBar>
      <MemberList ro={ctx.ro} index={false} columns={[{ label: t("kv.list.index"), width: "5.5rem", numeric: true }, { label: t("kv.value") }]} rows={rows} />
      <EditDialog req={edit} onClose={() => setEdit(null)} />
    </>
  );
}

// ---------- set ----------

function SetView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const scan = useScan<Bytes>((c, p) => kvApi.set(ctx.conn.id, ctx.db, ctx.name, c, p, PAGE), bytesId, ctx.fail);
  const adds = useStage<Bytes>(() => {});
  const removes = useStage<Bytes>(() => {});
  const [edit, setEdit] = useState<EditReq | null>(null);
  const { busy, run } = useCommit(ctx);
  const changes = adds.map.size + removes.map.size;
  useEffect(() => ctx.setDirty(changes > 0), [changes]);
  useEffect(() => {
    scan.load(true);
  }, []);
  useTick(ctx, scan.refresh);

  const editMember = (old: Bytes | null) =>
    setEdit({
      title: old === null ? t("kv.set.add") : t("kv.set.edit"),
      value: { label: t("kv.member"), text: old === null ? "" : bytesLabel(old), binary: old !== null && isBinary(old) },
      onOk: ({ value }) => {
        if (old !== null && bytesId(old) === bytesId(value)) return;
        if (old !== null) {
          if (adds.map.has(bytesId(old))) adds.drop(bytesId(old));
          else removes.put(bytesId(old), old);
        }
        removes.drop(bytesId(value));
        adds.put(bytesId(value), value);
      },
    });

  const rows: MemberRow[] = [
    ...[...adds.map].map(([id, m]) => ({
      id: `n${id}`,
      state: "new" as const,
      cells: [{ bytes: m }],
      onEdit: () => editMember(m),
      onUndo: () => adds.drop(id),
    })),
    ...scan.items.map((m) => {
      const id = bytesId(m);
      return {
        id,
        state: removes.map.has(id) ? ("del" as const) : undefined,
        cells: [{ bytes: m }],
        onEdit: () => editMember(m),
        onDelete: () => removes.put(id, m),
        onUndo: () => removes.drop(id),
      };
    }),
  ];

  const ops = (): KvOp[] => [
    ...[...removes.map.values()].map((m): KvOp => ({ op: "sRem", member: m })),
    ...[...adds.map.values()].map((m): KvOp => ({ op: "sAdd", member: m })),
  ];
  const commit = () =>
    run(ops(), () => {
      adds.clear();
      removes.clear();
      scan.load(true);
    });

  return (
    <>
      <StageBar
        ro={ctx.ro}
        changes={changes}
        busy={busy}
        onPreview={() => ctx.preview(ops())}
        onAdd={() => editMember(null)}
        onCommit={commit}
        onRevert={() => {
          adds.clear();
          removes.clear();
        }}
      >
        <SearchBox value={scan.pattern} placeholder={t("kv.set.search")} onApply={(p) => scan.load(true, p)} />
      </StageBar>
      <MemberList
        ro={ctx.ro}
        columns={[{ label: t("kv.member") }]}
        rows={rows}
        footer={<LoadMore loading={scan.loading} done={scan.done} count={scan.items.length} onMore={() => scan.load(false)} />}
      />
      <EditDialog req={edit} onClose={() => setEdit(null)} />
    </>
  );
}

// ---------- zset ----------

type ZsetMode = "rank" | "score" | "member";

function ZsetView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const [mode, setMode] = useState<ZsetMode>("rank");
  const [rev, setRev] = useState(false);
  const [min, setMin] = useState("-inf");
  const [max, setMax] = useState("+inf");
  const [offset, setOffset] = useState(0);
  const [items, setItems] = useState<ScoredMember[]>([]);
  const [loading, setLoading] = useState(false);
  const scan = useScan<ScoredMember>(
    (c, p) => kvApi.zset(ctx.conn.id, ctx.db, ctx.name, { by: "scan", cursor: c, pattern: p, count: PAGE }),
    (x) => bytesId(x.member),
    ctx.fail,
  );
  const upserts = useStage<{ member: Bytes; score: string; isNew: boolean }>(() => {});
  const removes = useStage<Bytes>(() => {});
  const [edit, setEdit] = useState<EditReq | null>(null);
  const { busy, run } = useCommit(ctx);
  const changes = upserts.map.size + removes.map.size;
  useEffect(() => ctx.setDirty(changes > 0), [changes]);
  const len = ctx.info.len ?? 0;

  const loadRange = async (m: ZsetMode, from: number, r = rev) => {
    setLoading(true);
    try {
      const q =
        m === "rank"
          ? ({ by: "rank", start: from, stop: from + PAGE - 1, rev: r } as const)
          : ({ by: "score", min: min.trim() || "-inf", max: max.trim() || "+inf", rev: r, offset: from, count: PAGE } as const);
      const res = await kvApi.zset(ctx.conn.id, ctx.db, ctx.name, q);
      setItems(res.items);
      setOffset(from);
    } catch (e) {
      ctx.fail(e);
    } finally {
      setLoading(false);
    }
  };
  const reload = () => (mode === "member" ? scan.load(true) : loadRange(mode, offset));
  useEffect(() => {
    loadRange("rank", 0);
  }, []);
  useTick(ctx, () => (mode === "member" ? scan.refresh() : loadRange(mode, offset)));

  const switchMode = (m: ZsetMode) => {
    setMode(m);
    if (m === "member") scan.load(true, "");
    else loadRange(m, 0);
  };

  const shown = mode === "member" ? scan.items : items;
  const loaded = new Set(shown.map((x) => bytesId(x.member)));
  const editMember = (cur: ScoredMember | null, isNew: boolean) =>
    setEdit({
      title: cur ? t("kv.zset.edit") : t("kv.zset.add"),
      value: { label: t("kv.member"), text: cur ? bytesLabel(cur.member) : "", binary: !!cur && isBinary(cur.member), editable: !cur || isNew },
      score: cur?.score ?? "0",
      onOk: ({ value, score }) => {
        const member = cur && !isNew ? cur.member : value;
        const id = bytesId(member);
        if (cur && isNew && bytesId(cur.member) !== id) upserts.drop(bytesId(cur.member));
        removes.drop(id);
        upserts.put(id, { member, score, isNew: isNew && !loaded.has(id) });
      },
    });

  // 按成员搜索时没有排名，只显示序号。
  const ranked = mode !== "member";
  const rank = (r: string): MemberCell[] => (ranked ? [r] : []);
  const rows: MemberRow[] = [
    ...[...upserts.map]
      .filter(([, s]) => s.isNew)
      .map(([id, s]) => ({
        id: `n${id}`,
        state: "new" as const,
        cells: [...rank(""), { bytes: s.member }, s.score],
        onEdit: () => editMember({ member: s.member, score: s.score }, true),
        onUndo: () => upserts.drop(id),
      })),
    ...shown.map((x, i) => {
      const id = bytesId(x.member);
      const s = upserts.map.get(id);
      return {
        id,
        state: removes.map.has(id) ? ("del" as const) : s ? ("edit" as const) : undefined,
        cells: [...rank(String(offset + i)), { bytes: x.member }, s?.score ?? x.score],
        onEdit: () => editMember({ member: x.member, score: s?.score ?? x.score }, false),
        onDelete: () => removes.put(id, x.member),
        onUndo: () => {
          removes.drop(id);
          upserts.drop(id);
        },
      };
    }),
  ];

  const ops = (): KvOp[] => [
    ...[...removes.map.values()].map((m): KvOp => ({ op: "zRem", member: m })),
    ...[...upserts.map.values()].map((s): KvOp => ({ op: "zAdd", member: s.member, score: s.score })),
  ];
  const commit = () =>
    run(ops(), () => {
      upserts.clear();
      removes.clear();
      reload();
    });

  const pageEnd = offset + items.length;
  return (
    <>
      <StageBar
        ro={ctx.ro}
        changes={changes}
        busy={busy}
        onPreview={() => ctx.preview(ops())}
        onAdd={() => editMember(null, true)}
        onCommit={commit}
        onRevert={() => {
          upserts.clear();
          removes.clear();
        }}
      >
        <Segmented
          className="h-7"
          value={mode}
          options={[
            { value: "rank", label: t("kv.zset.byRank") },
            { value: "score", label: t("kv.zset.byScore") },
            { value: "member", label: t("kv.zset.byMember") },
          ]}
          onChange={switchMode}
        />
        {mode === "member" ? (
          <SearchBox value={scan.pattern} placeholder={t("kv.set.search")} onApply={(p) => scan.load(true, p)} />
        ) : (
          <>
            {mode === "score" && (
              <>
                <Input className="h-7 w-24 text-xs" mono value={min} onChange={(e) => setMin(e.target.value)} onKeyDown={(e) => e.key === "Enter" && loadRange("score", 0)} />
                <span className="text-xs text-muted">–</span>
                <Input className="h-7 w-24 text-xs" mono value={max} onChange={(e) => setMax(e.target.value)} onKeyDown={(e) => e.key === "Enter" && loadRange("score", 0)} />
                <Button size="sm" onClick={() => loadRange("score", 0)}>
                  {t("kv.zset.apply")}
                </Button>
              </>
            )}
            <Button
              size="sm"
              onClick={() => {
                setRev(!rev);
                loadRange(mode, 0, !rev);
              }}
            >
              {rev ? t("kv.zset.desc") : t("kv.zset.asc")}
            </Button>
            <IconButton label={t("kv.page.prev")} size="sm" disabled={loading || offset === 0} onClick={() => loadRange(mode, Math.max(0, offset - PAGE))}>
              <ChevronLeft size={15} />
            </IconButton>
            <span className="text-xs text-muted tabular-nums">
              {items.length ? (mode === "rank" ? t("kv.page.range", { from: offset + 1, to: pageEnd, total: len }) : `${offset + 1}–${pageEnd}`) : t("kv.noMembers")}
            </span>
            <IconButton
              label={t("kv.page.next")}
              size="sm"
              disabled={loading || items.length < PAGE || (mode === "rank" && pageEnd >= len)}
              onClick={() => loadRange(mode, offset + PAGE)}
            >
              <ChevronRight size={15} />
            </IconButton>
          </>
        )}
      </StageBar>
      <MemberList
        key={ranked ? "rank" : "member"}
        ro={ctx.ro}
        index={!ranked}
        copyCol={ranked ? 1 : 0}
        columns={[
          ...(ranked ? [{ label: t("kv.zset.rank"), width: "5.5rem", numeric: true }] : []),
          { label: t("kv.member"), weight: 3 },
          { label: t("kv.score"), weight: 1, numeric: true },
        ]}
        rows={rows}
        footer={mode === "member" ? <LoadMore loading={scan.loading} done={scan.done} count={scan.items.length} onMore={() => scan.load(false)} /> : undefined}
      />
      <EditDialog req={edit} onClose={() => setEdit(null)} />
    </>
  );
}

// ---------- stream ----------

function StreamView({ ctx }: { ctx: ViewCtx }) {
  const { t } = useI18n();
  const [tab, setTab] = useState<"entries" | "groups">("entries");
  const switcher = (
    <Segmented
      className="h-7"
      value={tab}
      options={[
        { value: "entries", label: t("kv.stream.entries") },
        { value: "groups", label: t("kv.stream.groups") },
      ]}
      onChange={setTab}
    />
  );
  // 切到消费组时只隐藏，还没提交的修改要留着。
  return (
    <>
      <div className={tab === "entries" ? "contents" : "hidden"}>
        <StreamEntries ctx={ctx} switcher={switcher} />
      </div>
      {tab === "groups" && <StreamGroups ctx={ctx} switcher={switcher} />}
    </>
  );
}

function StreamEntries({ ctx, switcher }: { ctx: ViewCtx; switcher: ReactNode }) {
  const { t } = useI18n();
  const [rev, setRev] = useState(true);
  const [lo, setLo] = useState("-");
  const [hi, setHi] = useState("+");
  const [entries, setEntries] = useState<StreamEntry[]>([]);
  const [done, setDone] = useState(false);
  const [loading, setLoading] = useState(false);
  const removes = useStage<true>(() => {});
  const [adds, setAdds] = useState<{ seq: number; id: string; fields: [Bytes, Bytes][] }[]>([]);
  const addSeq = useRef(0);
  const [adding, setAdding] = useState(false);
  const [trimming, setTrimming] = useState(false);
  const { busy, run } = useCommit(ctx);
  useEffect(() => ctx.setDirty(removes.map.size + adds.length > 0), [removes.map, adds]);

  const load = async (first: boolean, r = rev, count = PAGE) => {
    setLoading(true);
    try {
      const last = first ? null : entries[entries.length - 1]?.id;
      const from = lo.trim() || "-";
      const to = hi.trim() || "+";
      const [start, end] = r ? [from, last ?? to] : [last ?? from, to];
      let list = await kvApi.stream(ctx.conn.id, ctx.db, ctx.name, start, end, r, count + (last ? 1 : 0));
      if (last) list = list.filter((e) => e.id !== last);
      setEntries((cur) => (first ? list : [...cur, ...list]));
      setDone(list.length < count);
    } catch (e) {
      ctx.fail(e);
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => {
    load(true);
  }, []);
  // 自动刷新时保留已经加载的条数，不退回第一页。
  useTick(ctx, () => load(true, rev, Math.max(PAGE, entries.length)));

  const rows: MemberRow[] = [
    ...adds.map((a) => ({
      id: `a${a.seq}`,
      state: "new" as const,
      cells: [a.id, { fields: a.fields.map(([field, value]) => ({ field, value: blobBytesOf(value) })) }],
      onUndo: () => setAdds((l) => l.filter((x) => x.seq !== a.seq)),
    })),
    ...entries.map((e) => ({
      id: e.id,
      state: removes.map.has(e.id) ? ("del" as const) : undefined,
      cells: [e.id, { fields: e.fields }],
      onDelete: () => removes.put(e.id, true),
      onUndo: () => removes.drop(e.id),
    })),
  ];

  const ops = (): KvOp[] => [...[...removes.map.keys()].map((id): KvOp => ({ op: "xDel", id })), ...adds.map((a): KvOp => ({ op: "xAdd", id: a.id, fields: a.fields }))];
  const commit = () =>
    run(ops(), () => {
      removes.clear();
      setAdds([]);
      load(true);
    });

  return (
    <>
      <StageBar
        ro={ctx.ro}
        changes={removes.map.size + adds.length}
        busy={busy}
        onPreview={() => ctx.preview(ops())}
        onAdd={() => setAdding(true)}
        onCommit={commit}
        onRevert={() => {
          removes.clear();
          setAdds([]);
        }}
      >
        {switcher}
        <Input className="h-7 w-40 text-xs" mono value={lo} title={t("kv.stream.from")} onChange={(e) => setLo(e.target.value)} onKeyDown={(e) => e.key === "Enter" && load(true)} />
        <span className="text-xs text-muted">–</span>
        <Input className="h-7 w-40 text-xs" mono value={hi} title={t("kv.stream.to")} onChange={(e) => setHi(e.target.value)} onKeyDown={(e) => e.key === "Enter" && load(true)} />
        <Button size="sm" onClick={() => load(true)}>
          {t("kv.zset.apply")}
        </Button>
        <Button
          size="sm"
          onClick={() => {
            setRev(!rev);
            load(true, !rev);
          }}
        >
          {rev ? t("kv.stream.newest") : t("kv.stream.oldest")}
        </Button>
        <Button size="sm" icon={<Scissors size={13} />} disabled={ctx.ro || busy} onClick={() => setTrimming(true)}>
          {t("kv.stream.trim")}
        </Button>
      </StageBar>
      <MemberList
        ro={ctx.ro}
        columns={[{ label: "ID", width: "13rem" }, { label: t("kv.stream.fields") }]}
        rows={rows}
        footer={<LoadMore loading={loading} done={done} count={entries.length} onMore={() => load(false)} />}
      />
      {adding && <StreamAddDialog onClose={() => setAdding(false)} onOk={(id, fields) => setAdds((l) => [...l, { seq: ++addSeq.current, id, fields }])} />}
      {trimming && (
        <StreamTrimDialog
          ctx={ctx}
          onClose={() => setTrimming(false)}
          onDone={() => {
            ctx.reloadInfo();
            load(true);
          }}
        />
      )}
    </>
  );
}

/** 暂存的字节显示成单元格要的值。 */
const blobBytesOf = (b: Bytes): KvBlob => (typeof b === "string" ? b : { hex: b.hex, len: b.hex.length / 2 });

/** 追加一个条目：ID（默认 * 由服务器生成）和若干字段。 */
function StreamAddDialog({ onClose, onOk }: { onClose: () => void; onOk: (id: string, fields: [Bytes, Bytes][]) => void }) {
  const { t } = useI18n();
  const [id, setId] = useState("*");
  const [fields, setFields] = useState<{ field: string; value: string }[]>([{ field: "", value: "" }]);
  const ok = id.trim() !== "" && fields.length > 0 && fields.every((f) => f.field !== "");
  const set = (i: number, patch: Partial<{ field: string; value: string }>) => setFields((l) => l.map((f, j) => (j === i ? { ...f, ...patch } : f)));
  const submit = () => {
    if (!ok) return;
    onOk(
      id.trim(),
      fields.map((f) => [f.field, f.value]),
    );
    onClose();
  };
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("kv.stream.add")}
      width="max-w-2xl"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={!ok} onClick={submit}>
            {t("common.confirm")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 pb-1">
        <Field label={t("kv.streamId")} hint={t("kv.streamIdHint")}>
          <Input mono value={id} onChange={(e) => setId(e.target.value)} />
        </Field>
        <div className="flex flex-col gap-2">
          {fields.map((f, i) => (
            <div key={i} className="grid grid-cols-[minmax(0,1fr)_minmax(0,2fr)_auto] items-center gap-2">
              <Input mono autoFocus={i === fields.length - 1} placeholder={t("kv.field")} value={f.field} onChange={(e) => set(i, { field: e.target.value })} />
              <Input mono placeholder={t("kv.value")} value={f.value} onChange={(e) => set(i, { value: e.target.value })} />
              <IconButton label={t("common.delete")} size="sm" disabled={fields.length === 1} onClick={() => setFields((l) => l.filter((_, j) => j !== i))}>
                <Trash2 size={13} />
              </IconButton>
            </div>
          ))}
          <Button size="sm" className="self-start" icon={<Plus size={13} />} onClick={() => setFields((l) => [...l, { field: "", value: "" }])}>
            {t("kv.stream.addField")}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}

/** 修剪：按 MAXLEN 保留最新的若干条，或按 MINID 删掉更早的条目。直接执行，不经暂存。 */
function StreamTrimDialog({ ctx, onClose, onDone }: { ctx: ViewCtx; onClose: () => void; onDone: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [by, setBy] = useState<"maxlen" | "minid">("maxlen");
  const [threshold, setThreshold] = useState("");
  const [approx, setApprox] = useState(false);
  const [busy, setBusy] = useState(false);
  const value = threshold.trim();
  const ok = by === "maxlen" ? /^\d+$/.test(value) : /^\d+(-\d+)?$/.test(value);
  const trim = async () => {
    if (!ok || busy || !(await ctx.confirmWrite())) return;
    setBusy(true);
    try {
      const n = await kvApi.streamTrim(ctx.conn.id, ctx.db, ctx.name, by === "minid", value, approx);
      toast.success(t("kv.stream.trimmed", { count: n }));
      onDone();
      onClose();
    } catch (e) {
      ctx.fail(e);
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("kv.stream.trimTitle")}
      width="max-w-sm"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="danger" disabled={!ok || busy} onClick={trim}>
            {t("kv.stream.trim")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 pb-1">
        <Segmented
          className="self-start"
          value={by}
          options={[
            { value: "maxlen", label: t("kv.stream.byLength") },
            { value: "minid", label: t("kv.stream.byId") },
          ]}
          onChange={setBy}
        />
        <Field label={by === "maxlen" ? t("kv.stream.keepCount") : t("kv.stream.minId")} hint={by === "maxlen" ? t("kv.stream.keepCountHint") : t("kv.stream.minIdHint")}>
          <Input autoFocus mono value={threshold} invalid={value !== "" && !ok} onChange={(e) => setThreshold(e.target.value)} onKeyDown={(e) => e.key === "Enter" && trim()} />
        </Field>
        <label className="flex items-center justify-between gap-3 text-sm">
          <span>{t("kv.stream.approx")}</span>
          <Switch checked={approx} onChange={setApprox} label={t("kv.stream.approx")} />
        </label>
        <div className="text-xs text-muted">{t("kv.stream.approxHint")}</div>
      </div>
    </Dialog>
  );
}

/** 消费组：组列表，选中一个组时显示消费者和待确认的消息。 */
function StreamGroups({ ctx, switcher }: { ctx: ViewCtx; switcher: ReactNode }) {
  const { t } = useI18n();
  const [groups, setGroups] = useState<StreamGroup[] | null>(null);
  const [group, setGroup] = useState<string | null>(null);
  const [detail, setDetail] = useState<"consumers" | "pending">("consumers");
  const [consumers, setConsumers] = useState<StreamConsumer[]>([]);
  const [pending, setPending] = useState<PendingEntry[]>([]);
  const [loading, setLoading] = useState(false);

  const load = async () => {
    setLoading(true);
    try {
      const list = await kvApi.streamGroups(ctx.conn.id, ctx.db, ctx.name);
      setGroups(list);
      const keep = list.some((g) => g.name === group) ? group : (list[0]?.name ?? null);
      setGroup(keep);
      if (keep) await loadGroup(keep);
    } catch (e) {
      ctx.fail(e);
    } finally {
      setLoading(false);
    }
  };
  const loadGroup = async (name: string) => {
    try {
      const [c, p] = await Promise.all([kvApi.streamConsumers(ctx.conn.id, ctx.db, ctx.name, name), kvApi.streamPending(ctx.conn.id, ctx.db, ctx.name, name, PAGE)]);
      setConsumers(c);
      setPending(p);
    } catch (e) {
      ctx.fail(e);
    }
  };
  useEffect(() => {
    load();
  }, []);
  useTick(ctx, load);

  const select = (name: string) => {
    setGroup(name);
    loadGroup(name);
  };
  return (
    <>
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3">
        {switcher}
        {loading && <Loader2 size={13} className="animate-spin text-muted" />}
        <div className="ml-auto">
          <Button size="sm" icon={<RefreshCw size={13} />} disabled={loading} onClick={load}>
            {t("common.refresh")}
          </Button>
        </div>
      </div>
      <div className="flex max-h-[40%] min-h-0 shrink-0 flex-col border-b border-line">
        <MemberList
          ro
          actions={false}
          empty={groups ? t("kv.stream.noGroups") : ""}
          columns={[
            { label: t("kv.stream.group"), weight: 2 },
            { label: t("kv.stream.consumers"), numeric: true },
            { label: t("kv.stream.pending"), numeric: true },
            { label: t("kv.stream.lastDelivered"), weight: 2 },
            { label: t("kv.stream.lag"), numeric: true },
          ]}
          rows={(groups ?? []).map((g) => ({
            id: g.name,
            cells: [g.name, String(g.consumers), String(g.pending), g.lastDeliveredId, g.lag == null ? "—" : String(g.lag)],
          }))}
          selected={group}
          onSelect={(r) => r.id !== group && select(r.id)}
        />
      </div>
      {group && (
        <>
          <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3">
            <Select className="h-7 w-48" value={group} options={(groups ?? []).map((g) => ({ value: g.name, label: g.name }))} onChange={select} />
            <Segmented
              className="h-7"
              value={detail}
              options={[
                { value: "consumers", label: t("kv.stream.consumers") },
                { value: "pending", label: t("kv.stream.pending") },
              ]}
              onChange={setDetail}
            />
          </div>
          {detail === "consumers" ? (
            <MemberList
              ro
              actions={false}
              empty={t("kv.stream.noConsumers")}
              columns={[{ label: t("kv.stream.consumer") }, { label: t("kv.stream.pending"), numeric: true }, { label: t("kv.stream.idle") }]}
              rows={consumers.map((c) => ({ id: c.name, cells: [c.name, String(c.pending), formatTtl(c.idleMs)] }))}
            />
          ) : (
            <MemberList
              ro
              actions={false}
              empty={t("kv.stream.noPending")}
              columns={[{ label: "ID" }, { label: t("kv.stream.consumer") }, { label: t("kv.stream.idle") }, { label: t("kv.stream.deliveries"), numeric: true }]}
              rows={pending.map((p) => ({ id: p.id, cells: [p.id, p.consumer, formatTtl(p.idleMs), String(p.deliveries)] }))}
              footer={pending.length >= PAGE ? <div className="px-3 py-2 text-xs text-muted">{t("kv.stream.pendingMore", { count: PAGE })}</div> : undefined}
            />
          )}
        </>
      )}
    </>
  );
}
