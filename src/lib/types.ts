/** 与后端 src-tauri/src 中的结构一一对应。 */

/** 后端返回的国际化消息，见 src-tauri/src/i18n.rs。 */
export interface I18nMsg {
  i18n: string;
  params?: Record<string, string | I18nMsg>;
}

export type ThemeMode = "system" | "light" | "dark";
export type DbKind = "mysql" | "postgres" | "sqlite" | "oracle" | "dameng" | "mssql" | "clickhouse" | "redis" | "elasticsearch" | "opensearch";

/** 数据模型：关系型数据库、键值数据库（Redis）或搜索引擎（Elasticsearch、OpenSearch）。 */
export type DataModel = "sql" | "keyValue" | "search";

/** 本机安装的字体（src-tauri/src/service/fonts.rs）。 */
export interface FontFamily {
  /** 保存到设置里的族名，一般是英文名。 */
  name: string;
  /** 简体中文族名，和 name 相同时没有。 */
  zhCn?: string;
  /** 繁体中文族名，和 name 相同时没有。 */
  zhTw?: string;
  monospace: boolean;
}

export interface EditorSettings {
  fontFamily: string;
  fontSize: number;
  /** 启动时恢复上次打开的标签和查询内容。 */
  restoreTabs: boolean;
  /** 实时语法检查：关闭、只检查语法、同时检查表和列。 */
  lint: LintMode;
}

export type LintMode = "off" | "syntax" | "full";

/** 实时语法检查的一条结果（src-tauri/src/core/sql/lint），位置是 UTF-16 偏移。 */
export interface LintDiagnostic {
  from: number;
  to: number;
  severity: "error" | "warning";
  message: I18nMsg;
  /** 解析器给出的原文，不翻译。 */
  cause?: string;
}

export interface LintReq {
  kind: DbKind;
  sql: string;
  connId?: string;
  database: string;
  mode: "syntax" | "full";
  /** 已加载的列：表名 → 列名，表都在 columnsSchema 里。 */
  columns: Record<string, string[]>;
  columnsSchema: string;
  /** 其他库或模式里已加载的列：[库或模式, 表名, 列名]。 */
  otherColumns: [string, string, string[]][];
  /** 执行过改变表查找范围的语句，不检查不带前缀的表是否存在。 */
  loose: boolean;
}

export interface DataSettings {
  pageSize: number;
  maxRows: number;
  nullText: string;
}

export interface Settings {
  theme: ThemeMode;
  language: "system" | "zh-CN" | "zh-TW" | "en";
  systemLanguage: "zh-CN" | "zh-TW" | "en";
  editor: EditorSettings;
  data: DataSettings;
  /** 改过的快捷键：命令 ID → 按键，空数组表示不绑定。见 lib/keys.ts。 */
  keymap: Record<string, string[]>;
  proxy: ProxySettings;
  version: string;
}

/** 设置里的默认代理，kind 为 none 时没有默认代理。 */
export interface ProxySettings {
  kind: ProxyKind;
  host: string;
  port: number;
  /** 为空表示不认证。 */
  user: string;
  hasPassword: boolean;
}

/** 保存或测试默认代理：密码留空表示使用已保存的，clearPassword 时删除已保存的密码。 */
export interface ProxyInput {
  kind: ProxyKind;
  host: string;
  port: number;
  user: string;
  password: string;
  clearPassword: boolean;
}

export interface SettingsInput {
  theme: ThemeMode;
  language: Settings["language"];
  editor?: EditorSettings;
  data?: DataSettings;
  keymap?: Record<string, string[]>;
}

/** 驱动的能力，见 core/db/mod.rs。 */
export interface Capabilities {
  model: DataModel;
  /** 用户名可以不填。 */
  optionalUser: boolean;
  /** SSL 有 prefer 模式（服务器支持时才加密）。 */
  sslPrefer: boolean;
  /** 数据库下面还有模式一层。 */
  schemas: boolean;
  /** 一条连接只能访问一个数据库。 */
  databasePerSession: boolean;
  databases: boolean;
  /** 数据库这一层是模式（Oracle、达梦）：界面上称为模式，不能新建和删除。 */
  databasesAreSchemas: boolean;
  /** 有表设计器。 */
  tableDesign: boolean;
  /** 可以参与数据传输、数据同步和结构同步。 */
  transfer: boolean;
  cancel: boolean;
  /** 有 TRUNCATE TABLE。 */
  truncate: boolean;
  /** 表维护：分析、检查、优化、修复。 */
  maintenance: boolean;
  /** 表和列可以有注释。 */
  comments: boolean;
  /** 列和表可以指定字符集。 */
  charset: boolean;
  /** 表选项：存储引擎、自增起始值。 */
  tableOptions: boolean;
  /** 修改表时可以调整已有列的顺序。 */
  columnOrder: boolean;
  /** 列可以设置 ON UPDATE。 */
  onUpdate: boolean;
  /** 有函数、存储过程。 */
  routines: boolean;
  /** 可以编辑和执行函数、存储过程。 */
  routineEdit: boolean;
  /** 有程序包，可以编辑、执行包里的过程和函数。 */
  packages: boolean;
  /** 自定义类型列在对象里，可以编辑。 */
  types: boolean;
  /** 有同义词。 */
  synonyms: boolean;
  /** 触发器可以新建、修改、启用和停用。 */
  triggerEdit: boolean;
  /** 序列可以新建和修改。 */
  sequenceEdit: boolean;
  /** 有服务器监控页。 */
  monitor: boolean;
  /** 可以编辑定时执行的事件。 */
  events: boolean;
  /** 视图选项：ALGORITHM、DEFINER、SQL SECURITY。 */
  viewOptions: boolean;
  /** 视图可以加 WITH CHECK OPTION。 */
  checkOption: boolean;
  /** 能查看进程列表、结束进程。 */
  processes: boolean;
  /** 能查看服务器状态。 */
  serverStatus: boolean;
  /** 变量和状态分会话和全局两种范围。 */
  variableScope: boolean;
  /** 能在服务器监控页修改变量（Redis 的 CONFIG SET）。 */
  variableEdit: boolean;
  /** 有慢查询日志可以查看和清空。 */
  slowlog: boolean;
  /** 连接时可以设置会话的时区。 */
  timeZone: boolean;
  /** 能管理用户、角色和权限。 */
  users: boolean;
  /** 有定时作业（Oracle 的 DBMS_SCHEDULER）。 */
  jobs: boolean;
  /** 一个实例里可以有多个可插拔数据库，各用自己的服务名连接（Oracle 的 PDB）。 */
  containers: boolean;
  /** 一次请求能不能发送多条语句：sequential 依次执行到出错为止，atomic 整批在一个隐式事务里。 */
  batch: "none" | "sequential" | "atomic";
  /** 有事务，可以手动提交。 */
  transactions: boolean;
  /** 修改数据是在后台进行的变更，主键不保证唯一（ClickHouse）：表数据默认只读，打开编辑后才能改。 */
  mutations: boolean;
  /** 导入导出由服务器转换格式，可以用 Parquet（ClickHouse）。 */
  serverFormats: boolean;
  /** 系统自带的数据库，列表里排在最后并标为系统。 */
  systemDatabases: string[];
}

/** 一种数据库的能力和连接可选的字符集（不支持选择时为空）。 */
export interface KindInfo {
  kind: DbKind;
  caps: Capabilities;
  charsets: string[];
}

export interface Connection {
  id: string;
  name: string;
  kind: DbKind;
  group?: string;
  color?: string;
  note?: string;
  host?: string;
  /** 0 表示默认端口。 */
  port: number;
  user?: string;
  /** 只在保存请求里出现。 */
  password?: string;
  savePassword: boolean;
  database?: string;
  showDatabases?: string[];
  /** 对象树里数据库的分组，按显示顺序；编辑连接时不修改。 */
  dbGroups?: DbGroup[];
  file?: string;
  connectTimeout: number;
  /** 生产环境：红色标出，执行写入语句和提交修改前确认。 */
  production?: boolean;
  /** 只读：拒绝执行查询以外的语句，表格不能编辑。 */
  readOnly?: boolean;
  /** 连接字符集，为空时用默认值。 */
  charset?: string;
  /** 会话时区，为空时用服务器的设置。 */
  timeZone?: string;
  /** 保活间隔（秒），0 或不出现表示不保活。 */
  keepalive?: number;
  /** 每个会话建立后执行的语句。 */
  initSql?: string;
  /** 经过的 SSH 隧道（设置里的 SSH 配置 ID），不出现表示不用 SSH 隧道。 */
  sshId?: string;
  ssl?: SslConfig;
  /** 不出现表示不用代理。 */
  proxyMode?: ProxyMode;
  /** 自定义的代理，只在 proxyMode 为 custom 时有内容。 */
  proxy?: ProxyConfig;
  /** Redis 的选项，都是默认值时不出现。 */
  kv?: KvConfig;
  /** 搜索引擎的选项，都是默认值时不出现。 */
  search?: SearchConfig;
  /** Oracle 的选项，都是默认值时不出现。 */
  oracle?: OracleConfig;
  /** SQL Server 的选项，都是默认值时不出现。 */
  mssql?: MssqlConfig;
  /** ClickHouse 的选项，都是默认值时不出现。 */
  clickhouse?: ClickhouseConfig;
  createdAt?: string;
}

