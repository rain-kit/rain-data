import { ArrowLeft, Check, FilePlus, FolderOpen, Loader2, Lock, Network, PlugZap, Search, Settings2, SlidersHorizontal } from "lucide-react";
import { useEffect, useMemo, useState, type KeyboardEvent, type ReactNode } from "react";
import { connApi, errorMessage, settingsApi } from "../lib/api";
import { loadGroups } from "../lib/groups";
import { CONN_COLORS, DEFAULT_CONNECT_TIMEOUT, DEFAULT_PORT, DEFAULT_USER, isLinux, KIND_LABEL, KINDS, MAX_CONNECT_TIMEOUT, MAX_KEEPALIVE, TLS_PORT, type ConnColor } from "../lib/format";
import { tm, useI18n } from "../lib/i18n";
import { useConns, useToast } from "../lib/store";
import { awsRegionOf } from "../lib/search";
import { DEFAULT_KV_CONFIG, SENTINEL_PORT, type ConnView, type DbKind, type KindInfo, type MssqlAuth, type OracleRole, type SaveConnReq, type SearchAuth, type SslMode, type TnsEntry, type TnsNames } from "../lib/types";
import { netFromConn, netToReq, OracleSslPanel, ProxyFields, SecretInput, Section, SslPanel, validateNet, type NetForm } from "./ConnNetwork";
import KindIcon from "./KindIcon";
import { SshPanel } from "./SshEditor";
import { Button, ComboInput, cx, Dialog, Empty, Field, Input, PasswordInput, Segmented, Select, SwitchRow } from "./ui";

type EditorTab = "general" | "ssh" | "ssl" | "advanced";

const ADVANCED_KEYS = ["connectTimeout", "keepalive", "timeZone", "showDatabases", "commandTimeout", "separator", "scanCount"];
const MAX_COMMAND_TIMEOUT = 3600;
const MAX_SCAN_COUNT = 100_000;
const MAX_SEPARATOR_LEN = 8;

/** 错误键属于哪个页签：SSH 配置在 SSH 页，代理和连接参数在高级页。 */
const tabOf = (key: string): EditorTab =>
  key.startsWith("ssh.")
    ? "ssh"
    : key.startsWith("ssl.")
      ? "ssl"
      : key.startsWith("proxy.") || ADVANCED_KEYS.includes(key)
        ? "advanced"
        : "general";

let kindsCache: Promise<KindInfo[]> | null = null;
const loadKinds = () =>
  (kindsCache ??= connApi.kinds().catch((e) => {
    kindsCache = null;
    throw e;
  }));

/** 选择数据库类型时，除显示名和 kind 以外也能搜到的写法。 */
const KIND_ALIASES: Partial<Record<DbKind, string[]>> = {
  mysql: ["mariadb"],
  postgres: ["pg"],
  dameng: ["達夢"],
  clickhouse: ["ck"],
  elasticsearch: ["es"],
};

/** 按名称筛选数据库类型，不区分大小写，忽略空格。和简写完全一致时只留那一种，否则 es 会先匹配到 Postgres。 */
function searchKinds(query: string): DbKind[] {
  const norm = (s: string) => s.toLowerCase().replace(/\s+/g, "");
  const q = norm(query);
  const exact = KINDS.filter((k) => KIND_ALIASES[k]?.includes(q));
  return exact.length ? exact : KINDS.filter((k) => [KIND_LABEL[k], k, ...(KIND_ALIASES[k] ?? [])].some((s) => norm(s).includes(q)));
}

/** 达梦的时区只能写成偏移。 */
const OFFSET_ZONE_RE = /^([+-]\d{1,2}:\d{2}|UTC|GMT|Z)?$/i;
const TIME_ZONE_RE = /^[A-Za-z0-9+\-:/_]*$/;

interface Form {
  kind: DbKind;
  name: string;
  group: string;
  color: string;
  note: string;
  host: string;
  port: string;
  user: string;
  password: string;
  savePassword: boolean;
  clearPassword: boolean;
  database: string;
  showDatabases: string;
  file: string;
  connectTimeout: string;
  production: boolean;
  readOnly: boolean;
  charset: string;
  timeZone: string;
  keepalive: string;
  initSql: string;
  commandTimeout: string;
  separator: string;
  scanCount: string;
  /** 经 Sentinel 连接（Redis）。 */
  sentinel: boolean;
  master: string;
  /** 其他 Sentinel，一行一个。 */
  sentinelNodes: string;
  sentinelUser: string;
  sentinelPassword: string;
  /** 按 Cluster 连接（Redis）。 */
  cluster: boolean;
  /** 其他种子节点，一行一个。 */
  clusterNodes: string;
  /** 搜索引擎的认证方式和路径前缀。 */
  searchAuth: SearchAuth;
  searchPath: string;
  /** 搜索引擎按完整地址填写；保存时拆成协议、主机、端口和路径前缀。 */
  searchUrlMode: boolean;
  searchUrl: string;
  /** IAM 认证：Access Key ID 填在 user，Secret Access Key 填在 password。 */
  awsRegion: string;
  awsTemporary: boolean;
  awsSessionToken: string;
  /** Oracle 的服务名；oracleSid 为 true 时是 SID。 */
  oracleService: string;
  oracleSid: boolean;
  oracleRole: OracleRole;
  oracleClientDir: string;
  /** 按连接描述（TNS）连接，不用主机、端口和服务名。 */
  oracleTns: boolean;
  oracleDescriptor: string;
  oracleWallet: string;
  oracleCertDn: string;
  /** SQL Server 的实例名、登录方式和加密选项。 */
  mssqlInstance: string;
  mssqlAuth: MssqlAuth;
  mssqlTenant: string;
  mssqlClientId: string;
  mssqlSpn: string;
  mssqlStrict: boolean;
  mssqlReadIntent: boolean;
  net: NetForm;
}

