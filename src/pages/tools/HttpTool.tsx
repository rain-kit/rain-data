import { CircleAlert, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Button, cx, Input, PasswordInput, Select, TextArea } from "../../components/ui";
import { ErrorCode, errorCode, errorMessage, toolApi, type HttpHeader, type HttpResult } from "../../lib/api";
import { formatBytes, formatDuration, reformatJson } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import type { MessageKey } from "../../locales/zh-CN";
import { CopyButton } from "./common";

const methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] as const;
type Method = (typeof methods)[number];
type ReqTab = "params" | "auth" | "headers" | "body" | "settings";
type RespTab = "body" | "reqHeaders" | "headers";
type AuthKind = "none" | "bearer" | "basic";
type BodyMode = "none" | "raw";
type BodyView = "pretty" | "raw";

interface Kv {
  enabled: boolean;
  name: string;
  value: string;
}

const emptyKv = (): Kv => ({ enabled: true, name: "", value: "" });

const methodTone: Record<Method, string> = {
  GET: "text-emerald-600 dark:text-emerald-400",
  POST: "text-amber-600 dark:text-amber-400",
  PUT: "text-sky-600 dark:text-sky-400",
  PATCH: "text-violet-600 dark:text-violet-400",
  DELETE: "text-red-600 dark:text-red-400",
  HEAD: "text-emerald-600 dark:text-emerald-400",
  OPTIONS: "text-pink-600 dark:text-pink-400",
};

function statusTone(status: number) {
  if (status >= 200 && status < 300) return "text-emerald-600 dark:text-emerald-400";
  if (status >= 300 && status < 400) return "text-sky-600 dark:text-sky-400";
  return "text-red-600 dark:text-red-400";
}

function prettyBody(body: string): string | null {
  try {
    return reformatJson(body);
  } catch {
    return null;
  }
}

function withScheme(raw: string) {
  const s = raw.trim();
  if (!s) return "";
  return /^https?:\/\//i.test(s) ? s : `https://${s}`;
}

function readParams(url: string): Kv[] {
  try {
    const href = withScheme(url);
    if (!href) return [emptyKv()];
    const rows = [...new URL(href).searchParams.entries()].map(([name, value]) => ({ enabled: true, name, value }));
    return [...rows, emptyKv()];
  } catch {
    return [emptyKv()];
  }
}