/** ClickHouse 连接的选项。HTTP 还是 HTTPS 由 SSL 决定。 */
export interface ClickhouseConfig {
  /** 经反向代理访问时的路径前缀，如 /ch。 */
  path?: string;
}

/** 怎么登录 SQL Server：登录名和密码、当前 Windows 账户、在浏览器里登录 Entra ID、Entra ID 的服务主体。 */
export type MssqlAuth = "sql" | "windows" | "entraInteractive" | "entraPrincipal";

/** SQL Server 连接的选项。 */
export interface MssqlConfig {
  /** 实例名；没有填端口时向 SQL Server Browser 查询它的端口。 */
  instance?: string;
  /** TDS 8.0：先建立 TLS 再通信，一定校验证书。 */
  strict?: boolean;
  auth: MssqlAuth;
  /** Entra ID 的租户（ID 或域名）。 */
  tenant?: string;
  /** 浏览器登录 Entra ID 用的应用（客户端）ID，为空时用默认的公共应用。 */
  clientId?: string;
  /** Windows 身份验证用的服务主体名称，为空时按主机和端口拼出。 */
  spn?: string;
  /** 只读意图：连到可用性组时转到只读副本。 */
  readIntent?: boolean;
}

/** 以什么身份登录 Oracle。 */
export type OracleRole = "default" | "sysdba" | "sysoper";

/** Oracle 连接的选项。 */
export interface OracleConfig {
  /** 服务名；sid 为 true 时是 SID。 */
  service: string;
  sid: boolean;
  role: OracleRole;
  /** Oracle Instant Client 所在目录，为空时由系统查找。 */
  clientDir: string;
  /** 连接描述（TNS）；不为空时按它连接，主机、端口和服务名由后端从里面取出。 */
  descriptor?: string;
  /** 钱包所在的目录，密码在 ssl.password。 */
  walletDir?: string;
  /** 服务器证书的 DN，为空时核对主机名。 */
  certDn?: string;
}

/** tnsnames.ora 里的一个别名。 */
export interface TnsEntry {
  alias: string;
  descriptor: string;
  address: string;
  service: string;
  tls: boolean;
}

export interface TnsNames {
  path: string;
  /** 同一个目录里有钱包时是这个目录，否则为空。 */
  walletDir: string;
  entries: TnsEntry[];
}

/** 搜索引擎的认证方式；API Key、Bearer 令牌和 IAM 的 Secret Access Key 填在 password 里。 */
export type SearchAuth = "none" | "basic" | "apiKey" | "bearer" | "aws";

/** Amazon OpenSearch Service 的 IAM 认证（SigV4 签名）：Access Key ID 填在 user，Secret Access Key 填在 password。 */
export interface AwsConfig {
  /** 为空时从终端节点地址识别。 */
  region?: string;
  /** 填写临时凭证的会话令牌。 */
  temporary?: boolean;
  /** 只在保存请求里出现。 */
  sessionToken?: string;
}

/** 搜索引擎连接的选项。HTTP 还是 HTTPS 由 SSL 决定。 */
export interface SearchConfig {
  auth: SearchAuth;
  /** 只在认证方式是 aws 时出现。 */
  aws?: AwsConfig;
  /** 经反向代理访问时的路径前缀，如 /es。 */
  path?: string;
  /** 编辑窗口里按主机和端口分开填写（默认按完整地址），只影响界面。 */
  hostPort?: boolean;
}

/** 对象树里的一个数据库分组，一个数据库只属于一个分组。 */
export interface DbGroup {
  name: string;
  databases?: string[];
}

export interface KvConfig {
  /** 对象树、键查看的命令超时（秒），0 不限制。 */
  commandTimeout: number;
  /** 键名分组的分隔符，为空时不分组。 */
  separator: string;
  /** 每次 SCAN 的 COUNT。 */
  scanCount: number;
  sentinel?: SentinelConfig;
  cluster?: ClusterConfig;
}

/** 按 Cluster 连接：主机和端口是第一个种子节点，其他节点从槽位表里发现。 */
export interface ClusterConfig {
  enabled: boolean;
  /** 其他种子节点的地址（host:port）。 */
  nodes?: string[];
}

/** 经 Sentinel 连接：主机和端口是第一个 Sentinel。密码只在保存请求里出现。 */
export interface SentinelConfig {
  /** 主节点名称，为空时直接连接主机。 */
  master: string;
  /** 其他 Sentinel 的地址（host:port）。 */
  nodes?: string[];
  user?: string;
  password?: string;
}

export const DEFAULT_KV_CONFIG: KvConfig = { commandTimeout: 30, separator: ":", scanCount: 500 };
export const SENTINEL_PORT = 26379;

export type SshAuth = "password" | "key" | "agent";

/** SSH 主机：隧道主机或跳板机。密码只在保存请求里出现。 */
export interface SshHost {
  /** 跳板机的 ID，按它保存密码；隧道主机没有。 */
  id?: string;
  host: string;
  /** 0 表示 22。 */
  port: number;
  user: string;
  auth: SshAuth;
  /** 私钥认证时用的密钥（密钥管理里的 ID）。 */
  keyId?: string;
  password?: string;
}

/** 设置里保存的 SSH 隧道，连接按 ID 选择，多个连接可以共用一个。 */
export interface SshProfile {
  /** 新建时为空。 */
  id: string;
  /** 保存时为空会填成 用户@主机。 */
  name: string;
  server: SshHost;
  /** 依次经过的跳板机，最后一台连接隧道主机。 */
  jumps?: SshHost[];
  createdAt?: string;
}

export interface SshView extends SshProfile {
  /** 已保存的密码种类：ssh.password、jump.<id>.password。 */
  savedSecrets: string[];
}

/** 密钥管理里的私钥，私钥内容和密码只保存在后端。 */
export interface SshKey {
  id: string;
  name: string;
  /** 如 ssh-ed25519、ssh-rsa、ecdsa-sha2-nistp256。 */
  algorithm: string;
  /** RSA 密钥的位数。 */
  bits?: number;
  /** SHA256:xxxx */
  fingerprint: string;
  /** 私钥设置了密码。 */
  encrypted: boolean;
  createdAt?: string;
}

export interface KeyImportReq {
  /** 为空时用私钥的备注，没有备注时用类型。 */
  name: string;
  content: string;
  passphrase: string;
}

export type SslMode = "disable" | "prefer" | "require" | "verifyCa" | "verifyFull";

export interface SslConfig {
  mode: SslMode;
  caFile?: string;
  /** PKCS#12（.p12 / .pfx）或 PEM 证书。 */
  certFile?: string;
  keyFile?: string;
  /** PKCS#12、达梦的国密私钥或 Oracle 钱包的密码，只在保存请求里出现。 */
  password?: string;
}

export type ProxyKind = "none" | "http" | "socks5";

/** 连接用哪个代理：不用、设置里的默认代理、连接里单独填写的。 */
export type ProxyMode = "none" | "default" | "custom";

export interface ProxyConfig {
  kind: ProxyKind;
  host?: string;
  port: number;
  user?: string;
  password?: string;
}

export interface ConnView extends Connection {
  hasPassword: boolean;
  /** 已保存的密码种类：password、proxy.password、ssl.password、sentinel.password、aws.sessionToken。 */
  savedSecrets: string[];
  caps: Capabilities;
}

/** 等待确认的 SSH 主机指纹。 */
export interface HostKeyPrompt {
  requestId: string;
  connId: string;
  connName: string;
  host: string;
  keyType: string;
  fingerprint: string;
}

export interface SaveConnReq extends Omit<Connection, "createdAt"> {
  clearPassword?: boolean;
}

export interface TestResult {
  elapsedMs: number;
  serverVersion: string;
  /** Redis 的部署方式。 */
  mode?: KvMode;
  /** 连上了但需要提醒的情况（搜索引擎的类型和连接类型不一致等）。 */
  warnings?: I18nMsg[];
}

/** Redis 的部署方式。 */
export type KvMode = "standalone" | "cluster" | "sentinel";

export interface KvServerInfo {
  version: string;
  mode: KvMode;
  /** 主版本号，用来判断命令是否可用。 */
  major: number;
}

export interface OpenInfo {
  serverVersion: string;
  databases: string[];
  database: string;
  caps: Capabilities;
  /** Redis 连接才有。 */
  kv?: KvServerInfo;
  /** 搜索引擎连接才有。 */
  search?: SearchInfo;
}