/** 下载 Oracle Instant Client 的页面。 */
const ORACLE_CLIENT_URL = "https://www.oracle.com/database/technologies/instant-client/downloads.html";
/** 会写进连接描述符，不能带它的语法字符；规则和后端的 oracle::valid_name 一致。 */
const ORACLE_NAME_RE = /^[^()='"\\\s]*$/;

/** 实际的加密方式。按连接描述连接时由里面的协议决定，没有选过怎样校验时按描述里的设置；和后端的 normalize_oracle 一致。 */
function oracleSslMode(f: Form): SslMode {
  const m = f.net.ssl.mode;
  const verify = m === "verifyCa" || m === "verifyFull";
  if (!f.oracleTns) return verify ? m : m === "require" ? "verifyCa" : "disable";
  if (!/PROTOCOL\s*=\s*"?TCPS\b/i.test(f.oracleDescriptor)) return "disable";
  if (verify) return m;
  return /SSL_SERVER_DN_MATCH\s*=\s*"?(NO|OFF|FALSE)\b/i.test(f.oracleDescriptor) ? "verifyCa" : "verifyFull";
}

/** SQL Server 的实例名可以写在主机里：`主机\实例`。 */
const mssqlInstance = (f: Form) => f.mssqlInstance.trim() || (f.host.split("\\")[1] ?? "").split(",")[0].trim();
/** 端口写在主机里：`主机,端口`。 */
const mssqlHostPort = (f: Form) => /,\s*\d+\s*$/.test(f.host);

const isSearchKind = (k: DbKind) => k === "elasticsearch" || k === "opensearch";
/** 新建搜索引擎连接时的默认值：Elasticsearch 用 HTTP、不认证；OpenSearch 默认开启安全插件，用 HTTPS 和 admin。 */
const SEARCH_DEFAULTS: Partial<Record<DbKind, { auth: SearchAuth; ssl: SslMode }>> = {
  elasticsearch: { auth: "none", ssl: "disable" },
  opensearch: { auth: "basic", ssl: "require" },
};

const SEARCH_PATH_RE = /^[A-Za-z0-9/\-_.~%]*$/;
const isHttps = (mode: SslMode) => mode !== "disable" && mode !== "prefer";

/** 切换 HTTP 或 HTTPS；已经是 HTTPS 时保留原来的证书校验方式。 */
function withHttps(net: NetForm, on: boolean): NetForm {
  if (on === isHttps(net.ssl.mode)) return net;
  return { ...net, ssl: { ...net.ssl, mode: on ? "require" : "disable" } };
}

interface SearchUrl {
  https: boolean;
  host: string;
  port: number;
  path: string;
}

/** 拆开搜索引擎的完整地址。没写协议时按 https 决定，没写端口时 HTTP 用 80、HTTPS 用 443；不能带用户名、查询参数和锚点。 */
function parseSearchUrl(s: string, https: boolean): SearchUrl | null {
  const text = s.trim();
  if (!text) return null;
  let u: URL;
  try {
    u = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `${https ? "https" : "http"}://${text}`);
  } catch {
    return null;
  }
  if ((u.protocol !== "http:" && u.protocol !== "https:") || !u.hostname || u.username || u.password || u.search || u.hash) return null;
  const tls = u.protocol === "https:";
  return {
    https: tls,
    host: u.hostname.replace(/^\[(.*)\]$/, "$1"),
    port: u.port ? Number(u.port) : tls ? 443 : 80,
    path: u.pathname.replace(/\/+$/, ""),
  };
}

/** 由主机、端口、协议和路径前缀拼出完整地址，端口是协议的默认端口时省略。 */
function searchUrlOf(f: Form): string {
  const host = f.host.trim();
  if (!host) return "";
  const https = isHttps(f.net.ssl.mode);
  const port = f.port.trim() || String(DEFAULT_PORT[f.kind]);
  const path = f.searchPath.trim().replace(/^\/+|\/+$/g, "");
  return `${https ? "https" : "http"}://${host.includes(":") && !host.startsWith("[") ? `[${host}]` : host}${
    port === (https ? "443" : "80") ? "" : `:${port}`
  }${path ? `/${path}` : ""}`;
}

const parseFormUrl = (f: Form) => parseSearchUrl(f.searchUrl, isHttps(f.net.ssl.mode));

/** 把拆出来的地址填回主机、端口、路径前缀和 SSL。 */
const applySearchUrl = (f: Form, u: SearchUrl): Form => ({
  ...f,
  host: u.host,
  port: String(u.port),
  searchPath: u.path,
  net: withHttps(f.net, u.https),
});

type Deploy = "direct" | "sentinel" | "cluster";
const deployOf = (f: Form): Deploy => (f.sentinel ? "sentinel" : f.cluster ? "cluster" : "direct");

/** host:port 或 host，IPv6 写成 [::1]:26379；规则与后端的 parse_addr 一致。 */
function addrOk(s: string): boolean {
  let host = s;
  let port: string | null = null;
  if (s.startsWith("[")) {
    const i = s.indexOf("]");
    if (i < 0) return false;
    host = s.slice(1, i);
    const tail = s.slice(i + 1);
    if (tail) {
      if (!tail.startsWith(":")) return false;
      port = tail.slice(1);
    }
  } else {
    const i = s.lastIndexOf(":");
    if (i >= 0 && !s.slice(0, i).includes(":")) {
      host = s.slice(0, i);
      port = s.slice(i + 1);
    }
  }
  return !!host && !/\s/.test(host) && (port === null || isInt(port, 1, 65535));
}

const MAX_SENTINELS = 16;
const MAX_SEEDS = 16;

/** 键是 Form 的字段名，或 ConnNetwork 里的 ssh.*、jump.*、ssl.*、proxy.*。 */
type Errors = Record<string, string | undefined>;

const isInt = (v: string, min: number, max: number) => /^\d+$/.test(v.trim()) && Number(v) >= min && Number(v) <= max;

/** 默认端口，加密后用另一个端口的数据库（ClickHouse 的 HTTPS）按 SSL 方式决定。 */
const portFor = (kind: DbKind, mode: SslMode) => (isHttps(mode) ? TLS_PORT[kind] : undefined) ?? DEFAULT_PORT[kind];

/** 表单里显示的端口。没保存过端口时用该数据库的默认端口，SQLite 没有端口。 */
function portText(kind: DbKind, mode: SslMode, port?: number): string {
  if (port) return String(port);
  return kind === "sqlite" ? "" : String(portFor(kind, mode));
}

function fromConn(c: ConnView | null, kind: DbKind, group?: string): Form {
  const k = c?.kind ?? kind;
  const kvConf = { ...DEFAULT_KV_CONFIG, ...c?.kv };
  const form: Form = {
    kind: k,
    name: c?.name ?? "",
    group: c?.group ?? group ?? "",
    color: c?.color ?? "",
    note: c?.note ?? "",
    host: c?.host ?? (k === "sqlite" ? "" : "localhost"),
    // 有实例名、没有端口时由 SQL Server Browser 查询。
    port: c?.mssql?.instance && !c.port ? "" : portText(k, c?.ssl?.mode ?? "disable", c?.port),
    user: c?.user ?? DEFAULT_USER[k],
    password: "",
    savePassword: c?.savePassword ?? true,
    clearPassword: false,
    database: c?.database ?? "",
    showDatabases: (c?.showDatabases ?? []).join("\n"),
    file: c?.file ?? "",
    connectTimeout: String(c?.connectTimeout ?? DEFAULT_CONNECT_TIMEOUT),
    production: c?.production ?? false,
    readOnly: c?.readOnly ?? false,
    charset: c?.charset ?? "",
    timeZone: c?.timeZone ?? "",
    keepalive: String(c?.keepalive ?? 0),
    initSql: c?.initSql ?? "",
    commandTimeout: String(kvConf.commandTimeout),
    separator: kvConf.separator,
    scanCount: String(kvConf.scanCount),
    sentinel: !!kvConf.sentinel?.master,
    master: kvConf.sentinel?.master ?? "",
    sentinelNodes: (kvConf.sentinel?.nodes ?? []).join("\n"),
    sentinelUser: kvConf.sentinel?.user ?? "",
    sentinelPassword: "",
    cluster: !kvConf.sentinel?.master && !!kvConf.cluster?.enabled,
    clusterNodes: (kvConf.cluster?.nodes ?? []).join("\n"),
    searchAuth: c ? (c.search?.auth ?? "basic") : (SEARCH_DEFAULTS[k]?.auth ?? "basic"),
    searchPath: c?.search?.path ?? c?.clickhouse?.path ?? "",
    searchUrlMode: !c?.search?.hostPort,
    searchUrl: "",
    awsRegion: c?.search?.aws?.region ?? "",
    awsTemporary: !!c?.search?.aws?.temporary,
    awsSessionToken: "",
    oracleService: c?.oracle?.service ?? "",
    oracleSid: !!c?.oracle?.sid,
    oracleRole: c?.oracle?.role ?? "default",
    oracleClientDir: c?.oracle?.clientDir ?? "",
    oracleTns: !!c?.oracle?.descriptor,
    oracleDescriptor: c?.oracle?.descriptor ?? "",
    oracleWallet: c?.oracle?.walletDir ?? "",
    oracleCertDn: c?.oracle?.certDn ?? "",
    mssqlInstance: c?.mssql?.instance ?? "",
    mssqlAuth: c?.mssql?.auth ?? "sql",
    mssqlTenant: c?.mssql?.tenant ?? "",
    mssqlClientId: c?.mssql?.clientId ?? "",
    mssqlSpn: c?.mssql?.spn ?? "",
    mssqlStrict: !!c?.mssql?.strict,
    mssqlReadIntent: !!c?.mssql?.readIntent,
    net: withSearchSsl(netFromConn(c), c ? null : k),
  };
  return isSearchKind(k) && form.searchUrlMode ? { ...form, searchUrl: searchUrlOf(form) } : form;
}

/** 新建搜索引擎连接时按类型设好 HTTP 或 HTTPS。 */
function withSearchSsl(net: NetForm, kind: DbKind | null): NetForm {
  const d = kind && SEARCH_DEFAULTS[kind];
  return d ? { ...net, ssl: { ...net.ssl, mode: d.ssl } } : net;
}

const lines = (s: string) =>
  s
    .split(/[\n,]/)
    .map((x) => x.trim())
    .filter(Boolean);
const sentinelNodes = (f: Form) => lines(f.sentinelNodes);
const clusterNodes = (f: Form) => lines(f.clusterNodes);

function toReq(form: Form, id: string): SaveConnReq {
  const url = isSearchKind(form.kind) && form.searchUrlMode ? parseFormUrl(form) : null;
  const f = url ? applySearchUrl(form, url) : form;
  return {
    id,
    name: f.name.trim(),
    kind: f.kind,
    group: f.group.trim(),
    color: f.color,
    note: f.note,
    host: f.host.trim(),
    port: f.port.trim() ? Number(f.port) : 0,
    user: f.user.trim(),
    password: f.password,
    savePassword: f.savePassword,
    clearPassword: f.clearPassword,
    // Oracle 没有默认数据库一项，打开后用登录用户的模式。
    database: f.kind === "oracle" ? "" : f.database.trim(),
    showDatabases: f.showDatabases
      .split(/[\n,]/)
      .map((s) => s.trim())
      .filter(Boolean),
    file: f.file.trim(),
    connectTimeout: Number(f.connectTimeout) || DEFAULT_CONNECT_TIMEOUT,
    production: f.production,
    readOnly: f.readOnly,
    charset: f.charset,
    timeZone: f.timeZone.trim(),
    keepalive: Number(f.keepalive) || 0,
    initSql: f.initSql,
    kv: {
      commandTimeout: Number(f.commandTimeout) || 0,
      separator: f.separator,
      scanCount: Number(f.scanCount) || DEFAULT_KV_CONFIG.scanCount,
      sentinel: f.sentinel
        ? { master: f.master.trim(), nodes: sentinelNodes(f), user: f.sentinelUser.trim(), password: f.sentinelPassword }
        : undefined,
      cluster: f.cluster && !f.sentinel ? { enabled: true, nodes: clusterNodes(f) } : undefined,
    },
    search: isSearchKind(f.kind)
      ? {
          auth: f.searchAuth,
          path: f.searchPath.trim(),
          hostPort: !f.searchUrlMode || undefined,
          aws:
            f.searchAuth === "aws"
              ? {
                  region: f.awsRegion.trim(),
                  temporary: f.awsTemporary,
                  sessionToken: f.awsSessionToken.trim(),
                }
              : undefined,
        }
      : undefined,
    clickhouse: f.kind === "clickhouse" ? { path: f.searchPath.trim() } : undefined,
    oracle:
      f.kind === "oracle"
        ? {
            service: f.oracleService.trim(),
            sid: f.oracleSid,
            role: f.oracleRole,
            clientDir: f.oracleClientDir.trim(),
            descriptor: f.oracleTns ? f.oracleDescriptor.trim() : undefined,
            walletDir: f.oracleWallet.trim(),
            certDn: f.oracleCertDn.trim(),
          }
        : undefined,
    mssql:
      f.kind === "mssql"
        ? {
            instance: f.mssqlInstance.trim(),
            auth: f.mssqlAuth,
            tenant: f.mssqlTenant.trim(),
            clientId: f.mssqlClientId.trim(),
            spn: f.mssqlSpn.trim(),
            strict: f.mssqlStrict,
            readIntent: f.mssqlReadIntent,
          }
        : undefined,
    ...netToReq(f.kind === "oracle" ? { ...f.net, ssl: { ...f.net.ssl, mode: oracleSslMode(f), caFile: "", certFile: "", keyFile: "" } } : f.net, f.kind),
  };
}

/** 新建或编辑连接。kind 和 group 是新建时的初始值。 */
export default function ConnEditor({
  open,
  conn,
  kind = "mysql",
  group,
  onClose,
  onSaved,
}: {
  open: boolean;
  conn: ConnView | null;
  kind?: DbKind;
  group?: string;
  onClose: () => void;
  onSaved?: (c: ConnView) => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const { conns } = useConns();
  const [f, setF] = useState<Form>(() => fromConn(conn, kind, group));
  const [errors, setErrors] = useState<Errors>({});
  const [tab, setTab] = useState<EditorTab>("general");
  /** 新建时先选数据库类型，再填写连接信息。 */
  const [step, setStep] = useState<"kind" | "form">(conn ? "form" : "kind");
  const [kindQuery, setKindQuery] = useState("");
  const [busy, setBusy] = useState<"test" | "save" | null>(null);
  /** 检测 Oracle 客户端库的结果。 */
  const [client, setClient] = useState<{ state: "checking" } | { state: "ok"; version: string; restart: boolean } | { state: "error"; message: string } | null>(null);
  /** 选过的 tnsnames.ora。 */
  const [tns, setTns] = useState<TnsNames | null>(null);
  const [kinds, setKinds] = useState<KindInfo[]>([]);

  useEffect(() => {
    loadKinds().then(setKinds, () => {});
  }, []);

  useEffect(() => {
    if (!open) return;
    setF(fromConn(conn, kind, group));
    setErrors({});
    setClient(null);
    setTns(null);
    setTab("general");
    setStep(conn ? "form" : "kind");
    setKindQuery("");
  }, [open, conn, kind, group]);

  const groups = useMemo(() => [...new Set([...loadGroups(), ...conns.map((c) => c.group).filter((g): g is string => !!g)])], [conns, open]);
  const file = f.kind === "sqlite";
  const info = kinds.find((k) => k.kind === f.kind);
  const charsets = info?.charsets ?? [];
  const kv = info?.caps.model === "keyValue";
  const search = isSearchKind(f.kind);
  const sql = !kv && !search;
  const oracle = f.kind === "oracle";
  const dameng = f.kind === "dameng";
  const mssql = f.kind === "mssql";
  /** Windows 身份验证不填用户名和密码，在浏览器里登录不填密码。 */
  const noUser = mssql && f.mssqlAuth === "windows";
  const noPassword = noUser || (mssql && f.mssqlAuth === "entraInteractive");
  const principal = mssql && f.mssqlAuth === "entraPrincipal";
  const asSchema = !!info?.caps.databasesAreSchemas;
  const https = isHttps(f.net.ssl.mode);
  const aws = search && f.searchAuth === "aws";
  const detectedRegion = aws ? awsRegionOf(f.searchUrlMode ? (parseFormUrl(f)?.host ?? "") : f.host) : "";

  const set = <K extends keyof Form>(k: K, v: Form[K]) => {
    setF((cur) => ({ ...cur, [k]: v }));
    setErrors((cur) => (cur[k] ? { ...cur, [k]: undefined } : cur));
  };

  /** 按完整地址填写时，在 SSL 页换了 HTTP 或 HTTPS 也改掉地址里的协议；端口还是默认值时跟着换。 */
  const setNet = (net: NetForm, key?: string) => {
    setF((cur) => {
      const on = isHttps(net.ssl.mode);
      if (TLS_PORT[cur.kind] && Number(cur.port) === portFor(cur.kind, cur.net.ssl.mode)) return { ...cur, net, port: String(portFor(cur.kind, net.ssl.mode)) };
      if (!isSearchKind(cur.kind) || !cur.searchUrlMode || on === isHttps(cur.net.ssl.mode) || !cur.searchUrl.trim()) return { ...cur, net };
      const rest = cur.searchUrl.trim().replace(/^https?:\/\//i, "");
      return { ...cur, net, searchUrl: `${on ? "https" : "http"}://${rest}` };
    });
    if (key) setErrors((cur) => (cur[key] ? { ...cur, [key]: undefined } : cur));
  };

  const setKind = (k: DbKind) => {
    if (k === "sqlite" && (tab === "ssh" || tab === "ssl")) setTab("general");
    setF((prev) => {
      const parsed = isSearchKind(prev.kind) && prev.searchUrlMode ? parseFormUrl(prev) : null;
      const cur = parsed ? applySearchUrl(prev, parsed) : prev;
      const d = SEARCH_DEFAULTS[k];
      const was = SEARCH_DEFAULTS[cur.kind];
      // 认证方式和协议还是上一种的默认值时跟着换；在两种搜索引擎之间按完整地址填写时协议由地址决定。
      const keepNet = (!!was && !!d && cur.searchUrlMode) || (was ? cur.net.ssl.mode !== was.ssl : !d);
      const net: NetForm = keepNet ? cur.net : d ? withSearchSsl(cur.net, k) : { ...cur.net, ssl: { ...cur.net.ssl, mode: "prefer" } };
      const next: Form = {
        ...cur,
        kind: k,
        // 用户名、端口还是上一种数据库的默认值时跟着换。
        user: cur.user === DEFAULT_USER[cur.kind] ? DEFAULT_USER[k] : cur.user,
        port: !cur.port.trim() || Number(cur.port) === portFor(cur.kind, cur.net.ssl.mode) ? portText(k, net.ssl.mode) : cur.port,
        host: k !== "sqlite" && !cur.host ? "localhost" : cur.host,
        searchAuth: d && (!was || cur.searchAuth === was.auth) ? d.auth : cur.searchAuth === "apiKey" && k !== "elasticsearch" ? "basic" : cur.searchAuth,
        net,
      };
      // 地址填不对时保留原文；从别的数据库换过来时按主机和端口拼出地址。
      return d && next.searchUrlMode && (parsed || !was) ? { ...next, searchUrl: searchUrlOf(next) } : next;
    });
  };

  /** 用户名一栏在 AWS IAM 下填 Access Key ID，不沿用默认用户名。 */
  const setSearchAuth = (a: SearchAuth) =>
    setF((cur) => {
      const def = DEFAULT_USER[cur.kind] ?? "";
      const user = a === "aws" ? (cur.user === def ? "" : cur.user) : cur.searchAuth === "aws" && !cur.user ? def : cur.user;
      return { ...cur, searchAuth: a, user };
    });

  const setHttps = (on: boolean) => setNet(withHttps(f.net, on));

  /** 在主机和端口、完整地址之间切换，已经填写的内容转成另一种写法。 */
  const setSearchUrlMode = (on: boolean) => {
    setF((cur) => {
      if (on) return { ...cur, searchUrlMode: true, searchUrl: searchUrlOf(cur) };
      const u = parseFormUrl(cur);
      return { ...(u ? applySearchUrl(cur, u) : cur), searchUrlMode: false };
    });
    setErrors((cur) => ({ ...cur, host: undefined, port: undefined, searchPath: undefined, searchUrl: undefined }));
  };

  /** 地址里的协议同步到 SSL，SSL 页按 HTTP 或 HTTPS 显示。 */
  const setSearchUrl = (v: string) => {
    setF((cur) => {
      const u = parseSearchUrl(v, isHttps(cur.net.ssl.mode));
      return { ...cur, searchUrl: v, net: u ? withHttps(cur.net, u.https) : cur.net };
    });
    setErrors((cur) => (cur.searchUrl ? { ...cur, searchUrl: undefined } : cur));
  };

  /** 切换连接方式；端口还是原来方式的默认值时跟着换。 */
  const setDeploy = (d: Deploy) => {
    const portOf = (x: Deploy) => (x === "sentinel" ? SENTINEL_PORT : DEFAULT_PORT[f.kind]);
    const [from, to] = [portOf(deployOf(f)), portOf(d)];
    setF((cur) => ({
      ...cur,
      sentinel: d === "sentinel",
      cluster: d === "cluster",
      port: !cur.port.trim() || Number(cur.port) === from ? String(to) : cur.port,
    }));
    setErrors((cur) => ({ ...cur, master: undefined, sentinelNodes: undefined, clusterNodes: undefined, database: undefined }));
  };

  const validate = (): Errors => {
    const e: Errors = {};
    if (file) {
      if (!f.file.trim()) e.file = t("err.conn.fileRequired");
    } else {
      if (search && f.searchUrlMode) {
        const u = parseFormUrl(f);
        if (!f.searchUrl.trim()) e.searchUrl = t("search.editor.urlRequired");
        else if (!u) e.searchUrl = t("search.editor.urlInvalid");
        else if (!SEARCH_PATH_RE.test(u.path)) e.searchUrl = t("err.conn.searchPathInvalid", { value: u.path });
      } else if (!(oracle && f.oracleTns)) {
        if (!f.host.trim()) e.host = t("err.conn.hostRequired");
        else if (search && /[/\s]/.test(f.host.trim())) e.host = t("err.conn.searchHostInvalid");
        if (f.port.trim() && !isInt(f.port, 1, 65535)) e.port = t("editor.portInvalid");
        if ((search || f.kind === "clickhouse") && !SEARCH_PATH_RE.test(f.searchPath.trim())) e.searchPath = t("err.conn.searchPathInvalid", { value: f.searchPath.trim() });
      }
      if (!f.user.trim() && !info?.caps.optionalUser) e.user = t("err.conn.userRequired");
      if (mssql) {
        if (!f.user.trim() && (principal || f.mssqlAuth === "sql")) e.user = t("err.conn.userRequired");
        if (principal && !f.mssqlTenant.trim()) e.mssqlTenant = t("err.conn.mssqlTenant");
        const tunneled = f.net.ssh.enabled || f.net.proxy.mode !== "none";
        if (mssqlInstance(f) && !f.port.trim() && !mssqlHostPort(f) && tunneled) e.port = t("err.conn.mssqlPort");
      }
      if (oracle && f.oracleTns) {
        const d = f.oracleDescriptor.trim();
        if (!d) e.oracleDescriptor = t("editor.oracle.descriptorRequired");
        else if (!d.includes("(")) e.oracleDescriptor = t("err.conn.oracleAlias", { value: d });
      } else if (oracle) {
        const name = f.oracleService.trim();
        if (!name) e.oracleService = t("err.conn.oracleServiceRequired");
        else if (!ORACLE_NAME_RE.test(name)) e.oracleService = t("err.conn.oracleNameInvalid", { value: name });
        if (!e.host && !ORACLE_NAME_RE.test(f.host.trim())) e.host = t("err.conn.oracleNameInvalid", { value: f.host.trim() });
      }
      if (aws) {
        const region = f.awsRegion.trim().toLowerCase();
        if (!f.user.trim()) e.user = t("err.conn.awsKeyRequired");
        if (!/^[a-z0-9-]*$/.test(region)) e.awsRegion = t("err.conn.awsRegionInvalid", { value: f.awsRegion.trim() });
        else if (!region && !detectedRegion) e.awsRegion = t("err.conn.awsRegionRequired");
      }
      if (kv) {
        const bad = (v: string) => v && !/^\d+$/.test(v);
        if (!f.cluster && bad(f.database.trim())) e.database = t("err.conn.dbNumberInvalid", { value: f.database.trim() });
        const shown = toReq(f, "").showDatabases?.find(bad);
        if (shown) e.showDatabases = t("err.conn.dbNumberInvalid", { value: shown });
        if (!isInt(f.commandTimeout, 0, MAX_COMMAND_TIMEOUT))
          e.commandTimeout = t("err.conn.commandTimeoutInvalid", { max: MAX_COMMAND_TIMEOUT, value: f.commandTimeout.trim() });
        if (!isInt(f.scanCount, 10, MAX_SCAN_COUNT)) e.scanCount = t("err.conn.scanCountInvalid", { max: MAX_SCAN_COUNT, value: f.scanCount.trim() });
        if ([...f.separator].length > MAX_SEPARATOR_LEN) e.separator = t("err.conn.separatorInvalid", { max: MAX_SEPARATOR_LEN });
        if (f.sentinel) {
          if (!f.master.trim()) e.master = t("editor.sentinelMasterRequired");
          const nodes = sentinelNodes(f);
          const bad = nodes.find((n) => !addrOk(n));
          if (bad) e.sentinelNodes = t("err.conn.sentinelAddrInvalid", { value: bad });
          else if (nodes.length + 1 > MAX_SENTINELS) e.sentinelNodes = t("err.conn.sentinelTooMany", { max: MAX_SENTINELS });
        } else if (f.cluster) {
          const nodes = clusterNodes(f);
          const bad = nodes.find((n) => !addrOk(n));
          if (bad) e.clusterNodes = t("err.conn.clusterAddrInvalid", { value: bad });
          else if (nodes.length + 1 > MAX_SEEDS) e.clusterNodes = t("err.conn.clusterTooMany", { max: MAX_SEEDS });
        }
      }
      Object.assign(e, validateNet(oracle ? { ...f.net, ssl: { ...f.net.ssl, certFile: "", keyFile: "" } } : f.net, t, f.kind));
      if (!isInt(f.keepalive, 0, MAX_KEEPALIVE)) e.keepalive = t("editor.keepaliveInvalid", { max: MAX_KEEPALIVE });
    }
    if (!isInt(f.connectTimeout, 1, MAX_CONNECT_TIMEOUT)) e.connectTimeout = t("editor.timeoutInvalid", { max: MAX_CONNECT_TIMEOUT });
    if (info?.caps.timeZone && !(dameng ? OFFSET_ZONE_RE : TIME_ZONE_RE).test(f.timeZone.trim())) e.timeZone = t(dameng ? "editor.timeZoneOffsetInvalid" : "editor.timeZoneInvalid");
    return e;
  };

  const check = () => {
    const errs = validate();
    setErrors(errs);
    const tabs = Object.keys(errs).map(tabOf);
    if (tabs.length && !tabs.includes(tab)) setTab(tabs[0]);
    return tabs.length === 0;
  };

  const submit = async () => {
    if (busy || !check()) return;
    setBusy("save");
    try {
      const saved = await connApi.save(toReq(f, conn?.id ?? ""));
      toast.success(t(conn ? "editor.saved" : "editor.created"));
      onSaved?.(saved);
      onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const test = async () => {
    if (busy || !check()) return;
    setBusy("test");
    try {
      const r = await connApi.test(toReq(f, conn?.id ?? ""));
      toast.success(
        r.mode
          ? t("editor.testOkMode", { ms: r.elapsedMs, version: r.serverVersion, mode: t(`kv.mode.${r.mode}`) })
          : t("editor.testOk", { ms: r.elapsedMs, version: r.serverVersion }),
      );
      for (const w of r.warnings ?? []) toast.info(tm(w));
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const pickFile = async (create = false) => {
    try {
      const p = await (create ? connApi.createSqliteFile() : connApi.pickSqliteFile());
      if (p) set("file", p);
    } catch (e) {
      toast.error(e);
    }
  };

  const checkClient = async (dir = f.oracleClientDir) => {
    setClient({ state: "checking" });
    try {
      setClient({ state: "ok", ...(await connApi.oracleClient(dir)) });
    } catch (e) {
      setClient({ state: "error", message: errorMessage(e) });
    }
  };

  const pickClient = async () => {
    try {
      const p = await connApi.pickOracleClient();
      if (!p) return;
      set("oracleClientDir", p);
      checkClient(p);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 用选中的别名填写连接描述；怎样校验证书重新按描述里的设置来。 */
  const applyTns = (e: TnsEntry, walletDir: string) => {
    setF((cur) => ({
      ...cur,
      name: cur.name.trim() ? cur.name : e.alias,
      oracleDescriptor: e.descriptor,
      oracleWallet: e.tls && !cur.oracleWallet.trim() ? walletDir : cur.oracleWallet,
      net: { ...cur.net, ssl: { ...cur.net.ssl, mode: "disable" } },
    }));
    setErrors((cur) => ({ ...cur, oracleDescriptor: undefined }));
  };

  const pickTns = async () => {
    try {
      const r = await connApi.pickTnsnames();
      if (!r) return;
      setTns(r);
      if (!r.entries.length) toast.error(t("editor.oracle.tnsEmpty"));
      else if (r.entries.length === 1) applyTns(r.entries[0], r.walletDir);
    } catch (e) {
      toast.error(e);
    }
  };

  const onEnter = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") submit();
  };

  const tabError = (which: EditorTab) => Object.entries(errors).some(([k, v]) => v && tabOf(k) === which);
  const tabLabel = (which: EditorTab, icon: ReactNode, label: string) => (
    <>
      {icon}
      <span>{label}</span>
      {tabError(which) && <span className="size-1.5 rounded-full bg-red-500" />}
    </>
  );
  const netProps = { net: f.net, onChange: setNet, errors, saved: conn?.savedSecrets ?? [], onEnter };

  const shownKinds = searchKinds(kindQuery);
  /** 选中的类型被筛掉时改为第一个匹配项，进入下一步时才写进表单，清空搜索后仍是原来的选择。 */
  const picked = shownKinds.includes(f.kind) ? f.kind : shownKinds[0];
  const goForm = () => {
    if (!picked) return;
    if (picked !== f.kind) setKind(picked);
    setKindQuery("");
    setStep("form");
  };

  if (step === "kind")
    return (
      <Dialog
        open={open}
        onClose={onClose}
        divided
        bodyClassName="px-5 py-4"
        title={t("editor.titlePick")}
        width="max-w-xl"
        footer={
          <>
            <span className="flex-1" />
            <Button onClick={onClose}>{t("common.cancel")}</Button>
            <Button variant="primary" onClick={goForm} disabled={!picked}>
              {t("transfer.next")}
            </Button>
          </>
        }
      >
        <div className="flex flex-col gap-3">
          <span className="text-xs text-muted">{t("editor.pickKind")}</span>
          <Input
            autoFocus
            value={kindQuery}
            placeholder={t("editor.searchKind")}
            onChange={(e) => setKindQuery(e.target.value)}
            onKeyDown={(e) => {
              // 输入法选字时的回车不算。
              if (e.key === "Enter" && !e.nativeEvent.isComposing) goForm();
            }}
            suffix={<Search size={14} className="mr-1.5 text-muted" />}
          />
          {/* 高度按三行留好，筛选时窗口不跳动。 */}
          <div className="min-h-76">
            {shownKinds.length ? (
              <div className="grid grid-cols-4 gap-2.5">
                {shownKinds.map((k) => (
                  <button
                    key={k}
                    type="button"
                    onClick={() => setKind(k)}
                    onDoubleClick={goForm}
                    className={cx(
                      "flex flex-col items-center gap-2 rounded-xl border px-3 py-4 transition-all",
                      picked === k ? "border-accent bg-accent/6 ring-1 ring-accent/25" : "border-line bg-surface hover:bg-subtle/60",
                    )}
                  >
                    <KindIcon kind={k} size={32} />
                    <span className="max-w-full truncate text-sm font-medium">{KIND_LABEL[k]}</span>
                  </button>
                ))}
              </div>
            ) : (
              <Empty icon={<Search size={22} />} title={t("editor.noKindMatch")} />
            )}
          </div>
        </div>
      </Dialog>
    );

  return (
    <Dialog
      open={open}
      onClose={busy ? undefined : onClose}
      divided
      bodyClassName="px-5 py-3.5"
      title={
        <span className="flex items-center gap-2">
          <KindIcon kind={f.kind} />
          <span className="truncate">{t(conn ? "editor.titleEdit" : "editor.titleNew", { kind: KIND_LABEL[f.kind] })}</span>
          {conn?.name && <span className="truncate text-xs font-normal text-muted">· {conn.name}</span>}
        </span>
      }
      width="max-w-xl"
      footer={
        <>
          <Button icon={busy === "test" ? <Loader2 size={14} className="animate-spin" /> : <PlugZap size={14} />} onClick={test} disabled={!!busy}>
            {t(busy === "test" ? "editor.testing" : "editor.test")}
          </Button>
          <span className="flex-1" />
          {!conn && (
            <Button icon={<ArrowLeft size={14} />} onClick={() => setStep("kind")} disabled={!!busy}>
              {t("transfer.back")}
            </Button>
          )}
          <Button onClick={onClose} disabled={!!busy}>
            {t("common.cancel")}
          </Button>
          <Button variant="primary" icon={busy === "save" ? <Loader2 size={14} className="animate-spin" /> : undefined} onClick={submit} disabled={!!busy}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Segmented<EditorTab>
          value={tab}
          onChange={setTab}
          className="flex w-full [&>button]:flex-1 [&>button]:justify-center"
          options={[
            { value: "general" as EditorTab, label: tabLabel("general", <Settings2 size={14} />, t("editor.tab.general")) },
            ...(file
              ? []
              : [
                  { value: "ssh" as EditorTab, label: tabLabel("ssh", <Network size={14} />, "SSH") },
                  { value: "ssl" as EditorTab, label: tabLabel("ssl", <Lock size={14} />, "SSL") },
                ]),
            { value: "advanced" as EditorTab, label: tabLabel("advanced", <SlidersHorizontal size={14} />, t("editor.tab.advanced")) },
          ]}
        />

        {tab === "ssh" ? (
          <SshPanel {...netProps} />
        ) : tab === "ssl" && oracle ? (
          <OracleSslPanel
            {...netProps}
            mode={oracleSslMode(f)}
            fixed={f.oracleTns}
            walletDir={f.oracleWallet}
            certDn={f.oracleCertDn}
            onWalletDir={(v) => set("oracleWallet", v)}
            onCertDn={(v) => set("oracleCertDn", v)}
          />
        ) : tab === "ssl" ? (
          <>
            {mssql && (
              <Section>
                <SwitchRow title={t("editor.mssql.strict")} desc={t("editor.mssql.strictDesc")} checked={f.mssqlStrict} onChange={(v) => set("mssqlStrict", v)} />
              </Section>
            )}
            <SslPanel kind={f.kind} prefer={info?.caps.sslPrefer ?? true} verify={mssql && f.mssqlStrict} {...netProps} />
          </>
        ) : tab === "general" ? (
          <>
            <div className="flex flex-col gap-3 rounded-xl border border-line bg-subtle/30 p-3.5">
              <div className="flex items-start gap-3">
                <Field label={t("editor.name")} className="min-w-0 flex-1">
                  <Input
                    autoFocus={!conn}
                    placeholder={t("editor.namePlaceholder")}
                    value={f.name}
                    onChange={(e) => set("name", e.target.value)}
                    onKeyDown={onEnter}
                  />
                </Field>
                <Field label={t("editor.group")} className="min-w-0 flex-1">
                  <ComboInput
                    options={groups}
                    placeholder={t("editor.groupPlaceholder")}
                    emptyLabel={t("editor.groupPlaceholder")}
                    value={f.group}
                    onChange={(v) => set("group", v)}
                  />
                </Field>
              </div>
              {file ? (
                <Field label={t("editor.file")} error={errors.file}>
                  <div className="flex gap-2">
                    <Input
                      mono
                      className="flex-1"
                      placeholder={t("editor.filePlaceholder")}
                      value={f.file}
                      invalid={!!errors.file}
                      onChange={(e) => set("file", e.target.value)}
                      onKeyDown={onEnter}
                    />
                    <Button type="button" icon={<FolderOpen size={14} />} onClick={() => pickFile()}>
                      {t("editor.browse")}
                    </Button>
                    <Button type="button" icon={<FilePlus size={14} />} onClick={() => pickFile(true)} title={t("editor.createFileHint")}>
                      {t("editor.createFile")}
                    </Button>
                  </div>
                </Field>
              ) : (
                <>
                  {kv && (
                    <Field label={t("editor.deploy")}>
                      <Segmented
                        className="self-start"
                        value={deployOf(f)}
                        options={[
                          { value: "direct", label: t("editor.deployDirect") },
                          { value: "sentinel", label: "Sentinel" },
                          { value: "cluster", label: "Cluster" },
                        ]}
                        onChange={setDeploy}
                      />
                    </Field>
                  )}
                  {search && (
                    <Field label={t("search.editor.address")}>
                      <Segmented
                        className="self-start"
                        value={f.searchUrlMode ? "url" : "host"}
                        options={[
                          { value: "url", label: "URL" },
                          { value: "host", label: t("search.editor.hostPort") },
                        ]}
                        onChange={(v) => setSearchUrlMode(v === "url")}
                      />
                    </Field>
                  )}
                  {oracle && (
                    <Field label={t("editor.oracle.by")}>
                      <Segmented
                        className="self-start"
                        value={f.oracleTns ? "tns" : f.oracleSid ? "sid" : "service"}
                        options={[
                          { value: "service", label: t("editor.oracle.service") },
                          { value: "sid", label: "SID" },
                          { value: "tns", label: t("editor.oracle.descriptor") },
                        ]}
                        onChange={(v) => setF((cur) => ({ ...cur, oracleTns: v === "tns", oracleSid: v === "tns" ? cur.oracleSid : v === "sid" }))}
                      />
                    </Field>
                  )}
                  {oracle && f.oracleTns ? (
                    <>
                      <Field
                        label={t("editor.oracle.descriptor")}
                        error={errors.oracleDescriptor}
                        hint={t("editor.oracle.descriptorHint")}
                        extra={
                          <button type="button" className="text-xs text-accent hover:underline" onClick={pickTns}>
                            {t("editor.oracle.tnsPick")}
                          </button>
                        }
                      >
                        <textarea
                          rows={5}
                          spellCheck={false}
                          value={f.oracleDescriptor}
                          placeholder="(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=localhost)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=ORCLPDB1)))"
                          onChange={(e) => set("oracleDescriptor", e.target.value)}
                          className={cx(
                            "w-full resize-y rounded-lg border bg-surface px-2.5 py-1.5 font-mono text-xs outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15",
                            errors.oracleDescriptor ? "border-red-500" : "border-line",
                          )}
                        />
                      </Field>
                      {tns && tns.entries.length > 0 && (
                        <Field label={t("editor.oracle.tnsAlias")}>
                          <Select
                            value={tns.entries.find((e) => e.descriptor === f.oracleDescriptor)?.alias ?? ""}
                            placeholder={t("editor.oracle.tnsChoose", { n: tns.entries.length })}
                            searchPlaceholder={tns.entries.length > 8 ? t("choice.search") : undefined}
                            options={tns.entries.map((e) => ({ value: e.alias, label: `${e.alias} · ${e.address}${e.service ? `/${e.service}` : ""}` }))}
                            onChange={(v) => {
                              const e = tns.entries.find((x) => x.alias === v);
                              if (e) applyTns(e, tns.walletDir);
                            }}
                          />
                        </Field>
                      )}
                    </>
                  ) : search && f.searchUrlMode ? (
                    <Field label="URL" error={errors.searchUrl} hint={t("search.editor.urlHint")}>
                      <Input
                        mono
                        placeholder="http://localhost:9200"
                        value={f.searchUrl}
                        invalid={!!errors.searchUrl}
                        onChange={(e) => setSearchUrl(e.target.value)}
                        onKeyDown={onEnter}
                      />
                    </Field>
                  ) : (
                    <div className="flex items-start gap-3">
                      <Field
                        label={t(f.sentinel ? "editor.sentinelHost" : f.cluster ? "editor.clusterHost" : "editor.host")}
                        error={errors.host}
                        className="min-w-0 flex-1"
                      >
                        <Input
                          mono
                          value={f.host}
                          invalid={!!errors.host}
                          onChange={(e) => set("host", e.target.value)}
                          onKeyDown={onEnter}
                        />
                      </Field>
                      <Field label={t("editor.port")} error={errors.port} className="w-28">
                        <Input
                          mono
                          placeholder={mssql && mssqlInstance(f) ? t("editor.mssql.portAuto") : String(f.sentinel ? SENTINEL_PORT : portFor(f.kind, f.net.ssl.mode))}
                          value={f.port}
                          invalid={!!errors.port}
                          onChange={(e) => set("port", e.target.value)}
                          onKeyDown={onEnter}
                        />
                      </Field>
                    </div>
                  )}
                  {f.kind === "clickhouse" && (
                    <Field label={t("search.editor.path")} error={errors.searchPath} hint={t("editor.clickhouse.pathHint")}>
                      <Input
                        mono
                        placeholder="/"
                        value={f.searchPath}
                        invalid={!!errors.searchPath}
                        onChange={(e) => set("searchPath", e.target.value)}
                        onKeyDown={onEnter}
                      />
                    </Field>
                  )}
                  {mssql && (
                    <>
                      <Field label={t("editor.mssql.instance")} hint={t("editor.mssql.instanceHint")}>
                        <Input
                          mono
                          placeholder={t("editor.mssql.instancePlaceholder")}
                          value={f.mssqlInstance}
                          onChange={(e) => {
                            const v = e.target.value;
                            // 填了实例名时端口由 SQL Server Browser 查询，去掉默认的端口。
                            setF((cur) => ({ ...cur, mssqlInstance: v, port: v.trim() && !cur.mssqlInstance.trim() && cur.port.trim() === String(DEFAULT_PORT.mssql) ? "" : cur.port }));
                          }}
                          onKeyDown={onEnter}
                        />
                      </Field>
                      <Field label={t("editor.mssql.auth")} hint={t(`editor.mssql.auth.${f.mssqlAuth}Desc`)}>
                        <Select<MssqlAuth>
                          value={f.mssqlAuth}
                          options={(["sql", "windows", "entraInteractive", "entraPrincipal"] as const).map((v) => ({ value: v, label: t(`editor.mssql.auth.${v}`) }))}
                          onChange={(v) => {
                            // 默认的 sa 只用于 SQL Server 身份验证。
                            setF((cur) => ({
                              ...cur,
                              mssqlAuth: v,
                              user: v === "sql" ? cur.user || DEFAULT_USER.mssql : cur.mssqlAuth === "sql" && cur.user === DEFAULT_USER.mssql ? "" : cur.user,
                            }));
                            setErrors((cur) => ({ ...cur, user: undefined, mssqlTenant: undefined }));
                          }}
                        />
                      </Field>
                      {(principal || f.mssqlAuth === "entraInteractive") && (
                        <div className="flex items-start gap-3">
                          <Field
                            label={t("editor.mssql.tenant")}
                            error={errors.mssqlTenant}
                            hint={principal ? t("editor.mssql.tenantHint") : t("editor.mssql.tenantOptional")}
                            className="min-w-0 flex-1"
                          >
                            <Input mono value={f.mssqlTenant} invalid={!!errors.mssqlTenant} onChange={(e) => set("mssqlTenant", e.target.value)} onKeyDown={onEnter} />
                          </Field>
                          {!principal && (
                            <Field label={t("editor.mssql.clientId")} hint={t("editor.mssql.clientIdHint")} className="min-w-0 flex-1">
                              <Input mono value={f.mssqlClientId} onChange={(e) => set("mssqlClientId", e.target.value)} onKeyDown={onEnter} />
                            </Field>
                          )}
                        </div>
                      )}
                      {noUser && (
                        <Field label={t("editor.mssql.spn")} hint={t("editor.mssql.spnHint")}>
                          <Input mono placeholder="MSSQLSvc/db.example.com:1433" value={f.mssqlSpn} onChange={(e) => set("mssqlSpn", e.target.value)} onKeyDown={onEnter} />
                        </Field>
                      )}
                    </>
                  )}
                  {oracle && !f.oracleTns && (
                    <Field
                      label={t(f.oracleSid ? "editor.oracle.sid" : "editor.oracle.service")}
                      error={errors.oracleService}
                      hint={t(f.oracleSid ? "editor.oracle.sidHint" : "editor.oracle.serviceHint")}
                    >
                      <Input
                        mono
                        placeholder={f.oracleSid ? "ORCL" : "ORCLPDB1"}
                        value={f.oracleService}
                        invalid={!!errors.oracleService}
                        onChange={(e) => set("oracleService", e.target.value)}
                        onKeyDown={onEnter}
                      />
                    </Field>
                  )}
                  {f.sentinel && (
                    <>
                      <Field label={t("editor.sentinelNodes")} error={errors.sentinelNodes} hint={t("editor.sentinelNodesHint")}>
                        <textarea
                          rows={2}
                          spellCheck={false}
                          value={f.sentinelNodes}
                          placeholder="10.0.0.2:26379"
                          onChange={(e) => set("sentinelNodes", e.target.value)}
                          className={cx(
                            "w-full resize-none rounded-lg border bg-surface px-2.5 py-1.5 font-mono text-sm outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15",
                            errors.sentinelNodes ? "border-red-500" : "border-line",
                          )}
                        />
                      </Field>
                      <Field label={t("editor.sentinelMaster")} error={errors.master}>
                        <Input mono placeholder="mymaster" value={f.master} invalid={!!errors.master} onChange={(e) => set("master", e.target.value)} onKeyDown={onEnter} />
                      </Field>
                      <div className="flex items-start gap-3">
                        <Field label={t("editor.sentinelUser")} className="min-w-0 flex-1">
                          <Input mono placeholder={t("editor.userOptional")} value={f.sentinelUser} onChange={(e) => set("sentinelUser", e.target.value)} onKeyDown={onEnter} />
                        </Field>
                        <SecretInput
                          label={t("editor.sentinelPassword")}
                          value={f.sentinelPassword}
                          saved={!!conn?.savedSecrets.includes("sentinel.password")}
                          onChange={(v) => set("sentinelPassword", v)}
                          onEnter={onEnter}
                        />
                      </div>
                    </>
                  )}
                  {search && (
                    <>
                      {!f.searchUrlMode && (
                        <div className="flex items-start gap-3">
                          <Field label={t("search.editor.protocol")} hint={t(https ? "search.editor.httpsHint" : "search.editor.httpHint")}>
                            <Segmented
                              className="self-start"
                              value={https ? "https" : "http"}
                              options={[
                                { value: "http", label: "HTTP" },
                                { value: "https", label: "HTTPS" },
                              ]}
                              onChange={(v) => setHttps(v === "https")}
                            />
                          </Field>
                          <Field label={t("search.editor.path")} error={errors.searchPath} hint={t("search.editor.pathHint")} className="min-w-0 flex-1">
                            <Input
                              mono
                              placeholder="/"
                              value={f.searchPath}
                              invalid={!!errors.searchPath}
                              onChange={(e) => set("searchPath", e.target.value)}
                              onKeyDown={onEnter}
                            />
                          </Field>
                        </div>
                      )}
                      <Field label={t("search.editor.auth")}>
                        <Select<SearchAuth>
                          value={f.searchAuth}
                          onChange={setSearchAuth}
                          options={(["none", "basic", ...(f.kind === "elasticsearch" ? ["apiKey" as const] : []), "bearer", "aws"] as SearchAuth[]).map((a) => ({
                            value: a,
                            label: t(`search.auth.${a}`),
                          }))}
                        />
                      </Field>
                      {aws && (
                        <Field label={t("search.aws.region")} error={errors.awsRegion} hint={t("search.aws.regionHint")}>
                          <Input
                            mono
                            placeholder={detectedRegion || "us-east-1"}
                            value={f.awsRegion}
                            invalid={!!errors.awsRegion}
                            onChange={(e) => set("awsRegion", e.target.value)}
                            onKeyDown={onEnter}
                          />
                        </Field>
                      )}
                    </>
                  )}
                  {f.cluster && (
                    <Field label={t("editor.clusterNodes")} error={errors.clusterNodes} hint={t("editor.clusterNodesHint")}>
                      <textarea
                        rows={2}
                        spellCheck={false}
                        value={f.clusterNodes}
                        placeholder="10.0.0.2:6379"
                        onChange={(e) => set("clusterNodes", e.target.value)}
                        className={cx(
                          "w-full resize-none rounded-lg border bg-surface px-2.5 py-1.5 font-mono text-sm outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15",
                          errors.clusterNodes ? "border-red-500" : "border-line",
                        )}
                      />
                    </Field>
                  )}
                  {!(search && f.searchAuth === "none") && !noUser && (
                    <>
                      <div className="flex items-start gap-3">
                        {!(search && f.searchAuth !== "basic" && !aws) && (
                          <Field label={aws ? "Access Key ID" : t(principal ? "editor.mssql.appId" : "editor.user")} error={errors.user} hint={f.kind === "clickhouse" ? t("editor.clickhouse.userHint") : undefined} className="min-w-0 flex-1">
                            <Input
                              mono
                              placeholder={f.kind === "clickhouse" ? "default" : info?.caps.optionalUser && !(mssql && !noPassword) ? t("editor.userOptional") : undefined}
                              value={f.user}
                              invalid={!!errors.user}
                              onChange={(e) => set("user", e.target.value)}
                              onKeyDown={onEnter}
                            />
                          </Field>
                        )}
                        {!noPassword && <Field
                          label={
                            search && f.searchAuth === "apiKey"
                              ? "API Key"
                              : search && f.searchAuth === "bearer"
                                ? t("search.auth.token")
                                : aws
                                  ? "Secret Access Key"
                                  : t(principal ? "editor.mssql.appSecret" : "conn.password")
                          }
                          className="min-w-0 flex-1"
                          hint={
                            conn?.hasPassword && f.savePassword && !f.clearPassword
                              ? t("editor.passwordKeep")
                              : search && f.searchAuth === "apiKey"
                                ? t("search.editor.apiKeyHint")
                                : undefined
                          }
                        >
                          <PasswordInput
                            value={f.password}
                            disabled={f.clearPassword}
                            placeholder={!f.savePassword ? t("editor.passwordTestOnly") : conn?.hasPassword ? "••••••" : ""}
                            onChange={(e) => set("password", e.target.value)}
                            onKeyDown={onEnter}
                          />
                        </Field>}
                      </div>
                      {aws && (
                        <>
                          <SwitchRow
                            title={t("search.aws.temporary")}
                            desc={t("search.aws.temporaryDesc")}
                            checked={f.awsTemporary}
                            onChange={(v) => set("awsTemporary", v)}
                          />
                          {f.awsTemporary && (
                            <SecretInput
                              label="Session Token"
                              value={f.awsSessionToken}
                              saved={!!conn?.savedSecrets.includes("aws.sessionToken")}
                              onChange={(v) => set("awsSessionToken", v)}
                              onEnter={onEnter}
                            />
                          )}
                        </>
                      )}
                      {!noPassword && (
                        <SwitchRow
                          title={t("editor.savePassword")}
                          desc={t(f.savePassword ? "editor.savePasswordDesc" : "editor.askPasswordDesc")}
                          checked={f.savePassword}
                          onChange={(v) => set("savePassword", v)}
                        />
                      )}
                      {!noPassword && conn?.hasPassword && f.savePassword && (
                        <SwitchRow title={t("editor.clearPassword")} checked={f.clearPassword} onChange={(v) => set("clearPassword", v)} />
                      )}
                    </>
                  )}
                  {oracle && (
                    <>
                      <Field label={t("editor.oracle.role")}>
                        <Segmented<OracleRole>
                          className="self-start"
                          value={f.oracleRole}
                          options={[
                            { value: "default", label: t("editor.oracle.roleDefault") },
                            { value: "sysdba", label: "SYSDBA" },
                            { value: "sysoper", label: "SYSOPER" },
                          ]}
                          onChange={(v) => set("oracleRole", v)}
                        />
                      </Field>
                      <Field label={t("editor.oracle.clientDir")} hint={t("editor.oracle.clientDirHint")}>
                        <div className="flex gap-2">
                          <Input
                            mono
                            className="min-w-0 flex-1"
                            placeholder={t("editor.oracle.clientDirPlaceholder")}
                            value={f.oracleClientDir}
                            onChange={(e) => {
                              set("oracleClientDir", e.target.value);
                              setClient(null);
                            }}
                            onKeyDown={onEnter}
                          />
                          <Button type="button" icon={<FolderOpen size={14} />} onClick={pickClient}>
                            {t("editor.browse")}
                          </Button>
                          <Button type="button" disabled={client?.state === "checking"} onClick={() => checkClient()}>
                            {t(client?.state === "checking" ? "editor.oracle.checking" : "editor.oracle.check")}
                          </Button>
                        </div>
                      </Field>
                      <div className="-mt-1.5 flex flex-col gap-1 text-xs">
                        {isLinux && <span className="text-muted">{t("editor.oracle.clientDirLinux")}</span>}
                        {client?.state === "ok" && (
                          <span className={client.restart ? "text-amber-600 dark:text-amber-400" : "text-emerald-600 dark:text-emerald-400"}>
                            {t(client.restart ? "editor.oracle.clientRestart" : "editor.oracle.clientOk", { version: client.version })}
                          </span>
                        )}
                        {client?.state === "error" && <span className="whitespace-pre-wrap break-words text-red-600 dark:text-red-400">{client.message}</span>}
                        <button
                          type="button"
                          className="self-start text-accent hover:underline"
                          onClick={() => settingsApi.openUrl(ORACLE_CLIENT_URL).catch(toast.error)}
                        >
                          {t("editor.oracle.download")}
                        </button>
                      </div>
                    </>
                  )}
                  {search || oracle ? null : kv && f.cluster ? null : kv ? (
                    <Field label={t("editor.dbNumber")} error={errors.database} hint={t("editor.dbNumberHint")}>
                      <Input
                        mono
                        className="w-28"
                        placeholder="0"
                        value={f.database}
                        invalid={!!errors.database}
                        onChange={(e) => set("database", e.target.value)}
                        onKeyDown={onEnter}
                      />
                    </Field>
                  ) : (
                    <Field
                      label={t(asSchema ? "editor.defaultSchema" : "editor.database")}
                      hint={t(asSchema ? "editor.defaultSchemaHint" : f.kind === "postgres" ? "editor.databaseHintPg" : mssql ? "editor.databaseHintMssql" : "editor.databaseHint")}
                    >
                      <Input mono placeholder={f.kind === "postgres" ? "postgres" : ""} value={f.database} onChange={(e) => set("database", e.target.value)} onKeyDown={onEnter} />
                    </Field>
                  )}
                  {mssql && (
                    <SwitchRow title={t("editor.mssql.readIntent")} desc={t("editor.mssql.readIntentDesc")} checked={f.mssqlReadIntent} onChange={(v) => set("mssqlReadIntent", v)} />
                  )}
                </>
              )}
            </div>

            <div className="flex flex-col gap-3 rounded-xl border border-line bg-subtle/30 p-3.5">
              <div className="flex items-center justify-between gap-3">
                <span className="text-xs font-medium text-muted">{t("editor.color")}</span>
                <div className="flex items-center gap-2 py-0.5">
                  <button
                    type="button"
                    title={t("editor.colorNone")}
                    onClick={() => set("color", "")}
                    className={cx(
                      "flex size-5 items-center justify-center rounded-full border border-dashed border-muted/60 transition-transform hover:scale-110",
                      !f.color && "ring-2 ring-accent ring-offset-2 ring-offset-surface",
                    )}
                  />
                  {(Object.keys(CONN_COLORS) as ConnColor[]).map((c) => {
                    const active = f.color === c;
                    return (
                      <button
                        key={c}
                        type="button"
                        onClick={() => set("color", c)}
                        className={cx(
                          "flex size-5 items-center justify-center rounded-full text-white transition-transform hover:scale-110",
                          CONN_COLORS[c],
                          active && "ring-2 ring-accent ring-offset-2 ring-offset-surface",
                        )}
                      >
                        {active && <Check size={11} strokeWidth={3} />}
                      </button>
                    );
                  })}
                </div>
              </div>
              <SwitchRow title={t("editor.production")} desc={t("editor.productionDesc")} checked={f.production} onChange={(v) => set("production", v)} />
              <SwitchRow title={t("editor.readOnly")} desc={t("editor.readOnlyDesc")} checked={f.readOnly} onChange={(v) => set("readOnly", v)} />
              <Field label={t("editor.note")}>
                <textarea
                  rows={2}
                  spellCheck={false}
                  value={f.note}
                  onChange={(e) => set("note", e.target.value)}
                  className="w-full resize-none rounded-lg border border-line bg-surface px-2.5 py-1.5 text-sm outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15"
                />
              </Field>
            </div>
          </>
        ) : (
          <div className="flex flex-col gap-3.5 rounded-xl border border-line bg-subtle/30 p-3.5">
            <div className="flex items-start gap-3">
              <Field label={t("editor.connectTimeout")} error={errors.connectTimeout} hint={t("editor.connectTimeoutHint")} className="min-w-0 flex-1">
                <Input
                  mono
                  className="w-28"
                  value={f.connectTimeout}
                  invalid={!!errors.connectTimeout}
                  onChange={(e) => set("connectTimeout", e.target.value)}
                  onKeyDown={onEnter}
                />
              </Field>
              {!file && (
                <Field label={t("editor.keepalive")} error={errors.keepalive} hint={t("editor.keepaliveHint")} className="min-w-0 flex-1">
                  <Input
                    mono
                    className="w-28"
                    value={f.keepalive}
                    invalid={!!errors.keepalive}
                    onChange={(e) => set("keepalive", e.target.value)}
                    onKeyDown={onEnter}
                  />
                </Field>
              )}
            </div>
            {kv && (
              <>
                <div className="flex items-start gap-3">
                  <Field label={t("editor.commandTimeout")} error={errors.commandTimeout} hint={t("editor.commandTimeoutHint")} className="min-w-0 flex-1">
                    <Input
                      mono
                      className="w-28"
                      value={f.commandTimeout}
                      invalid={!!errors.commandTimeout}
                      onChange={(e) => set("commandTimeout", e.target.value)}
                      onKeyDown={onEnter}
                    />
                  </Field>
                  <Field label={t("editor.scanCount")} error={errors.scanCount} hint={t("editor.scanCountHint")} className="min-w-0 flex-1">
                    <Input
                      mono
                      className="w-28"
                      value={f.scanCount}
                      invalid={!!errors.scanCount}
                      onChange={(e) => set("scanCount", e.target.value)}
                      onKeyDown={onEnter}
                    />
                  </Field>
                </div>
                <Field label={t("editor.separator")} error={errors.separator} hint={t("editor.separatorHint")}>
                  <Input
                    mono
                    className="w-28"
                    value={f.separator}
                    invalid={!!errors.separator}
                    onChange={(e) => set("separator", e.target.value)}
                    onKeyDown={onEnter}
                  />
                </Field>
              </>
            )}
            {(charsets.length > 0 || info?.caps.timeZone) && (
              <div className="flex items-start gap-3">
                {charsets.length > 0 && (
                  <Field label={t("editor.charset")} hint={t("editor.charsetHint")} className="min-w-0 flex-1">
                    <Select
                      value={f.charset}
                      onChange={(v) => set("charset", v)}
                      options={[{ value: "", label: t("editor.charsetDefault", { charset: charsets[0] }) }, ...charsets.map((c) => ({ value: c, label: c }))]}
                    />
                  </Field>
                )}
                {info?.caps.timeZone && (
                  <Field label={t("editor.timeZone")} error={errors.timeZone} hint={t("editor.timeZoneHint")} className="min-w-0 flex-1">
                    <Input
                      mono
                      placeholder={t(dameng ? "editor.timeZoneOffsetPlaceholder" : "editor.timeZonePlaceholder")}
                      value={f.timeZone}
                      invalid={!!errors.timeZone}
                      onChange={(e) => set("timeZone", e.target.value)}
                      onKeyDown={onEnter}
                    />
                  </Field>
                )}
              </div>
            )}
            {sql && (
              <Field label={t("editor.initSql")} hint={t("editor.initSqlHint")}>
                <textarea
                  rows={3}
                  spellCheck={false}
                  value={f.initSql}
                  onChange={(e) => set("initSql", e.target.value)}
                  className="w-full resize-none rounded-lg border border-line bg-surface px-2.5 py-1.5 font-mono text-[13px] outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15"
                />
              </Field>
            )}
            {!file && !search && (
              <Field
                label={t(asSchema ? "editor.showSchemas" : "editor.showDatabases")}
                error={errors.showDatabases}
                hint={t(kv ? "editor.showDatabasesHintKv" : asSchema ? "editor.showSchemasHint" : "editor.showDatabasesHint")}
              >
                <textarea
                  rows={4}
                  spellCheck={false}
                  value={f.showDatabases}
                  onChange={(e) => set("showDatabases", e.target.value)}
                  className={cx(
                    "w-full resize-none rounded-lg border bg-surface px-2.5 py-1.5 font-mono text-[13px] outline-none transition-colors focus:border-accent focus:ring-3 focus:ring-accent/15",
                    errors.showDatabases ? "border-red-500" : "border-line",
                  )}
                />
              </Field>
            )}
            {!file && <ProxyFields {...netProps} />}
          </div>
        )}
      </div>
    </Dialog>
  );
}
