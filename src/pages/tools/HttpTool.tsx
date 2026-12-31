import { ChevronDown, CircleAlert, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Button, cx, Input, Menu, PasswordInput, Select, TextArea } from "../../components/ui";
import { ErrorCode, errorCode, errorMessage, toolApi, type HttpHeader, type HttpResult } from "../../lib/api";
import { formatBytes, formatDuration, reformatJson } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import type { MessageKey } from "../../locales/zh-CN";
import { CopyButton, useCopy } from "./common";
import { emptyKv, filledCount, HeaderList, KvTable, TabBar, type Kv } from "./requestUi";

const methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] as const;
type Method = (typeof methods)[number];
type ReqTab = "params" | "auth" | "headers" | "body" | "settings";
type RespTab = "body" | "reqHeaders" | "headers";
type AuthKind = "none" | "bearer" | "basic";
type BodyMode = "none" | "raw";
type BodyView = "pretty" | "raw";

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

function shellQuote(s: string) {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

function psQuote(s: string) {
  return `'${s.replace(/'/g, "''")}'`;
}

function requestHeaders(headers: Kv[], auth: AuthKind, token: string, user: string, password: string): HttpHeader[] {
  const reqHeaders: HttpHeader[] = headers.filter((h) => h.enabled && h.name.trim()).map((h) => ({ name: h.name.trim(), value: h.value }));
  if (auth === "bearer" && token.trim() && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
    reqHeaders.push({ name: "Authorization", value: `Bearer ${token.trim()}` });
  }
  if (auth === "basic" && (user || password) && !reqHeaders.some((h) => h.name.toLowerCase() === "authorization")) {
    reqHeaders.push({ name: "Authorization", value: `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`${user}:${password}`)))}` });
  }
  return reqHeaders;
}

interface CopyRequest {
  method: Method;
  url: string;
  headers: HttpHeader[];
  body: string;
  timeoutSecs: number;
  followRedirects: boolean;
}

function curlOf(opts: CopyRequest) {
  const parts = [`curl -X ${opts.method} ${shellQuote(opts.url)}`];
  if (opts.followRedirects) {
    parts.push("-L");
    parts.push("--max-redirs 10");
  }
  parts.push(`--max-time ${opts.timeoutSecs}`);
  for (const h of opts.headers) parts.push(`-H ${shellQuote(`${h.name}: ${h.value}`)}`);
  if (opts.body) parts.push(`--data-raw ${shellQuote(opts.body)}`);
  return parts.join(" \\\n  ");
}

function powershellOf(opts: CopyRequest) {
  const lines: string[] = [];
  if (opts.headers.length) {
    lines.push("$headers = @{");
    for (const h of opts.headers) lines.push(`  ${psQuote(h.name)} = ${psQuote(h.value)}`);
    lines.push("}");
  }
  const parts = ["Invoke-WebRequest", `-Uri ${psQuote(opts.url)}`, `-Method ${opts.method}`];
  if (opts.headers.length) parts.push("-Headers $headers");
  if (opts.body) parts.push(`-Body ${psQuote(opts.body)}`);
  parts.push(`-TimeoutSec ${opts.timeoutSecs}`);
  parts.push(`-MaximumRedirection ${opts.followRedirects ? 10 : 0}`);
  lines.push(parts.join(" `\n  "));
  return lines.join("\n");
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

export default function HttpTool() {
  const { t } = useI18n();
  const copy = useCopy();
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
      const r = await toolApi.request({
        method,
        url: target,
        headers: requestHeaders(headers, auth, token, user, password),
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

  const copyRequest = (as: "curl" | "powershell") => {
    const raw = url.trim();
    if (!raw) return;
    const timeout = Number(timeoutSecs);
    const req: CopyRequest = {
      method,
      url: withScheme(raw),
      headers: requestHeaders(headers, auth, token, user, password),
      body: canBody && bodyMode === "raw" ? body : "",
      timeoutSecs: Number.isFinite(timeout) ? timeout : 30,
      followRedirects: follow,
    };
    void copy(as === "powershell" ? powershellOf(req) : curlOf(req));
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
        <div className="flex shrink-0 items-end gap-2">
          <TabBar
            className="min-w-0 flex-1"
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
          <Menu
            align="end"
            items={[
              { label: "cURL", onClick: () => copyRequest("curl") },
              { label: "PowerShell", onClick: () => copyRequest("powershell") },
            ]}
            trigger={(open, isOpen) => (
              <Button size="sm" className="mb-1.5" disabled={!url.trim()} onClick={open}>
                {t("tools.copy")}
                <ChevronDown size={13} className={cx("transition-transform", isOpen && "rotate-180")} />
              </Button>
            )}
          />
        </div>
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