/** 搜索引擎的发行版、版本和可用的功能（src-tauri/src/core/search/version.rs）。 */
export interface SearchInfo {
  distribution: "elasticsearch" | "opensearch";
  version: string;
  major: number;
  minor: number;
  /** default 或 oss；OpenSearch 为空。 */
  flavor: string;
  clusterName: string;
  clusterUuid: string;
  features: SearchFeatures;
}

export interface SearchFeatures {
  /** 有 PIT：可以一直往后翻页；没有时最多翻到 index.max_result_window。 */
  pit: boolean;
  shardDoc: boolean;
  dataStreams: boolean;
  flattened: boolean;
  sql: boolean;
  ppl: boolean;
  esql: boolean;
  apiKey: boolean;
  cancelOnClose: boolean;
  security: boolean;
}

export type ObjectKind =
  | "table"
  | "view"
  | "materializedView"
  | "function"
  | "procedure"
  | "package"
  | "type"
  | "trigger"
  | "event"
  | "sequence"
  | "synonym"
  | "dictionary";

export interface DbObject {
  name: string;
  kind: ObjectKind;
  comment: string;
  /** 触发器所在的表；同义词指向的对象。 */
  table?: string;
  /** PostgreSQL 函数和存储过程的参数类型，用来区分重载；公有同义词是 PUBLIC。 */
  args?: string;
  /** 触发器已停用。 */
  disabled?: boolean;
  /** 有编译错误，或依赖的对象改过、还没有重新编译。 */
  invalid?: boolean;
}

/** 快速打开里的一个表或视图。 */
export interface Relation {
  database: string;
  schema: string;
  name: string;
  kind: ObjectKind;
}

/** 指定一个对象，字段同 DbObject。 */
export type ObjRef = Pick<DbObject, "name" | "kind" | "table" | "args">;

/** 对象列表页的一行，数据库提供不了的项为 null 或空字符串。 */
export interface TableStat {
  name: string;
  kind: ObjectKind | null;
  /** 估计的行数。 */
  rows: number | null;
  /** 行数来自统计信息，而这张表还没有收集过。 */
  noStats: boolean;
  dataSize: number | null;
  indexSize: number | null;
  engine: string;
  collation: string;
  autoIncrement: number | null;
  created: string;
  updated: string;
  owner: string;
  comment: string;
}

/** 信息面板里数据库或模式的属性，数据库提供不了的项为 null 或空字符串。 */
export interface DatabaseInfo {
  /** 默认字符集；PostgreSQL、SQLite 是编码。 */
  charset: string;
  collation: string;
  owner: string;
  /** 占用的空间（字节）。 */
  size: number | null;
  comment: string;
  /** SQLite 的数据库文件。 */
  file: string;
}

export interface ColumnInfo {
  name: string;
  typeName: string;
  nullable: boolean;
  default: string | null;
  primaryKey: boolean;
  autoIncrement: boolean;
  /** 生成列，值由表达式计算。 */
  generated: boolean;
  comment: string;
  valueKind: ValueKind;
  /** 枚举、SET 的成员（按定义顺序），布尔列的真、假两个值；其他列为空。 */
  options: string[];
}

/** enum 取一个成员，set 取任意几个（逗号连接），bool 的 options 是真、假两个值。 */
export type ValueKind = "plain" | "enum" | "set" | "bool";

/** 列的固定选项，用于筛选和编辑时显示下拉框。 */
export interface ColumnChoice {
  kind: Exclude<ValueKind, "plain">;
  options: string[];
  /** 编辑时可以选 NULL、默认值。 */
  nullable: boolean;
  hasDefault: boolean;
}

/** 结果里的值：null、文本，或二进制（开头部分的十六进制和总长度）。 */
export type Cell = string | null | { hex: string; len: number };

export interface Column {
  name: string;
  typeName: string;
  numeric: boolean;
  /** 查询结果里直接取自表的列：来自哪张表的哪一列。 */
  source?: ColumnSource;
}

export interface ColumnSource {
  /** MySQL 的数据库、SQLite 附加的数据库，PostgreSQL 为空。 */
  database: string;
  /** 只有 PostgreSQL 有。 */
  schema: string;
  table: string;
  column: string;
}

export interface TabInfo {
  id: string;
  database: string;
}

/** 语句位置（UTF-16 偏移）。 */
export interface Stmt {
  start: number;
  end: number;
  /** 只读取数据的语句。 */
  readOnly: boolean;
  /** 执行前需要确认的危险语句。 */
  danger?: Danger;
  /** 增删改语句（INSERT、UPDATE、DELETE、REPLACE）。 */
  dml?: boolean;
  /** 会隐式提交事务的 DDL（Oracle、达梦）。 */
  commits?: boolean;
}

export type Danger = "updateNoWhere" | "deleteNoWhere" | "drop" | "truncate" | "mutation";

/** 对象管理操作，见 src-tauri/src/service/object.rs。 */
export type ObjectOp =
  | { type: "drop"; obj: ObjRef }
  | { type: "rename"; name: string; to: string }
  | { type: "truncate"; name: string }
  | { type: "empty"; name: string }
  | { type: "copy"; name: string; to: string; data: boolean }
  | { type: "createDatabase"; name: string; charset?: string; collation?: string }
  | { type: "dropDatabase"; name: string }
  | { type: "createSchema"; name: string }
  | { type: "dropSchema"; name: string; cascade: boolean }
  /** table 是触发器所在的表。 */
  | { type: "setTrigger"; name: string; enable: boolean; table?: string }
  | { type: "createSequence"; def: SequenceDef }
  /** def.start 不为空时从这个值重新开始。 */
  | { type: "alterSequence"; name: string; def: SequenceDef }
  /** link 是数据库链接的名称；SQL Server 是目标所在的 `数据库` 或 `服务器.数据库`。 */
  | { type: "createSynonym"; name: string; public: boolean; owner: string; target: string; link: string };

/** 序列的选项，数值可能超过 2^53，都是文本；为空时用数据库的默认值。 */
export interface SequenceDef {
  name: string;
  /** SQL Server 序列的类型，建好后不能改；其他数据库为空。 */
  dataType: string;
  /** 新建时是起始值；修改时不为空表示从这个值重新开始。 */
  start: string;
  increment: string;
  min: string;
  max: string;
  /** 0 表示不缓存。 */
  cache: string;
  cycle: boolean;
  order: boolean;
  /** 数据字典里记的下一个值，只用来显示。 */
  last: string;
  /** 服务器支持从指定的值重新开始。 */
  restartable: boolean;
}

export interface ObjectReq {
  database: string;
  schema: string;
  op: ObjectOp;
}

export interface RunResult {
  statements: number;
  elapsedMs: number;
}

/** 表结构，见 src-tauri/src/core/schema.rs。数据库不支持的项为空。 */
export interface TableDef {
  name: string;
  columns: ColumnDef[];
  primaryKey: string[];
  primaryKeyName: string;
  indexes: IndexDef[];
  foreignKeys: ForeignKeyDef[];
  checks: CheckDef[];
  engine: string;
  charset: string;
  collation: string;
  autoIncrement: number | null;
  comment: string;
  /** SQLite 的 WITHOUT ROWID、STRICT，界面上不修改。 */
  options: string;
  /** 以下表选项界面上不修改，保存时原样带回。 */
  rowFormat?: string;
  keyBlockSize?: number | null;
  primaryKeyPartition?: string;
  primaryKeyCluster?: boolean;
  temporary?: string;
  partitionBy?: string;
  partitionOf?: string;
  partitionBound?: string;
  inherits?: string[];
  unlogged?: boolean;
  tablespace?: string;
  storage?: string[];
  exclusions?: CheckDef[];
  /** ClickHouse 引擎后面的各个子句。 */
  mergeTree?: MergeTree;
}

/** ClickHouse 的排序键等，都是写在建表语句里的表达式。 */
export interface MergeTree {
  orderBy: string;
  /** 和排序键一样时为空。 */
  primaryKey: string;
  sampleBy: string;
  ttl: string;
  settings: string;
  projections: CheckDef[];
}

export interface ColumnDef {
  name: string;
  /** 完整的类型，如 varchar(20)、decimal(10,2) unsigned。 */
  dataType: string;
  notNull: boolean;
  /** 默认值表达式，字符串要带引号；空表示没有默认值。 */
  default: string;
  autoIncrement: boolean;
  /** 达梦自增列的起始值和增量，如 `100, 10`；空表示都是 1。 */
  identity: string;
  /** 生成列的表达式，空表示不是生成列。 */
  generated: string;
  stored: boolean;
  onUpdate: string;
  charset: string;
  collation: string;
  comment: string;
  /** 读取时的列名，新加的列为空。 */
  orig: string;
  /** PostgreSQL 的 GENERATED ALWAYS 标识列。 */
  always?: boolean;
  /** PostgreSQL 从父表继承来的列。 */
  inherited?: boolean;
  /** ClickHouse 的压缩方式，不含外层的 CODEC( )。 */
  codec?: string;
  /** ClickHouse 列的 TTL 表达式。 */
  ttl?: string;
  /** ClickHouse 的 EPHEMERAL 列：只在写入时使用，不存储。 */
  ephemeral?: boolean;
}

