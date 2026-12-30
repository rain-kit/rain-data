import { ArrowDownLeft, ArrowUpRight, CircleAlert } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Button, cx, Input, PasswordInput, Select, TextArea } from "../../components/ui";
import { errorMessage, events, toolApi, type HttpHeader, type WsConnectResult } from "../../lib/api";
import { formatBytes, formatDuration, reformatJson } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import type { MessageKey } from "../../locales/zh-CN";
import { CopyButton, FilterChip } from "./common";
import { emptyKv, filledCount, HeaderList, KvTable, TabBar, type Kv } from "./requestUi";

type ReqTab = "message" | "auth" | "headers" | "interval" | "settings";
type AuthKind = "none" | "bearer" | "basic";
type MsgKind = "text" | "binary";
type IntervalKind = "ping" | "text" | "binary";
type Filter = "all" | "sent" | "received";
type Status = "idle" | "connecting" | "connected";

interface LogItem {
  id: number;
  dir: "sent" | "received" | "sys";
  kind: string;
  data: string;
  binary: boolean;
  size: number;
  truncated: boolean;
  at: number;
}

const MAX_LOG = 1000;

function withScheme(raw: string) {
  const s = raw.trim();
  if (!s) return "";
  return /^wss?:\/\//i.test(s) ? s : `wss://${s}`;
}

function prettyBody(body: string): string | null {
  try {
    return reformatJson(body);
  } catch {
    return null;
  }
}