function applyParams(url: string, rows: Kv[]): string {
  const raw = url.trim();
  if (!raw) return url;
  const hadScheme = /^https?:\/\//i.test(raw);
  try {
    const u = new URL(withScheme(raw));
    u.search = "";
    for (const r of rows) {
      if (!r.enabled || !r.name.trim()) continue;
      u.searchParams.append(r.name, r.value);
    }
    const out = u.toString();
    return hadScheme ? out : out.replace(/^https:\/\//i, "");
  } catch {
    return url;
  }
}

function filledCount(rows: Kv[]) {
  return rows.filter((r) => r.enabled && r.name.trim()).length;
}

function TabBar<T extends string>({
  value,
  onChange,
  items,
}: {
  value: T;
  onChange: (v: T) => void;
  items: { value: T; label: ReactNode }[];
}) {
  return (
    <div className="flex shrink-0 items-center gap-0.5 border-b border-line">
      {items.map((item) => (
        <button
          key={item.value}
          type="button"
          onClick={() => onChange(item.value)}
          className={cx(
            "-mb-px border-b-2 px-2.5 py-1.5 text-[13px] transition-colors",
            value === item.value ? "border-accent font-medium text-ink" : "border-transparent text-muted hover:text-ink",
          )}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}

function HeaderList({ headers, empty }: { headers: HttpHeader[]; empty: string }) {
  if (headers.length === 0) {
    return <div className="px-3 py-6 text-center text-xs text-muted">{empty}</div>;
  }
  return headers.map((h, i) => (
    <div key={`${h.name}-${i}`} className="flex gap-3 border-b border-line px-3 py-1.5 last:border-0">
      <span className="w-40 shrink-0 truncate font-mono text-[12px] text-muted" title={h.name}>
        {h.name}
      </span>
      <span className="selectable min-w-0 flex-1 font-mono text-[12px] break-all">{h.value}</span>
    </div>
  ));
}

function KvTable({
  rows,
  onChange,
  keyPlaceholder,
  valuePlaceholder,
}: {
  rows: Kv[];
  onChange: (rows: Kv[]) => void;
  keyPlaceholder: string;
  valuePlaceholder: string;
}) {
  const set = (i: number, patch: Partial<Kv>) => {
    const next = rows.map((r, j) => (j === i ? { ...r, ...patch } : r));
    const last = next[next.length - 1];
    onChange(last && (last.name || last.value) ? [...next, emptyKv()] : next);
  };
  return (
    <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-line">
      <table className="w-full border-collapse text-[13px]">
        <thead className="sticky top-0 bg-subtle text-left text-xs text-muted">
          <tr>
            <th className="w-8 border-b border-line px-2 py-1.5" />
            <th className="w-[38%] border-b border-line px-2 py-1.5 font-medium">{keyPlaceholder}</th>
            <th className="border-b border-line px-2 py-1.5 font-medium">{valuePlaceholder}</th>
            <th className="w-8 border-b border-line" />
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => (
            <tr key={i} className="border-b border-line last:border-0">
              <td className="px-2 py-1">
                <input
                  type="checkbox"
                  checked={r.enabled}
                  disabled={!r.name && !r.value}
                  onChange={(e) => set(i, { enabled: e.target.checked })}
                  className="accent-accent"
                />
              </td>
              <td className="px-1 py-1">
                <input
                  value={r.name}
                  placeholder={keyPlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => set(i, { name: e.target.value })}
                  className="h-7 w-full bg-transparent px-1.5 font-mono text-[12px] text-ink outline-none placeholder:text-muted/60"
                />
              </td>
              <td className="px-1 py-1">
                <input
                  value={r.value}
                  placeholder={valuePlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => set(i, { value: e.target.value })}
                  className="h-7 w-full bg-transparent px-1.5 font-mono text-[12px] text-ink outline-none placeholder:text-muted/60"
                />
              </td>
              <td className="px-1 py-1">
                {(r.name || r.value) && (
                  <button
                    type="button"
                    className="flex size-6 items-center justify-center rounded text-muted hover:bg-subtle hover:text-ink"
                    onClick={() => {
                      const next = rows.filter((_, j) => j !== i);
                      onChange(next.length ? next : [emptyKv()]);
                    }}
                  >
                    ×
                  </button>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export default function HttpTool() {
  const { t } = useI18n();
  const [method, setMethod] = useState<Method>("GET");
  const [url, setUrl] = useState("");
  const [params, setParams] = useState<Kv[]>([emptyKv()]);
  const [headers, setHeaders] = useState<Kv[]>([emptyKv()]);
  const [body, setBody] = useState("");
  const [bodyMode, setBodyMode] = useState<BodyMode>("none");
  const [auth, setAuth] = useState<AuthKind>("none");
  const [token, setToken] = useState("");
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [timeoutSecs, setTimeoutSecs] = useState("30");
  const [follow, setFollow] = useState(true);
  const [reqTab, setReqTab] = useState<ReqTab>("params");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState<HttpResult | null>(null);
  const [respTab, setRespTab] = useState<RespTab>("body");
  const [bodyView, setBodyView] = useState<BodyView>("pretty");
  const seq = useRef(0);

  const canBody = method !== "GET" && method !== "HEAD";
  const prettyJson = useMemo(() => (result && !result.binary ? prettyBody(result.body) : null), [result]);
  const shownBody = result ? (bodyView === "pretty" && prettyJson ? prettyJson : result.body) : "";
  const shownHeaders = result ? (respTab === "reqHeaders" ? result.requestHeaders : result.headers) : [];
  const paramCount = filledCount(params);
  const headerCount = filledCount(headers);

  useEffect(() => {
    return () => {
      seq.current += 1;
      void toolApi.cancel();
    };
  }, []);

  const changeUrl = (next: string) => {
    setUrl(next);
    setParams(readParams(next));
  };

  const changeParams = (rows: Kv[]) => {
    setParams(rows);
    setUrl((cur) => applyParams(cur, rows));
  };

  const send = async () => {
    const raw = url.trim();
    if (!raw || sending) return;
    const target = withScheme(raw);
    const n = ++seq.current;
    setSending(true);
    setError("");
    try {
      const timeout = Number(timeoutSecs);
      const reqHeaders: HttpHeader[] = headers.filter((h) => h.enabled && h.name.trim()).map((h) => ({ name: h.name.trim(), value: h.value }));
      if (auth === "bearer" && token.trim() && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
        reqHeaders.push({ name: "Authorization", value: `Bearer ${token.trim()}` });
      }
      if (auth === "basic" && (user || password) && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
        reqHeaders.push({ name: "Authorization", value: `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`${user}:${password}`)))}` });
      }
      const r = await toolApi.request({
        method,
        url: target,
        headers: reqHeaders,
        body: canBody && bodyMode === "raw" ? body : "",
        timeoutSecs: Number.isFinite(timeout) ? timeout : 30,
        followRedirects: follow,
      });
      if (n !== seq.current) return;
      setResult(r);
      setRespTab("body");
      setBodyView("pretty");
    } catch (e) {
      if (n !== seq.current) return;
      if (errorCode(e) === ErrorCode.httpCancelled) return;
      setError(errorMessage(e));
    } finally {
      if (n === seq.current) setSending(false);
    }
  };

  const stop = () => {
    seq.current += 1;
    setSending(false);
    void toolApi.cancel();
  };

  const tabLabel = (key: MessageKey, count?: number) => (
    <span className="inline-flex items-center gap-1">
      {t(key)}
      {count ? <span className="rounded bg-subtle px-1 font-mono text-[10px] text-muted tabular-nums">{count}</span> : null}
    </span>
  );

  return (
    <div
      className="flex h-full min-h-0 flex-col gap-2"
      onKeyDown={(e) => {
        if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
          e.preventDefault();
          void send();
        }
      }}
    >
      <div className="flex h-9 shrink-0 overflow-hidden rounded-lg border border-line bg-surface focus-within:border-accent focus-within:ring-3 focus-within:ring-accent/15">
        <select
          value={method}
          onChange={(e) => setMethod(e.target.value as Method)}
          className={cx("h-full w-[6.5rem] shrink-0 border-r border-line bg-subtle px-2 text-[13px] font-semibold outline-none", methodTone[method])}
        >
          {methods.map((m) => (
            <option key={m} value={m} className="bg-surface font-semibold text-ink">
              {m}
            </option>
          ))}
        </select>
        <input
          value={url}
          placeholder={t("tools.http.urlPlaceholder")}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => changeUrl(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void send();
          }}
          className="min-w-0 flex-1 bg-transparent px-3 font-mono text-[13px] text-ink outline-none placeholder:text-muted/60"
        />
        {sending ? (
          <Button variant="danger" className="!h-full rounded-none px-4" icon={<Square size={13} />} onClick={stop}>
            {t("query.stop")}
          </Button>
        ) : (
          <Button variant="primary" className="!h-full rounded-none px-4" disabled={!url.trim()} onClick={() => void send()}>
            {t("tools.http.send")}
          </Button>
        )}
      </div>

      <div className="flex min-h-0 flex-[0.95] flex-col">
        <TabBar
          value={reqTab}
          onChange={setReqTab}
          items={[
            { value: "params", label: tabLabel("tools.http.params", paramCount) },
            { value: "auth", label: t("tools.http.auth") },
            { value: "headers", label: tabLabel("tools.http.headers", headerCount) },
            { value: "body", label: t("tools.http.body") },
            { value: "settings", label: t("tools.http.settings") },
          ]}
        />
        <div className="flex min-h-0 flex-1 flex-col pt-2">
          {reqTab === "params" && (
            <KvTable rows={params} onChange={changeParams} keyPlaceholder={t("tools.http.key")} valuePlaceholder={t("tools.http.value")} />
          )}
          {reqTab === "headers" && (
            <KvTable rows={headers} onChange={setHeaders} keyPlaceholder={t("tools.http.key")} valuePlaceholder={t("tools.http.value")} />
          )}
          {reqTab === "auth" && (
            <div className="flex max-w-lg flex-col gap-3">
              <Select
                className="w-48"
                value={auth}
                onChange={setAuth}
                options={[
                  { value: "none", label: t("tools.http.authNone") },
                  { value: "bearer", label: t("tools.http.authBearer") },
                  { value: "basic", label: t("tools.http.authBasic") },
                ]}
              />
              {auth === "bearer" && (
                <Input mono value={token} placeholder={t("tools.http.token")} onChange={(e) => setToken(e.target.value)} />
              )}
              {auth === "basic" && (
                <div className="grid grid-cols-2 gap-2">
                  <Input value={user} placeholder={t("tools.http.username")} onChange={(e) => setUser(e.target.value)} />
                  <PasswordInput value={password} placeholder={t("tools.http.password")} onChange={(e) => setPassword(e.target.value)} />
                </div>
              )}
            </div>
          )}
          {reqTab === "body" && (
            <div className="flex min-h-0 flex-1 flex-col gap-2">
              <div className="flex shrink-0 items-center gap-3 text-[13px]">
                <label className="inline-flex items-center gap-1.5">
                  <input type="radio" name="http-body" checked={bodyMode === "none"} onChange={() => setBodyMode("none")} className="accent-accent" />
                  {t("tools.http.bodyNone")}
                </label>
                <label className="inline-flex items-center gap-1.5">
                  <input
                    type="radio"
                    name="http-body"
                    checked={bodyMode === "raw"}
                    disabled={!canBody}
                    onChange={() => setBodyMode("raw")}
                    className="accent-accent"
                  />
                  {t("tools.http.bodyRaw")}
                </label>
                <div className="flex-1" />
                <CopyButton text={body} />
              </div>
              {bodyMode === "raw" && canBody ? (
                <TextArea className="min-h-0 flex-1" value={body} placeholder={t("tools.http.bodyPlaceholder")} onChange={(e) => setBody(e.target.value)} />
              ) : (
                <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">
                  {canBody ? t("tools.http.bodyNoneHint") : t("tools.http.noBody")}
                </div>
              )}
            </div>
          )}
          {reqTab === "settings" && (
            <div className="flex max-w-sm flex-col gap-3 text-[13px]">
              <label className="flex items-center gap-2">
                <span className="w-24 text-muted">{t("tools.http.timeout")}</span>
                <Input className="w-20" value={timeoutSecs} onChange={(e) => setTimeoutSecs(e.target.value.replace(/[^\d]/g, ""))} />
                <span className="text-muted">{t("tools.http.seconds")}</span>
              </label>
              <label className="inline-flex items-center gap-2">
                <input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} className="accent-accent" />
                {t("tools.http.follow")}
              </label>
            </div>
          )}
        </div>
      </div>

      <div className="flex min-h-0 flex-1 flex-col border-t border-line pt-2">
        <div className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1 pb-1.5 text-xs">
          <span className="text-[13px] font-medium text-ink">{t("tools.http.response")}</span>
          {result && (
            <>
              <span className={cx("font-mono font-semibold tabular-nums", statusTone(result.status))}>
                {result.status} {result.statusText}
              </span>
              <span className="text-muted tabular-nums">
                {t("tools.http.time")}: {formatDuration(result.elapsedMs)}
              </span>
              <span className="text-muted tabular-nums">
                {t("tools.http.size")}: {formatBytes(result.size)}
              </span>
              {result.truncated && <span className="text-amber-600 dark:text-amber-400">{t("tools.http.truncated")}</span>}
              {result.binary && <span className="text-muted">{t("tools.http.binary")}</span>}
            </>
          )}
        </div>
        {result?.url && result.url !== withScheme(url) && (
          <div className="truncate pb-1 font-mono text-[11px] text-muted" title={result.url}>
            {result.url}
          </div>
        )}

        {error ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-2 rounded-lg border border-red-500/25 bg-red-500/[0.04] p-6 text-center">
            <CircleAlert size={20} className="text-red-600 dark:text-red-400" />
            <span className="max-w-md text-xs leading-relaxed break-words text-red-600 dark:text-red-400">{error}</span>
          </div>
        ) : !result ? (
          <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed border-line text-xs text-muted">
            {sending ? t("tools.http.sending") : t("tools.http.resultHint")}
          </div>
        ) : (
          <>
            <div className="flex shrink-0 items-center gap-2">
              <TabBar
                value={respTab}
                onChange={setRespTab}
                items={[
                  { value: "body", label: t("tools.http.respBody") },
                  { value: "reqHeaders", label: tabLabel("tools.http.headers", result.requestHeaders.length) },
                  { value: "headers", label: tabLabel("tools.http.respHeaders", result.headers.length) },
                ]}
              />
              <div className="flex-1" />
              {respTab === "body" && prettyJson && (
                <div className="flex rounded-md bg-subtle p-0.5 text-[11px]">
                  {(["pretty", "raw"] as const).map((v) => (
                    <button
                      key={v}
                      type="button"
                      onClick={() => setBodyView(v)}
                      className={cx("rounded px-2 py-0.5", bodyView === v ? "bg-surface font-medium text-ink shadow-sm" : "text-muted")}
                    >
                      {t(v === "pretty" ? "tools.http.pretty" : "tools.http.raw")}
                    </button>
                  ))}
                </div>
              )}
              <CopyButton text={respTab === "body" ? shownBody : shownHeaders.map((h) => `${h.name}: ${h.value}`).join("\n")} />
            </div>
            {respTab === "body" ? (
              <TextArea className="mt-2 min-h-0 flex-1 bg-subtle/30" readOnly value={shownBody} />
            ) : (
              <div className="mt-2 min-h-0 flex-1 overflow-auto rounded-lg border border-line">
                <HeaderList
                  headers={shownHeaders}
                  empty={t(respTab === "reqHeaders" ? "tools.http.noReqHeaders" : "tools.http.noHeaders")}
                />
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}