export interface IndexDef {
  name: string;
  columns: IndexPart[];
  unique: boolean;
  /** MySQL 的 FULLTEXT、SPATIAL。 */
  kind: string;
  method: string;
  /** 由唯一约束建立。 */
  constraint: boolean;
  sql: string;
  /** PostgreSQL 分区上的索引要挂到的父表索引。 */
  attachTo?: string;
  /** Oracle 分区索引的写法，设计器里不修改，保存时原样带回。 */
  partition?: string;
  /** ClickHouse 跳数索引的 GRANULARITY，类型在 kind 里。 */
  granularity?: number | null;
}

export interface IndexPart {
  column: string;
  /** 表达式索引的表达式，此时 column 为空。 */
  expr: string;
  length: number | null;
  desc: boolean;
}

export interface ForeignKeyDef {
  name: string;
  columns: string[];
  refSchema: string;
  refTable: string;
  refColumns: string[];
  onUpdate: string;
  onDelete: string;
}

export interface CheckDef {
  name: string;
  expr: string;
}

/** 新建数据库时可选的字符集和排序规则；charset、collation 是不指定时服务器用的默认值。
 *  PostgreSQL 的字符集是编码，排序规则是区域，charset 为空的区域适用于任何编码。 */
export interface DatabaseOptions {
  charsets: { name: string; collation: string }[];
  collations: { name: string; charset: string }[];
  charset: string;
  collation: string;
}

export interface DesignInfo {
  types: string[];
  engines: string[];
  charsets: { name: string; collation: string }[];
  collations: { name: string; charset: string }[];
  indexKinds: string[];
  indexMethods: string[];
  fkRules: string[];
  /** 换成这些类型时自动填写的长度和小数位，length 为 null 时清空长度；没列出的类型保留原来的长度。 */
  sizes: { name: string; length: number | null; scale: number | null }[];
  /** 外键只有 ON DELETE，没有 ON UPDATE。 */
  fkDeleteOnly: boolean;
  /** 生成列只能是虚拟列，不能存储。 */
  virtualOnly: boolean;
  /** 自增列可以指定起始值和增量。 */
  identityOptions: boolean;
  /** 表有排序键、分区键、TTL 和设置，列有压缩方式和 TTL，索引是跳数索引（ClickHouse）。 */
  mergeTree: boolean;
}

export interface DesignReq {
  database: string;
  schema: string;
  /** 修改前的表结构，新建表时为 null。 */
  original: TableDef | null;
  table: TableDef;
}

/** 视图定义，见 src-tauri/src/core/schema.rs。数据库不支持的项为空。 */
export interface ViewDef {
  name: string;
  /** 视图名后括号里的列名原文，没有时为空。 */
  columns: string;
  /** AS 后面的查询。 */
  definition: string;
  algorithm: string;
  definer: string;
  security: string;
  /** CASCADED 或 LOCAL，空表示没有 CHECK OPTION。 */
  checkOption: string;
  /** PostgreSQL 视图的其他选项，读出后原样带回。 */
  options?: string;
}

export interface ViewReq {
  database: string;
  schema: string;
  /** 修改前的定义，新建视图时为 null。 */
  original: ViewDef | null;
  view: ViewDef;
}

/** 用户列表里的一个账户，见 src-tauri/src/core/schema.rs。 */
export interface UserItem {
  name: string;
  /** MySQL 账户的主机部分，PostgreSQL 为空。 */
  host: string;
  role: boolean;
  current: boolean;
  /** 数据库自带的账户（Oracle）。 */
  system: boolean;
}

/**
 * 授权的范围。database 在 Oracle 是整个模式；package、type、directory 只有 Oracle 有。
 * allTables 是 PostgreSQL 模式内现有的全部表，只用于授予，读回来是各张表。
 */
export type GrantLevel = "database" | "schema" | "table" | "column" | "sequence" | "function" | "procedure" | "package" | "type" | "directory" | "allTables";

/** 一级授权：数据库、模式、表、列、序列或例程上的一组权限。 */
export interface Grant {
  level: GrantLevel;
  /** MySQL 的库名可以带 `%`、`_` 通配；PostgreSQL 除数据库一级外都是当前库。 */
  database: string;
  schema: string;
  /** 表、序列或例程的名称；列一级是列所在的表。 */
  name: string;
  column: string;
  /** PostgreSQL 例程的参数类型，区分重载。 */
  args: string;
  privileges: string[];
  grantOption: boolean;
  /** Oracle、SQL Server 每项权限各自能不能转授，这里是能转授的，不用 grantOption。 */
  grantable: string[];
  /** SQL Server 明确拒绝（DENY）的权限，不在 privileges 里。 */
  denied: string[];
}

/** Oracle 用户在一个表空间上的配额。 */
export interface Quota {
  tablespace: string;
  /** UNLIMITED，或字节数，可以带单位，如 100M。 */
  limit: string;
  /** 已经用掉的字节数，只用于显示。 */
  used: number;
}

/** 在别的范围授予、这里只能查看的权限（Oracle 的 CDB）。 */
export interface InheritedGrants {
  global: string[];
  /** 写成 `SELECT ON "模式"."对象"`。 */
  grants: string[];
  roles: RoleGrant[];
}

/** 授予账户的一个角色，或 PostgreSQL 角色的一个成员。 */
export interface RoleGrant {
  name: string;
  /** MySQL 8.0 角色的主机部分。 */
  host: string;
  admin: boolean;
  /** 登录后默认启用。 */
  default: boolean;
  /** PostgreSQL 16 起：成员自动继承这个角色的权限。 */
  inherit: boolean;
  /** PostgreSQL 16 起：成员可以 SET ROLE 成这个角色。 */
  set: boolean;
}

/** PostgreSQL 默认权限作用的对象。 */
export type DefaultObject = "tables" | "sequences" | "functions" | "types" | "schemas";

/** 一条默认权限：owner 以后在 schema 里（为空时是所有模式）新建的这类对象，自动授予这些权限。 */
export interface DefaultGrant {
  owner: string;
  schema: string;
  object: DefaultObject;
  privileges: string[];
  grantOption: boolean;
}

export interface DefaultInfo {
  object: DefaultObject;
  privileges: string[];
}

/** 用户和权限页编辑的账户。数据库不支持的项保持默认值。 */
export interface UserDef {
  name: string;
  host: string;
  /** MySQL 8.0、MariaDB 的角色，没有密码和账户选项。 */
  role: boolean;
  /** 为空时用服务器默认的认证插件。 */
  plugin: string;
  /** 新密码，为空表示不修改。 */
  password: string;
  /** "" 跟随服务器、"never"、"interval"。 */
  expire: string;
  expireDays: number;
  expired: boolean;
  locked: boolean;
  login: boolean;
  superuser: boolean;
  createDb: boolean;
  createRole: boolean;
  inherit: boolean;
  replication: boolean;
  bypassRls: boolean;
  /** -1 表示不限制。 */
  connLimit: number;
  validUntil: string;
  comment: string;
  global: string[];
  globalGrant: boolean;
  grants: Grant[];
  roles: RoleGrant[];
  /** PostgreSQL 里属于这个角色的成员。 */
  members: RoleGrant[];
  /** PostgreSQL 当前库里授予这个角色的默认权限。 */
  defaultGrants: DefaultGrant[];
  /** MySQL 的资源限制，0 表示不限制。 */
  maxQueries: number;
  maxUpdates: number;
  maxConnections: number;
  maxUserConnections: number;
  /** Oracle 的角色启用时要密码。 */
  passwordSet: boolean;
  /** Oracle 的默认表空间、临时表空间和概要文件，新建时为空表示用数据库的默认值。 */
  defaultTablespace: string;
  tempTablespace: string;
  profile: string;
  quotas: Quota[];
  /** global 里可以转授的（Oracle 的 WITH ADMIN OPTION），不用 globalGrant。 */
  globalAdmin: string[];
  /** 连到 Oracle 的根容器时授权的范围：all 所有容器，current 只在根容器。其他时候为空。 */
  scope: string;
  inherited: InheritedGrants;
  /** 界面上不能编辑的授权，是完整的 GRANT 语句。 */
  others: string[];
  /** SQL Server：下面的用户、角色和 grants 属于哪个数据库。 */
  database: string;
  /** SQL Server 登录名的默认数据库。 */
  defaultDatabase: string;
  /** 登录名在 database 里对应的用户，为空表示不能进入这个库。 */
  dbUser: string;
  /** 数据库用户的默认模式。 */
  defaultSchema: string;
  /** SQL Server 服务器一级拒绝的权限，不在 global 里。 */
  globalDenied: string[];
  /** SQL Server 登录名：按 Windows 的密码策略检查、密码会过期、下次登录要改密码。 */
  checkPolicy: boolean;
  checkExpiration: boolean;
  mustChange: boolean;
}