function clock(at: number) {
  const d = new Date(at);
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}`;
}

function kindLabel(kind: string): MessageKey {
  if (kind === "open") return "tools.ws.kind.open";
  if (kind === "close") return "tools.ws.kind.close";
  if (kind === "error") return "tools.ws.kind.error";
  if (kind === "ping") return "tools.ws.kind.ping";
  if (kind === "pong") return "tools.ws.kind.pong";
  return "tools.ws.kind.text";
}

function payloadSize(kind: MsgKind | IntervalKind, data: string) {
  if (kind === "binary") return Math.ceil(data.replace(/\s/g, "").length / 2);
  return new TextEncoder().encode(data).length;
}

const formGrid = "grid max-w-xl grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2.5 text-[13px]";

function FieldLabel({ children, top }: { children: ReactNode; top?: boolean }) {
  return <span className={cx("text-muted", top ? "pt-2" : "flex h-8.5 items-center")}>{children}</span>;
}

function NumField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <div className="w-20 shrink-0">
      <Input value={value} onChange={(e) => onChange(e.target.value.replace(/[^\d]/g, ""))} />
    </div>
  );
}

export default function WsTool() {
  const { t } = useI18n();
  const [url, setUrl] = useState("");
  const [headers, setHeaders] = useState<Kv[]>([emptyKv()]);
  const [auth, setAuth] = useState<AuthKind>("none");
  const [token, setToken] = useState("");
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [timeoutSecs, setTimeoutSecs] = useState("30");
  const [protocol, setProtocol] = useState("");
  const [intervalOn, setIntervalOn] = useState(false);
  const [intervalSecs, setIntervalSecs] = useState("10");
  const [intervalKind, setIntervalKind] = useState<IntervalKind>("ping");
  const [intervalBody, setIntervalBody] = useState("");
  const [reqTab, setReqTab] = useState<ReqTab>("message");
  const [status, setStatus] = useState<Status>("idle");
  const [error, setError] = useState("");
  const [handshake, setHandshake] = useState<WsConnectResult | null>(null);
  const [msgKind, setMsgKind] = useState<MsgKind>("text");
  const [draft, setDraft] = useState("");
  const [log, setLog] = useState<LogItem[]>([]);
  const [filter, setFilter] = useState<Filter>("all");
  const [selected, setSelected] = useState<number | null>(null);
  const [respTab, setRespTab] = useState<"messages" | "reqHeaders" | "headers">("messages");
  const seq = useRef(0);
  const logSeq = useRef(0);
  const connId = useRef(0);
  const listRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const intervalCfg = useRef({ on: intervalOn, secs: intervalSecs, kind: intervalKind, body: intervalBody });
  intervalCfg.current = { on: intervalOn, secs: intervalSecs, kind: intervalKind, body: intervalBody };

  const headerCount = filledCount(headers);
  const shown = useMemo(() => log.filter((m) => filter === "all" || m.dir === "sys" || m.dir === filter), [log, filter]);
  const current = log.find((m) => m.id === selected) ?? shown.at(-1) ?? null;
  const prettyJson = current && !current.binary ? prettyBody(current.data) : null;

  const push = (item: Omit<LogItem, "id" | "at">) => {
    const next: LogItem = { ...item, id: ++logSeq.current, at: Date.now() };
    setLog((prev) => {
      const rows = prev.length >= MAX_LOG ? prev.slice(prev.length - MAX_LOG + 1) : prev;
      return [...rows, next];
    });
    setSelected(next.id);
  };

  useEffect(() => {
    const un = events.onWsMessage((ev) => {
      if (ev.id !== connId.current) return;
      if (ev.kind === "close") {
        setStatus("idle");
        connId.current = 0;
        push({
          dir: "sys",
          kind: "close",
          data: ev.reason || (ev.code != null ? String(ev.code) : t("tools.ws.closed")),
          binary: false,
          size: 0,
          truncated: false,
        });
        return;
      }
      if (ev.kind === "error") {
        setStatus("idle");
        connId.current = 0;
        setError(ev.reason || t("err.wsFailed"));
        push({
          dir: "sys",
          kind: "error",
          data: ev.reason || t("err.wsFailed"),
          binary: false,
          size: 0,
          truncated: false,
        });
        return;
      }
      push({
        dir: "received",
        kind: ev.kind,
        data: ev.data,
        binary: ev.binary,
        size: ev.size,
        truncated: ev.truncated,
      });
    });
    return () => {
      seq.current += 1;
      un();
      connId.current = 0;
      void toolApi.wsDisconnect();
    };
  }, [t]);

  useEffect(() => {
    if (!stick.current) return;
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [shown.length]);

  const connect = async () => {
    const raw = url.trim();
    if (!raw || status !== "idle") return;
    const n = ++seq.current;
    connId.current = 0;
    setStatus("connecting");
    setError("");
    setHandshake(null);
    try {
      const timeout = Number(timeoutSecs);
      const reqHeaders: HttpHeader[] = headers.filter((h) => h.enabled && h.name.trim()).map((h) => ({ name: h.name.trim(), value: h.value }));
      if (auth === "bearer" && token.trim() && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
        reqHeaders.push({ name: "Authorization", value: `Bearer ${token.trim()}` });
      }
      if (auth === "basic" && (user || password) && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
        reqHeaders.push({ name: "Authorization", value: `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`${user}:${password}`)))}` });
      }
      const r = await toolApi.wsConnect({
        url: withScheme(raw),
        headers: reqHeaders,
        protocol: protocol.trim(),
        timeoutSecs: Number.isFinite(timeout) ? timeout : 30,
      });
      if (n !== seq.current) return;
      connId.current = r.id;
      setHandshake(r);
      setStatus("connected");
      setReqTab("message");
      setRespTab("messages");
      push({
        dir: "sys",
        kind: "open",
        data: `${r.status} ${r.statusText}${r.protocol ? ` · ${r.protocol}` : ""}`,
        binary: false,
        size: 0,
        truncated: false,
      });
    } catch (e) {
      if (n !== seq.current) return;
      setStatus("idle");
      setError(errorMessage(e));
    }
  };

  const disconnect = async () => {
    seq.current += 1;
    connId.current = 0;
    setStatus("idle");
    await toolApi.wsDisconnect();
  };

  const send = async () => {
    if (status !== "connected") return;
    try {
      await toolApi.wsSend({ kind: msgKind, data: draft });
      push({
        dir: "sent",
        kind: msgKind,
        data: draft,
        binary: msgKind === "binary",
        size: payloadSize(msgKind, draft),
        truncated: false,
      });
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const sendInterval = async () => {
    const cfg = intervalCfg.current;
    if (!cfg.on || connId.current === 0) return;
    const data = cfg.kind === "ping" ? "" : cfg.body;
    try {
      await toolApi.wsSend({ kind: cfg.kind, data });
      if (connId.current === 0) return;
      push({
        dir: "sent",
        kind: cfg.kind,
        data,
        binary: cfg.kind === "binary",
        size: payloadSize(cfg.kind, data),
        truncated: false,
      });
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  useEffect(() => {
    if (status !== "connected" || !intervalOn) return;
    const secs = Math.max(1, Number(intervalSecs) || 10);
    const id = window.setInterval(() => void sendInterval(), secs * 1000);
    return () => window.clearInterval(id);
  }, [status, intervalOn, intervalSecs]);

  const tabLabel = (key: MessageKey, count?: number) => (
    <span className="inline-flex items-center gap-1">
      {t(key)}
      {count ? <span className="rounded bg-subtle px-1 font-mono text-[10px] text-muted tabular-nums">{count}</span> : null}
    </span>
  );

  const busy = status !== "idle";
  const fillUpper = reqTab === "message" || reqTab === "headers";

  return (
    <div
      className="flex h-full min-h-0 flex-col gap-2"
      onKeyDown={(e) => {
        if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
          e.preventDefault();
          if (status === "connected") void send();
          else if (status === "idle") void connect();
        }
      }}
    >
      <div className="flex h-9 shrink-0 overflow-hidden rounded-lg border border-line bg-surface focus-within:border-accent focus-within:ring-3 focus-within:ring-accent/15">
        <input
          value={url}
          placeholder={t("tools.ws.urlPlaceholder")}
          spellCheck={false}
          autoComplete="off"
          disabled={busy}
          onChange={(e) => setUrl(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && status === "idle") void connect();
          }}
          className="min-w-0 flex-1 bg-transparent px-3 font-mono text-[13px] text-ink outline-none placeholder:text-muted/60 disabled:opacity-70"
        />
        {busy ? (
          <Button variant="danger" className="!h-full rounded-none px-4" onClick={() => void disconnect()}>
            {t("tools.ws.disconnect")}
          </Button>
        ) : (
          <Button variant="primary" className="!h-full rounded-none px-4" disabled={!url.trim()} onClick={() => void connect()}>
            {t("tools.ws.connect")}
          </Button>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-3 text-xs">
        <span
          className={cx(
            "inline-flex items-center gap-1.5 font-medium",
            status === "connected" ? "text-emerald-600 dark:text-emerald-400" : status === "connecting" ? "text-amber-600 dark:text-amber-400" : "text-muted",
          )}
        >
          <span className={cx("size-1.5 rounded-full", status === "connected" ? "bg-emerald-500" : status === "connecting" ? "bg-amber-500" : "bg-muted")} />
          {t(status === "connected" ? "tools.ws.connected" : status === "connecting" ? "tools.ws.connecting" : "tools.ws.disconnected")}
        </span>
        {handshake && (
          <>
            <span className="font-mono font-semibold tabular-nums text-emerald-600 dark:text-emerald-400">
              {handshake.status} {handshake.statusText}
            </span>
            <span className="text-muted tabular-nums">
              {t("tools.http.time")}: {formatDuration(handshake.elapsedMs)}
            </span>
            {handshake.protocol && <span className="truncate font-mono text-muted">{handshake.protocol}</span>}
          </>
        )}
        {status === "connected" && intervalOn && (
          <span className="text-muted">
            {t("tools.ws.intervalActive", {
              kind: intervalKind === "ping" ? t("tools.ws.intervalPing") : intervalKind === "binary" ? t("tools.ws.binary") : t("tools.ws.text"),
              secs: Math.max(1, Number(intervalSecs) || 10),
            })}
          </span>
        )}
      </div>

      <div className={cx("flex min-h-0 flex-col", fillUpper ? (reqTab === "message" ? "flex-[1.15]" : "flex-[0.9]") : "shrink-0")}>
        <TabBar
          value={reqTab}
          onChange={setReqTab}
          items={[
            { value: "message", label: t("tools.ws.message") },
            { value: "auth", label: t("tools.http.auth") },
            { value: "headers", label: tabLabel("tools.http.headers", headerCount) },
            { value: "interval", label: t("tools.ws.interval") },
            { value: "settings", label: t("tools.http.settings") },
          ]}
        />
        <div className={cx("flex min-h-0 flex-col pt-2", fillUpper && "flex-1")}>
          {reqTab === "headers" && (
            <KvTable rows={headers} onChange={setHeaders} keyPlaceholder={t("tools.http.key")} valuePlaceholder={t("tools.http.value")} />
          )}
          {reqTab === "auth" && (
            <div className={formGrid}>
              <FieldLabel>{t("tools.http.auth")}</FieldLabel>
              <Select
                className="min-w-0"
                value={auth}
                onChange={setAuth}
                options={[
                  { value: "none", label: t("tools.http.authNone") },
                  { value: "bearer", label: t("tools.http.authBearer") },
                  { value: "basic", label: t("tools.http.authBasic") },
                ]}
              />
              {auth === "bearer" && (
                <>
                  <FieldLabel>{t("tools.http.token")}</FieldLabel>
                  <Input mono value={token} placeholder={t("tools.http.token")} onChange={(e) => setToken(e.target.value)} />
                </>
              )}
              {auth === "basic" && (
                <>
                  <FieldLabel>{t("tools.http.username")}</FieldLabel>
                  <Input value={user} placeholder={t("tools.http.username")} onChange={(e) => setUser(e.target.value)} />
                  <FieldLabel>{t("tools.http.password")}</FieldLabel>
                  <PasswordInput value={password} placeholder={t("tools.http.password")} onChange={(e) => setPassword(e.target.value)} />
                </>
              )}
            </div>
          )}
          {reqTab === "message" && (
            <div className="flex min-h-0 flex-1 flex-col gap-2">
              <div className="flex shrink-0 items-center gap-3 text-[13px]">
                <label className="inline-flex items-center gap-1.5">
                  <input type="radio" name="ws-msg" checked={msgKind === "text"} onChange={() => setMsgKind("text")} className="accent-accent" />
                  {t("tools.ws.text")}
                </label>
                <label className="inline-flex items-center gap-1.5">
                  <input type="radio" name="ws-msg" checked={msgKind === "binary"} onChange={() => setMsgKind("binary")} className="accent-accent" />
                  {t("tools.ws.binary")}
                </label>
                <div className="flex-1" />
                <CopyButton text={draft} />
                <Button size="sm" variant="primary" disabled={status !== "connected"} onClick={() => void send()}>
                  {t("tools.http.send")}
                </Button>
              </div>
              <TextArea
                className="h-24 shrink-0"
                value={draft}
                placeholder={t(msgKind === "binary" ? "tools.ws.binaryPlaceholder" : "tools.ws.messagePlaceholder")}
                onChange={(e) => setDraft(e.target.value)}
              />
              <div className="flex shrink-0 items-center gap-2">
                <TabBar
                  value={respTab}
                  onChange={setRespTab}
                  items={[
                    { value: "messages", label: t("tools.ws.payload") },
                    { value: "reqHeaders", label: tabLabel("tools.http.headers", handshake?.requestHeaders.length) },
                    { value: "headers", label: tabLabel("tools.ws.respHeaders", handshake?.headers.length) },
                  ]}
                />
                <div className="flex-1" />
                {respTab === "messages" && current && <CopyButton text={prettyJson ?? current.data} />}
              </div>
              {respTab === "messages" && current && (
                <TextArea className="min-h-24 flex-1 bg-subtle/30" readOnly value={prettyJson ?? current.data} />
              )}
            </div>
          )}
          {reqTab === "interval" && (
            <div className="flex max-w-xl flex-col gap-2.5 text-[13px]">
              <div className="flex h-8.5 items-center gap-4">
                <label className="inline-flex items-center gap-2">
                  <input type="checkbox" checked={intervalOn} onChange={(e) => setIntervalOn(e.target.checked)} className="accent-accent" />
                  {t("tools.ws.intervalOn")}
                </label>
                <div className="flex items-center gap-2">
                  <span className="text-muted">{t("tools.ws.intervalEvery")}</span>
                  <NumField value={intervalSecs} onChange={setIntervalSecs} />
                  <span className="text-muted">{t("tools.http.seconds")}</span>
                </div>
              </div>
              <div className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2.5">
              <FieldLabel>{t("tools.ws.intervalKind")}</FieldLabel>
              <div className="flex h-8.5 items-center gap-3">
                {(["ping", "text", "binary"] as const).map((k) => (
                  <label key={k} className="inline-flex items-center gap-1.5">
                    <input
                      type="radio"
                      name="ws-interval"
                      checked={intervalKind === k}
                      onChange={() => setIntervalKind(k)}
                      className="accent-accent"
                    />
                    {t(k === "ping" ? "tools.ws.intervalPing" : k === "binary" ? "tools.ws.binary" : "tools.ws.text")}
                  </label>
                ))}
              </div>
              {intervalKind !== "ping" && (
                <>
                  <FieldLabel top>{t("tools.ws.payload")}</FieldLabel>
                  <div className="min-w-0">
                    <TextArea
                      className="h-24"
                      value={intervalBody}
                      placeholder={t(intervalKind === "binary" ? "tools.ws.binaryPlaceholder" : "tools.ws.intervalBody")}
                      onChange={(e) => setIntervalBody(e.target.value)}
                    />
                  </div>
                </>
              )}
              </div>
            </div>
          )}
          {reqTab === "settings" && (
            <div className={formGrid}>
              <FieldLabel>{t("tools.http.timeout")}</FieldLabel>
              <div className="flex h-8.5 items-center gap-2">
                <NumField value={timeoutSecs} onChange={setTimeoutSecs} />
                <span className="text-muted">{t("tools.http.seconds")}</span>
              </div>
              <FieldLabel>{t("tools.ws.protocol")}</FieldLabel>
              <Input mono value={protocol} placeholder={t("tools.ws.protocolPlaceholder")} onChange={(e) => setProtocol(e.target.value)} />
            </div>
          )}
        </div>
      </div>

      <div className="flex min-h-0 flex-1 flex-col pt-1">
        {reqTab === "message" && respTab !== "messages" ? (
          <div className="min-h-0 flex-1 overflow-auto">
            <HeaderList
              headers={respTab === "reqHeaders" ? (handshake?.requestHeaders ?? []) : (handshake?.headers ?? [])}
              empty={t(respTab === "reqHeaders" ? "tools.http.noReqHeaders" : "tools.http.noHeaders")}
            />
          </div>
        ) : (
          <>
            <div className="flex shrink-0 flex-wrap items-center gap-2 pb-1.5">
              <span className="text-[13px] font-medium text-ink">{t("tools.ws.messages")}</span>
              <FilterChip active={filter === "all"} onClick={() => setFilter("all")}>
                {t("tools.ws.filterAll")}
              </FilterChip>
              <FilterChip active={filter === "sent"} onClick={() => setFilter("sent")}>
                {t("tools.ws.filterSent")}
              </FilterChip>
              <FilterChip active={filter === "received"} onClick={() => setFilter("received")}>
                {t("tools.ws.filterReceived")}
              </FilterChip>
              <div className="flex-1" />
              <Button size="sm" disabled={!log.length} onClick={() => { setLog([]); setSelected(null); }}>
                {t("tools.clear")}
              </Button>
            </div>

            {error && status === "idle" && !handshake ? (
              <div className="mb-2 flex shrink-0 items-start gap-2 rounded-lg border border-red-500/25 bg-red-500/[0.04] px-3 py-2 text-xs text-red-600 dark:text-red-400">
                <CircleAlert size={14} className="mt-0.5 shrink-0" />
                <span className="min-w-0 break-words">{error}</span>
              </div>
            ) : null}

            <div
              ref={listRef}
              className="min-h-0 flex-1 overflow-auto"
              onScroll={(e) => {
                const el = e.currentTarget;
                stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
              }}
            >
              {shown.length === 0 ? (
                <div className="flex h-full items-center justify-center px-4 text-center text-xs text-muted">
                  {status === "connecting" ? t("tools.ws.connecting") : t("tools.ws.resultHint")}
                </div>
              ) : (
                shown.map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    onClick={() => {
                      setSelected(m.id);
                      setReqTab("message");
                      setRespTab("messages");
                    }}
                    className={cx(
                      "flex w-full items-start gap-2 rounded-md px-3 py-1.5 text-left",
                      current?.id === m.id ? "bg-accent/10" : "hover:bg-subtle",
                    )}
                  >
                    <span className="mt-0.5 flex size-3.5 shrink-0 items-center justify-center">
                      {m.dir === "sent" ? (
                        <ArrowUpRight size={14} className="text-sky-600 dark:text-sky-400" />
                      ) : m.dir === "received" ? (
                        <ArrowDownLeft size={14} className="text-emerald-600 dark:text-emerald-400" />
                      ) : (
                        <span className="size-2 rounded-full bg-muted" />
                      )}
                    </span>
                    <span className="w-[5.6rem] shrink-0 font-mono text-[11px] text-muted tabular-nums">{clock(m.at)}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-[12px]">
                      {m.data || t(kindLabel(m.kind))}
                    </span>
                    {m.dir !== "sys" && <span className="shrink-0 text-[11px] text-muted tabular-nums">{formatBytes(m.size)}</span>}
                  </button>
                ))
              )}
            </div>
          </>
        )}
      </div>
    </div>
  );
}