export interface Privilege {
  name: string;
  comment: string;
}

/** 一种授权范围上可以授予的权限。 */
export interface LevelInfo {
  level: GrantLevel;
  privileges: string[];
  grantOption: boolean;
}

/** 用户和权限页的服务器信息：能编辑哪些项、各级可以授予哪些权限。 */
export interface UserInfo {
  host: boolean;
  plugins: string[];
  passwordExpire: boolean;
  lock: boolean;
  roleAttrs: boolean;
  comment: boolean;
  /** 为空时没有服务器权限这一级。 */
  global: Privilege[];
  /** 各级授权范围和可以授予的权限，按界面上的顺序。 */
  levels: LevelInfo[];
  /** 表的授权属于某个数据库，读取时要指定数据库。 */
  perDatabase: boolean;
  /** 可以把角色授予账户。 */
  roles: boolean;
  /** 角色也有主机部分（MySQL 8.0）。 */
  roleHost: boolean;
  defaultRoles: boolean;
  /** 默认角色只能选一个。 */
  singleDefaultRole: boolean;
  /** 可以编辑角色的成员。 */
  members: boolean;
  /** 成员关系有 INHERIT、SET 选项。 */
  roleOptions: boolean;
  /** 可以设置的默认权限，为空时不支持。 */
  defaultPrivileges: DefaultInfo[];
  resourceLimits: boolean;
  /** 可以选的表空间、临时表空间和概要文件（Oracle），为空时没有这些选项。 */
  tablespaces: string[];
  tempTablespaces: string[];
  profiles: string[];
  /** 每项权限单独设置能不能转授（Oracle）。 */
  privilegeOptions: boolean;
  /** 账户不能改名，新建时名称转成大写（Oracle）。 */
  fixedName: boolean;
  /** 角色可以设置密码（Oracle）。 */
  rolePassword: boolean;
  /** 没有写配额的表空间不限制用量，概要文件可以不设（达梦）；Oracle 没有配额就不能使用。 */
  unlimitedQuotas: boolean;
  /** 可以让密码立即过期，下次登录时必须修改（Oracle）。 */
  expireNow: boolean;
  /** 新建的用户自动带有的权限和角色（达梦），默认选中，没有选的建好后撤销。 */
  autoPrivileges: string[];
  autoRoles: string[];
  /** 授予的角色默认就是登录后启用的，角色之间的授予没有这一项（Oracle）。 */
  roleDefaultOn: boolean;
  /** 连到 CDB 的根容器，授权分所有容器和当前容器两种范围（Oracle）。 */
  scopes: boolean;
  /** 用户可以没有密码，这样的用户不能登录（Oracle 18c 起）。 */
  noAuthentication: boolean;
  /** 权限可以明确拒绝，比其他途径得到的授权优先（SQL Server）。 */
  deny: boolean;
  /** 账户分服务器一级的登录名和各个数据库里的用户、角色，host 是所在的数据库（SQL Server）。 */
  logins: boolean;
  /** 可以选的数据库：登录名的默认数据库，新建用户和角色所在的库（SQL Server）。 */
  accountDatabases: string[];
  /** 登录名有密码策略和默认数据库；Azure SQL Database 没有。 */
  passwordPolicy: boolean;
}

export interface UserReq {
  database: string;
  /** 修改前的账户，新建时为 null。 */
  original: UserDef | null;
  user: UserDef;
}

export interface DropUserReq {
  user: UserDef;
  /** 先在每个库里处理这个角色拥有的对象和授权（PostgreSQL）。 */
  release: boolean;
  /** release 时把拥有的对象转给这个角色，为空时删掉这些对象。 */
  reassign: string;
  /** 连同用户拥有的对象一起删除（Oracle）。 */
  cascade: boolean;
}

/** 删除时要执行的语句：databases 里每个库各执行一遍 each，最后执行 last。 */
export interface DropUserPlan {
  databases: string[];
  each: string[];
  last: string;
  /** 会跟着用户一起删掉的对象，太多时只有前面一部分；不为空时要带上 cascade 才能删除。 */
  owned: string[];
  ownedTotal: number;
}

/** 一个可插拔数据库（Oracle 的 PDB），见 src-tauri/src/core/db/mod.rs。 */
export interface Pdb {
  name: string;
  /** 打开状态，如 READ WRITE、READ ONLY、MOUNTED。 */
  openMode: string;
  restricted: boolean;
  /** 连接用的服务名，默认的排在最前；没有打开时为空。 */
  services: string[];
  /** 当前连接所在的。 */
  current: boolean;
}

/** 列表里的一个定时作业，见 src-tauri/src/core/sql/job.rs。时间都带时区，按数据库给的文本显示。 */
export interface JobItem {
  owner: string;
  name: string;
  enabled: boolean;
  /** 数据库给的状态，如 SCHEDULED、RUNNING、DISABLED。 */
  state: string;
  lastStart: string;
  nextRun: string;
  runs: number;
  failures: number;
  /** 数据库自带的模式里的作业。 */
  system: boolean;
}

export interface JobArg {
  /** 从 1 开始。 */
  position: number;
  /** 程序里声明的参数名，只用于显示。 */
  name: string;
  value: string;
  /** 值不是文本，不修改时保持原样。 */
  opaque: boolean;
}

/** 作业页编辑的作业，文本为空表示没有设置。 */
export interface JobDef {
  owner: string;
  name: string;
  enabled: boolean;
  comments: string;
  /** PLSQL_BLOCK、STORED_PROCEDURE 等；使用程序时为空。 */
  jobType: string;
  action: string;
  /** 要运行的程序，写成 `模式.名称`；不为空时没有 jobType 和 action。 */
  program: string;
  args: JobArg[];
  /** 命名的计划；不为空时没有下面的时间和事件。 */
  schedule: string;
  /** 格式是 `YYYY-MM-DD HH24:MI:SS 时区`。 */
  start: string;
  repeat: string;
  end: string;
  eventCondition: string;
  eventQueue: string;
  jobClass: string;
  autoDrop: boolean;
  restartable: boolean;
  /** 1 到 5，1 最高。 */
  priority: number;
  /** 0 表示不限制。 */
  maxRuns: number;
  maxFailures: number;
  /** 秒数，0 表示没有设置。 */
  maxDuration: number;
  /** OFF、FAILED RUNS、RUNS、FULL。 */
  logging: string;
  credential: string;
  /** SQL Server 代理作业的步骤和计划，有它时上面的执行内容和时间都不用。 */
  agent?: AgentDef | null;
}

export interface AgentDef {
  category: string;
  /** 从第几步开始，从 1 开始。 */
  startStep: number;
  steps: AgentStep[];
  schedules: AgentSchedule[];
}

/** 一步执行完后：1 以成功结束，2 以失败结束，3 下一步，4 转到某一步。 */
export type AgentAction = 1 | 2 | 3 | 4;

export interface AgentStep {
  name: string;
  /** TSQL、CmdExec、PowerShell、SSIS 等。 */
  subsystem: string;
  command: string;
  /** TSQL 在哪个库里执行，以哪个用户执行。 */
  database: string;
  databaseUser: string;
  proxy: string;
  onSuccess: AgentAction;
  onSuccessStep: number;
  onFail: AgentAction;
  onFailStep: number;
  retries: number;
  /** 分钟。 */
  retryInterval: number;
  outputFile: string;
  /** 原样保留。 */
  flags: number;
}

export interface AgentSchedule {
  /** 新加的为 0。 */
  id: number;
  name: string;
  enabled: boolean;
  /** 1 一次，4 每天，8 每周，16 每月几号，32 每月第几个星期几，64 代理启动时，128 空闲时。 */
  freqType: number;
  /** 每天是间隔天数，每周是星期的位（1 周日、2 周一……64 周六），每月是几号，第几个星期几是 1 周日到 7 周六、8 每天、9 工作日、10 周末。 */
  freqInterval: number;
  /** 1 指定时间，2 秒，4 分，8 小时。 */
  subdayType: number;
  subdayInterval: number;
  /** 1 第一个，2 第二个，4 第三个，8 第四个，16 最后一个。 */
  relativeInterval: number;
  /** 每隔几周或几个月。 */
  recurrence: number;
  /** YYYYMMDD，结束日期 99991231 表示一直有效。 */
  startDate: number;
  endDate: number;
  /** HHMMSS。 */
  startTime: number;
  endTime: number;
  /** 还有几个别的作业在用。 */
  shared: number;
}

export interface JobStatus {
  state: string;
  scheduleType: string;
  creator: string;
  lastStart: string;
  lastDuration: string;
  nextRun: string;
  runs: number;
  failures: number;
}

export interface JobDetail {
  def: JobDef;
  status: JobStatus;
}

export interface JobRun {
  id: string;
  /** SUCCEEDED、FAILED、STOPPED；还在运行时是 RUNNING。 */
  status: string;
  error: number;
  start: string;
  duration: string;
  cpu: string;
  info: string;
  output: string;
  /** SQL Server 是哪一步的记录，整个作业的为空。 */
  step?: string;
}

/** 编辑作业时可以选的内容，名称都写成 `模式.名称`。 */
export interface JobInfo {
  /** 当前登录的用户，新建作业时默认的所有者。 */
  user: string;
  types: string[];
  programs: string[];
  schedules: string[];
  classes: string[];
  credentials: string[];
  /** SQL Server 代理：作业由步骤和计划组成，types 是步骤类型，classes 是类别，credentials 是代理账户。 */
  agent: boolean;
  /** SQL Server 代理没有启动。 */
  stopped: boolean;
  /** 可以选的所有者和数据库（SQL Server）。 */
  owners: string[];
  databases: string[];
}

export interface JobReq {
  /** 修改前的作业，新建时为 null。 */
  original: JobDef | null;
  job: JobDef;
}

export type JobOp = "enable" | "disable" | "run" | "stop" | "forceStop" | "drop";

export interface RoutineParam {
  name: string;
  /** IN、OUT、INOUT、VARIADIC、TABLE；Oracle 函数的返回值是 RETURN。 */
  mode: string;
  dataType: string;
  /** 有默认值，调用时可以不传。 */
  hasDefault: boolean;
  /** 能不能作为查询的列返回：cursor、collection 各是一个结果集，opaque 只能在 PL/SQL 里使用。 */
  shape: "scalar" | "cursor" | "object" | "collection" | "opaque";
  /** 对象类型的各个属性（达梦）。 */
  fields: string[];
}

/** 包里的一个过程或函数。 */
export interface RoutineMember {
  name: string;
  params: RoutineParam[];
  /** 函数的返回类型，过程为空。 */
  returns: string;
  pipelined: boolean;
}

export interface RoutineDef {
  /** 完整的 CREATE 语句。 */
  source: string;
  params: RoutineParam[];
  /** 函数的返回类型，存储过程为空。 */
  returns: string;
  /** 函数逐行返回结果，要放在 TABLE() 里查询。 */
  pipelined?: boolean;
  /** 包里公开的过程和函数，同名的重载各算一个。 */
  members?: RoutineMember[];
}

export interface RoutineReq {
  database: string;
  schema: string;
  /** 修改前的对象，新建时为 null。 */
  original: ObjRef | null;
  source: string;
}

export interface RoutineSaveResult {
  /** 保存后的对象，改名或改参数后与原来不同。 */
  obj: ObjRef;
  elapsedMs: number;
}

export interface CallReq {
  database: string;
  schema: string;
  kind: ObjectKind;
  /** 所在的包，独立的例程为空。 */
  package: string;
  name: string;
  pipelined: boolean;
  params: RoutineParam[];
  /** 与 params 一一对应的 SQL 表达式，空表示 NULL。 */
  values: string[];
}

/** 执行计划：MySQL 是表格，PostgreSQL、SQLite 是树。 */
export interface Plan {
  sql: string;
  columns: Column[];
  rows: Cell[][];
  nodes: PlanNode[];
}

export interface PlanNode {
  title: string;
  /** 估计的启动和总代价，如 0.00..35.50。 */
  cost: string;
  rows: string;
  details: [string, string][];
  children: PlanNode[];
}

export type Maintain = "analyze" | "check" | "optimize" | "repair";

export interface MaintainResult {
  columns: Column[];
  rows: Cell[][];
}

export interface ApiErrorBody extends I18nMsg {
  code: number;
  /** SQL 出错位置（编辑器里的 UTF-16 偏移）。 */
  position?: number;
}

export type QueryEvent =
  | { type: "stmt"; index: number; total: number; start: number; end: number }
  /** repeated：列来自的表在语句里出现了不止一次（自连接、UNION 等），不能编辑。 */
  | { type: "columns"; columns: Column[]; repeated: boolean }
  | { type: "rows"; rows: Cell[][] }
  /** 语句执行时数据库输出的文字（Oracle 的 DBMS_OUTPUT、编译错误）。 */
  | { type: "message"; text: string }
  /** 语句读取了多少（ClickHouse）；exact 为 false 时实际读取的可能更多。 */
  | ({ type: "read" } & ReadProgress)
  | { type: "done"; affected: number | null; rows: number; truncated: boolean; elapsedMs: number }
  | { type: "error"; error: ApiErrorBody }
  /** 以下三种只在批量执行时出现，见 service/query/bulk.rs。 */
  | { type: "progress"; done: number; total: number; errors: number }
  | { type: "stmtError"; index: number; start: number; end: number; error: ApiErrorBody }
  | { type: "summary"; statements: number; errors: number; affected: number; committed: boolean; rolledBack: boolean }
  | { type: "finished"; elapsedMs: number; cancelled: boolean; database: string; inTx: boolean };

export interface ReadProgress {
  readRows: number;
  readBytes: number;
  /** 预计要读取的行数，不知道时为 0。 */
  totalRows: number;
  exact: boolean;
}

/** 批量执行大量写入语句的选项。 */
export interface BulkOpts {
  /** 出错后继续执行后面的语句。 */
  continueOnError: boolean;
  /** 相邻的增删改语句合并成一次请求发送。 */
  batch: boolean;
  /** 关掉自动提交：在一个事务里执行，执行完再提交。 */
  noAutocommit: boolean;
}

export interface Sort {
  column: string;
  desc: boolean;
}

export interface PageReq {
  database: string;
  schema: string;
  table: string;
  page: number;
  pageSize: number;
  sort: Sort[];
  filter: string;
}

export interface PageResult {
  columns: Column[];
  rows: Cell[][];
  hasMore: boolean;
  sql: string;
  elapsedMs: number;
}

export interface TableMeta {
  columns: ColumnInfo[];
  /** 定位一行的列（主键或不允许 NULL 的唯一键），为空时表不能编辑。 */
  key: string[];
  /** 已有的行里不能修改的列（ClickHouse 的排序键和分区键）。 */
  locked?: string[];
  foreignKeys: ForeignKeyDef[];
}

/** 选择的要载入到单元格的文件。 */
export interface BinFile {
  path: string;
  len: number;
  /** 开头部分的十六进制。 */
  hex: string;
}

/** 编辑后的值，default 表示列的默认值，file 表示提交时读取文件内容。 */
export type EditValue = { t: "null" } | { t: "text"; v: string } | { t: "default" } | { t: "file"; v: BinFile };

/** 表里的一个单元格，按键定位行。 */
export interface CellReq {
  database: string;
  schema: string;
  table: string;
  key: KeyPart[];
  column: string;
}

export interface KeyPart {
  column: string;
  value: Cell;
}

export interface Assign {
  column: string;
  value: EditValue;
}

export type Change =
  | { op: "update"; key: KeyPart[]; set: Assign[] }
  | { op: "insert"; values: Assign[] }
  | { op: "delete"; key: KeyPart[] };

export interface EditReq {
  database: string;
  schema: string;
  table: string;
  changes: Change[];
  /** 新增行提交后要带回的列（表的键）。 */
  returning?: string[];
}

export interface ApplyResult {
  statements: number;
  elapsedMs: number;
  /** 会话上还有没结束的事务（手动提交模式）。 */
  inTx: boolean;
  /** 按顺序每条新增行在 returning 列上的值，不知道时为 null。 */
  inserted: (Cell[] | null)[];
  /** 有修改在后台进行，还没有生效（ClickHouse）。 */
  mutation: boolean;
}

/** 提交前数出的影响行数，index 是在 changes 里的位置，只列出不是正好一行的。 */
export interface EditImpact {
  index: number;
  rows: number;
}

/** ClickHouse 在后台进行的变更。 */
export interface Mutation {
  database: string;
  table: string;
  id: string;
  command: string;
  created: string;
  /** 还有多少个数据片段没有改完。 */
  partsToDo: number;
  done: boolean;
  /** 上一次失败的原因，服务器会一直重试。 */
  error: string;
}

export interface ServerStorage {
  disks: Grid;
  partitions: Grid;
}

export interface ClusterReplica {
  cluster: string;
  shard: number;
  weight: number;
  replica: number;
  host: string;
  address: string;
  port: number;
  local: boolean;
  errors: number;
  recovery: number;
  /** 只有 Replicated 数据库的集群知道副本是否在线。 */
  active: boolean | null;
}

export interface ServerCluster {
  nodes: ClusterReplica[];
  replicas: Grid;
}

export type ServerFileFormat = "csv" | "tsv" | "json" | "parquet";

/** 由服务器转换格式的选项（ClickHouse），导入和导出共用。 */
export interface ServerFormatOptions {
  format: ServerFileFormat;
  header: boolean;
  delimiter: string;
  /** 导出 JSON 时写成一个数组，否则每行一个对象。 */
  array: boolean;
}

export interface ServerImportReq extends ServerFormatOptions {
  connId: string;
  database: string;
  table: string;
  path: string;
  encoding: string;
  skipUnknown: boolean;
}

export interface ServerImportResult {
  rows: number;
  elapsedMs: number;
  cancelled: boolean;
}

export interface RowsReq {
  database: string;
  schema: string;
  table: string;
  columns: string[];
  keys: KeyPart[][];
}

export interface HistoryEntry {
  at: string;
  connId: string;
  database: string;
  sql: string;
  elapsedMs: number;
  ok: boolean;
}

export interface SqlFile {
  path: string;
  content: string;
}

/** 保存的查询，列表里不带 SQL。database 在没有数据库一层的连接（SQLite）是 main。 */
export interface SavedQueryInfo {
  id: string;
  connId: string;
  database: string;
  name: string;
  updatedAt: number;
}

export interface SavedQuery extends SavedQueryInfo {
  sql: string;
  /** 搜索引擎控制台的查询模式（rest、sql、esql、ppl），关系型数据库没有。 */
  mode?: string;
}

export type ExportFormat = "csv" | "json" | "xlsx" | "sql" | "markdown";

export interface ExportOptions {
  format: ExportFormat;
  /** CSV：第一行写列名。 */
  header: boolean;
  /** CSV：编码为 UTF-8 时写 BOM，Excel 才能正确识别中文。UTF-16 总是写 BOM。 */
  bom: boolean;
  delimiter: string;
  /** Excel 以外的格式的编码。 */
  encoding: string;
  /** CSV、Markdown、Excel 里 NULL 写成的文字。 */
  nullText: string;
  /** 日期的写法（YYYY、YY、MM、M、DD、D），为空时原样写出；SQL 格式不用。 */
  dateFormat: string;
}

/** 整张表按筛选和排序导出。 */
export type TableSource = Omit<PageReq, "page" | "pageSize">;

export interface ExportReq {
  path: string;
  options: ExportOptions;
  /** 导出查询结果：重新执行这条只读语句。 */
  sql?: string;
  /** 语句返回多个结果集时导出第几个，从 0 开始。 */
  result?: number;
  table?: TableSource;
  /** SQL 格式 INSERT 语句里的表名，导出查询结果时用。 */
  insertTable?: string;
  /** 由服务器转换格式，这时不用 options。 */
  server?: ServerFormatOptions;
}

export interface ExportResult {
  rows: number;
  elapsedMs: number;
  cancelled: boolean;
  /** 所选编码里没有、写成 ? 的字符数。 */
  replaced: number;
  /** 由服务器转换格式时不知道行数，改为写入的字节数。 */
  bytes?: number;
}

/** 运行 SQL 文件，见 service/sqlfile.rs。 */
export interface RunFileReq {
  connId: string;
  database: string;
  path: string;
  encoding: string;
  continueOnError: boolean;
}

export interface RunFileProgress {
  bytes: number;
  total: number;
  statements: number;
  errors: number;
}

export interface StmtError {
  /** 语句开始的行号，从 1 开始。 */
  line: number;
  sql: string;
  error: ApiErrorBody;
}

export interface RunFileResult {
  statements: number;
  errors: number;
  elapsedMs: number;
  cancelled: boolean;
  log: StmtError[];
}

export type DumpContent = "structure" | "data" | "both";

/** 转储，见 service/dump.rs。objects 为空时转储全部。 */
export interface DumpReq {
  connId: string;
  database: string;
  schema: string;
  path: string;
  objects: ObjRef[];
  content: DumpContent;
  drop: boolean;
}

export interface DumpProgress {
  object: string;
  done: number;
  total: number;
  rows: number;
}

export interface DumpResult {
  objects: number;
  rows: number;
  elapsedMs: number;
  cancelled: boolean;
}

/** 数据传输的源，见 service/data_transfer.rs。 */
export interface TransferEndpoint {
  connId: string;
  database: string;
  schema: string;
}

/** 目标：connId 为空时写入 SQL 文件，kind 是文件的方言。 */
export interface TransferTarget extends TransferEndpoint {
  path: string;
  kind: DbKind | null;
}

export interface TransferTableOpt {
  name: string;
  /** 为空时按名称大小写选项取源表名。 */
  target: string;
  /** WHERE 后面的条件。 */
  filter: string;
  /** 指定的目标列类型，按源列名。 */
  types: Record<string, string>;
}

export type NameCase = "keep" | "lower" | "upper";

export interface TransferOptions {
  content: DumpContent;
  create: boolean;
  drop: boolean;
  empty: boolean;
  indexes: boolean;
  foreignKeys: boolean;
  nameCase: NameCase;
  batchRows: number;
  transaction: boolean;
  continueOnError: boolean;
  disableFkChecks: boolean;
  indexesAfterData: boolean;
}

/** objects 为空时传输全部对象。 */
export interface TransferReq {
  source: TransferEndpoint;
  target: TransferTarget;
  objects: ObjRef[];
  tables: TransferTableOpt[];
  options: TransferOptions;
}

export interface TransferMapReq {
  source: TransferEndpoint;
  targetKind: DbKind;
  /** 目标连接，写成文件时为空。 */
  targetConnId: string;
  targetSchema: string;
  tables: TransferTableOpt[];
  options: TransferOptions;
}

export interface ColumnMap {
  name: string;
  target: string;
  sourceType: string;
  targetType: string;
  /** 值和约束都不会丢。 */
  exact: boolean;
  /** 目标是生成列时不复制。 */
  copy: boolean;
}

export interface TableMap {
  name: string;
  target: string;
  columns: ColumnMap[];
  /** 转换时去掉的默认值、索引、检查约束等。 */
  warnings: I18nMsg[];
}

export type TransferTableState = "pending" | "running" | "done" | "failed" | "skipped";

export interface TransferLog {
  /** 毫秒时间戳。 */
  time: number;
  level: "info" | "warn" | "error";
  msg: I18nMsg;
  sql?: string;
  error?: ApiErrorBody;
}

export type TransferEvent =
  | { type: "plan"; tables: { name: string; target: string }[]; objects: number }
  | { type: "table"; index: number; state: TransferTableState; rows: number; total: number | null; errors: number; elapsedMs: number }
  | { type: "log"; entry: TransferLog };

export interface TransferResult {
  tables: number;
  objects: number;
  rows: number;
  errors: number;
  warnings: number;
  elapsedMs: number;
  cancelled: boolean;
  log: TransferLog[];
}

/** 结构比较的选项，见 src-tauri/src/core/sync/diff.rs。 */
export interface SchemaCompareOptions {
  comments: boolean;
  charset: boolean;
  autoIncrement: boolean;
  tableOptions: boolean;
  primaryKey: boolean;
  indexes: boolean;
  foreignKeys: boolean;
  checks: boolean;
  partitions: boolean;
  ignoreCase: boolean;
  ignoreWhitespace: boolean;
}

/** 结构比较的源：connId 为空时是快照文件。 */
export interface SchemaSource extends TransferEndpoint {
  snapshot: string;
}

export interface SchemaCompareReq {
  source: SchemaSource;
  target: TransferEndpoint;
  options: SchemaCompareOptions;
  kinds: ObjectKind[];
}

export type DiffStatus = "create" | "drop" | "alter" | "same";

export type TableItemKind = "column" | "primaryKey" | "index" | "foreignKey" | "check" | "option";

export interface TableItemChange {
  field: string;
  source: string;
  target: string;
}

/** 表内可单独勾选同步的细项差异。 */
export interface TableItemDiff {
  id: string;
  kind: TableItemKind;
  name: string;
  sourceName: string;
  targetName: string;
  status: Exclude<DiffStatus, "same">;
  sourceDef: string;
  targetDef: string;
  changes: TableItemChange[];
  dataLoss: I18nMsg | null;
  requires: string[];
}

/** 部署脚本里的一段，后端按 phase、order 排序。 */
export interface SyncStep {
  phase: number;
  order: number;
  sql: string;
}

export interface ObjectDiff {
  kind: ObjectKind;
  name: string;
  table: string;
  args: string;
  status: DiffStatus;
  sourceDdl: string;
  targetDdl: string;
  notes: I18nMsg[];
  dataLoss: I18nMsg[];
  error: I18nMsg | null;
  steps: SyncStep[];
  items: TableItemDiff[];
}

export interface SchemaObjectSelection {
  kind: ObjectKind;
  name: string;
  table: string;
  args: string;
  /** null 表示全选该对象的全部变更；字符串数组表示只同步选中的表内细项 ID。 */
  items: string[] | null;
}

export interface SchemaPlanResult {
  script: string;
  preview: string;
  statements: number;
  notes: I18nMsg[];
  dataLoss: I18nMsg[];
  error: I18nMsg | null;
  drops: number;
  losses: number;
}

export interface SchemaReadProgress {
  side: "source" | "target";
  done: number;
  total: number;
  object: string;
}

export interface SchemaCompareResult {
  id: string;
  kind: DbKind;
  diffs: ObjectDiff[];
  elapsedMs: number;
  cancelled: boolean;
}

/** 结构快照文件的概况。 */
export interface SnapshotInfo {
  path: string;
  kind: DbKind;
  database: string;
  schema: string;
  serverVersion: string;
  createdAt: number;
  tables: number;
  objects: number;
}

export interface SchemaRunReq extends TransferEndpoint {
  script: string;
  continueOnError: boolean;
}

export type SchemaRunEvent =
  | { type: "plan"; total: number }
  | { type: "stmt"; index: number; line: number; sql: string; error: ApiErrorBody | null; elapsedMs: number };

export interface SchemaRunResult {
  statements: number;
  errors: number;
  elapsedMs: number;
  cancelled: boolean;
}

/** 保存的结构同步配置。 */
export interface SchemaSyncConfig {
  source: SchemaSource;
  target: TransferEndpoint;
  options: SchemaCompareOptions;
  kinds: ObjectKind[];
}

/** 数据同步里的一对表：key 和 exclude 是源表的列名，key 为空时用主键或唯一键。 */
export interface DataSyncPair {
  source: string;
  target: string;
  key: string[];
  exclude: string[];
}

/** 比较哪几种差异。不比较修改时，两边都有的行只核对比较键，都算相同。 */
export type DataCompareOps = Record<DataSyncOp, boolean>;

export interface DataCompareReq {
  source: TransferEndpoint;
  target: TransferEndpoint;
  tables: DataSyncPair[];
  ops: DataCompareOps;
}

/** 一张表的比较结果，比较过程中也用它推送进度。 */
export interface DataTableSummary {
  source: string;
  target: string;
  /** 比较的列（目标表的列名），前 key 列是比较键。 */
  columns: string[];
  key: number;
  state: TransferTableState;
  rows: number;
  total: number | null;
  same: number;
  insert: number;
  update: number;
  delete: number;
  /** 可能因两行互换唯一值而冲突的修改。 */
  conflicts: number;
  error: ApiErrorBody | null;
  elapsedMs: number;
}

export type DataTableProgress = DataTableSummary & { index: number };

export interface DataCompareResult {
  /** 查看明细、生成脚本和执行时用，不再需要时调用 dataSyncApi.close。 */
  id: string;
  kind: DbKind;
  tables: DataTableSummary[];
  /** 这次比较了哪几种差异。 */
  ops: DataCompareOps;
  elapsedMs: number;
  cancelled: boolean;
}

export type DataSyncOp = "insert" | "update" | "delete";

export interface DataDiffRow {
  /** 在这一种差异里的序号，取消勾选时用。 */
  index: number;
  /** 新增和修改时是源表的值。 */
  source: Cell[];
  /** 删除和修改时是目标表的值。 */
  target: Cell[];
  /** 修改了的列在 columns 里的位置。 */
  changed: number[];
  conflict: boolean;
}

export interface DataRowsPage {
  total: number;
  rows: DataDiffRow[];
}

/** 一张表要执行哪些差异，skip 是取消勾选的行的序号；对应的 pick 为 true 时 skip 改为勾选的行。 */
export interface DataTableSel {
  index: number;
  insert: boolean;
  update: boolean;
  delete: boolean;
  skipInsert: number[];
  skipUpdate: number[];
  skipDelete: number[];
  pickInsert: boolean;
  pickUpdate: boolean;
  pickDelete: boolean;
}

export interface DataExecOptions {
  /** 在一个事务里执行，出错停止时全部回滚。 */
  transaction: boolean;
  continueOnError: boolean;
  disableFkChecks: boolean;
}

export interface DataExecReq {
  tables: DataTableSel[];
  options: DataExecOptions;
}

export interface DataScriptPreview {
  sql: string;
  /** 脚本太长，只有开头部分。 */
  truncated: boolean;
}

export type DataRunEvent =
  | { type: "plan"; insert: number; update: number; delete: number }
  | { type: "progress"; insert: number; update: number; delete: number; errors: number }
  | { type: "error"; table: string; op: DataSyncOp; sql: string; error: ApiErrorBody };

export interface DataRunResult {
  insert: number;
  update: number;
  delete: number;
  errors: number;
  elapsedMs: number;
  cancelled: boolean;
  /** 在事务里执行且出错停止或取消，已全部回滚。 */
  rolledBack: boolean;
}

export interface DataSyncConfig {
  source: TransferEndpoint;
  target: TransferEndpoint;
  tables: DataSyncPair[];
  options: DataExecOptions;
  /** 旧的配置没有这一项，按全部比较。 */
  ops?: DataCompareOps;
}

/** 保存的配置，config 由各功能自己解释。 */
export interface Profile<T = unknown> {
  id: string;
  name: string;
  kind: "transfer" | "structureSync" | "dataSync";
  updatedAt: number;
  /** 列表里的位置，由后端维护，保存时不用填。 */
  order?: number;
  /** 所在分组的 ID，空为不分组。只在新建时生效，保存已有的配置时保留原来的分组。 */
  group?: string;
  config: T;
}

/** 保存的配置的分组，只放同一种配置。 */
export interface ProfileGroup {
  id: string;
  name: string;
  kind: Profile["kind"];
}

export type RunStatus = "success" | "failed" | "stopped";

/** 一次数据传输或同步的运行记录。列表接口不带 log，查看时再取。 */
export interface RunLog {
  id: string;
  startedAt: number;
  elapsedMs: number;
  kind: Profile["kind"];
  profileName: string;
  source: string;
  target: string;
  result: RunStatus;
  rows: number;
  errors: number;
  log?: string;
}

/** 列名和文本值组成的表格。 */
export interface Grid {
  columns: string[];
  rows: (string | null)[][];
}

export interface Variable {
  name: string;
  value: string;
  description?: string;
  /** 所在的分组（Redis INFO 的节名）。 */
  group?: string;
}

/** 慢查询日志的一条。 */
export interface SlowEntry {
  id: number;
  /** Unix 时间（秒）。 */
  at: number;
  durationUs: number;
  command: string;
  client: string;
  clientName: string;
}

export type ImportFormat = "csv" | "json" | "excel";
export type ImportMode = "append" | "update" | "upsert" | "replace";

export interface SourceOptions {
  format: ImportFormat;
  encoding: string;
  delimiter: string;
  header: boolean;
  /** CSV 里 NULL 的写法，不填时不处理。 */
  nullText?: string;
  sheet: string;
}

export interface ImportPreview {
  columns: string[];
  rows: (string | null)[][];
  sheets: string[];
  /** 新建表时各列建议的类型。 */
  types: string[];
}

export interface MapCol {
  target: string;
  /** 来源列在预览 columns 里的下标。 */
  source: number;
  typeName?: string;
}

export interface ImportReq {
  connId: string;
  database: string;
  schema: string;
  path: string;
  source: SourceOptions;
  table: string;
  create: boolean;
  columns: MapCol[];
  mode: ImportMode;
  continueOnError: boolean;
  emptyAsNull: boolean;
}

export interface ImportProgress {
  read: number;
  imported: number;
  errors: number;
  done: number;
  total: number;
}

export interface ImportResult {
  read: number;
  imported: number;
  errors: number;
  elapsedMs: number;
  cancelled: boolean;
  rolledBack: boolean;
  /** 没有事务的数据库出错停止或取消，已经写入的行不会撤销。 */
  kept: boolean;
  log: { row: number; error: ApiErrorBody }[];
}

export interface ConnExportResult {
  path: string;
  connections: number;
}

export interface ImportConnFailure {
  name: string;
  error: ApiErrorBody;
}

export interface ConnImportResult {
  connections: number;
  /** 文件里带有设置，已经替换。 */
  settings: boolean;
  /** 没有导入的连接和原因。 */
  failed: ImportConnFailure[];
}

export interface ImportConnResult {
  imported: number;
  failed: ImportConnFailure[];
}

export interface UpdateInfo {
  current: string;
  latest?: string;
  hasUpdate: boolean;
  checkedAt?: string;
  notes?: string;
  publishedAt?: string;
  canInstall: boolean;
}
