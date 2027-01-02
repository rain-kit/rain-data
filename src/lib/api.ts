import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { tm } from "./i18n";
import type { BinaryEncoding } from "./tools";
import type {
  ApiErrorBody,
  ApplyResult,
  BinFile,
  EditImpact,
  Mutation,
  ServerCluster,
  ServerFileFormat,
  ServerImportReq,
  ServerImportResult,
  ServerStorage,
  CallReq,
  Cell,
  CellReq,
  ColumnInfo,
  DataCompareReq,
  DataCompareResult,
  DataExecReq,
  DataRowsPage,
  DataRunEvent,
  DataRunResult,
  DataScriptPreview,
  DataSyncOp,
  DataTableProgress,
  ConnExportResult,
  ConnImportResult,
  ConnView,
  DbGroup,
  DatabaseInfo,
  DatabaseOptions,
  DbKind,
  DbObject,
  DesignInfo,
  DesignReq,
  DumpProgress,
  DumpReq,
  DumpResult,
  EditReq,
  RowsReq,
  KindInfo,
  KeyImportReq,
  Grid,
  ImportConnResult,
  ImportPreview,
  ImportProgress,
  ImportReq,
  ImportResult,
  RunFileProgress,
  RunFileReq,
  RunFileResult,
  SourceOptions,
  Variable,
  SlowEntry,
  ExportFormat,
  FontFamily,
  ExportReq,
  ExportResult,
  HistoryEntry,
  HostKeyPrompt,
  LintDiagnostic,
  LintReq,
  Maintain,
  MaintainResult,
  ObjectKind,
  ObjectReq,
  ObjRef,
  Plan,
  Profile,
  ProfileGroup,
  RunLog,
  RoutineDef,
  RoutineReq,
  RoutineSaveResult,
  RunResult,
  SavedQuery,
  SavedQueryInfo,
  SqlFile,
  TableDef,
  TableMap,
  TableStat,
  TableMeta,
  TransferEvent,
  TransferMapReq,
  TransferReq,
  TransferResult,
  OpenInfo,
  PageReq,
  PageResult,
  ProxyInput,
  BulkOpts,
  QueryEvent,
  Relation,
  SaveConnReq,
  Settings,
  SettingsInput,
  Stmt,
  TabInfo,
  TestResult,
  TnsNames,
  UpdateInfo,
  ViewDef,
  ViewReq,
  DropUserPlan,
  JobDetail,
  JobInfo,
  JobItem,
  JobOp,
  JobReq,
  JobRun,
  Pdb,
  DropUserReq,
  UserDef,
  UserInfo,
  UserItem,
  UserReq,
  SchemaCompareReq,
  SchemaCompareResult,
  SchemaObjectSelection,
  SchemaPlanResult,
  SchemaReadProgress,
  SchemaRunEvent,
  SchemaRunReq,
  SchemaRunResult,
  SequenceDef,
  SnapshotInfo,
  SshKey,
  SshProfile,
  SshView,
  SyncStep,
  TransferEndpoint,
} from "./types";

/** 后端命令失败时返回 { code, i18n, params }，见 src-tauri/src/error.rs。 */
export type ApiError = ApiErrorBody;

/** 前端要区别处理的错误码，与 src-tauri/src/error.rs 一致。 */
export const ErrorCode = {
  connPasswordRequired: 100005,
  dbConnectFailed: 300001,
  sessionNotFound: 300002,
  sessionBusy: 400003,
  connFilePasswordWrong: 700006,
  kvKeyExists: 900001,
  kvKeyNotFound: 900002,
  kvKeyChanged: 900003,
  kvCommandUnsupported: 900005,
  kvCancelled: 900006,
  savedQueryExists: 400007,
  savedQueryNotFound: 400008,
  txFailed: 400010,
  editPartial: 500009,
  httpCancelled: 1100002,
} as const;

export const errorCode = (e: unknown) => (e && typeof e === "object" && "code" in e ? (e as ApiError).code : undefined);

export function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "i18n" in e) return tm(e as ApiError);
  if (e instanceof Error) return e.message;
  return String(e);
}

export const settingsApi = {
  get: () => invoke<Settings>("settings_get"),
  save: (input: SettingsInput) => invoke<Settings>("settings_save", { input }),
  saveProxy: (input: ProxyInput) => invoke<Settings>("proxy_save", { input }),
  /** 经代理连接 github.com，返回耗时（毫秒）。 */
  testProxy: (input: ProxyInput) => invoke<number>("proxy_test", { input }),
  /** 本机安装的字体，按族名排序。 */
  fonts: () => invoke<FontFamily[]>("font_list"),
  /** 用系统浏览器打开 http / https 链接。 */
  openUrl: (url: string) => invoke<void>("open_url", { url }),
};

export const sshApi = {
  list: () => invoke<SshView[]>("ssh_list"),
  /** ID 为空时新建；密码留空表示保持原值。已经打开的连接重新打开后才用新的配置。 */
  save: (profile: SshProfile) => invoke<SshView>("ssh_save", { profile }),
  /** 还有连接在用时失败。 */
  remove: (id: string) => invoke<void>("ssh_delete", { id }),
  /** 登录一次 SSH 服务器（有跳板机时逐级登录），返回耗时（毫秒）。 */
  test: (profile: SshProfile) => invoke<number>("ssh_test", { profile }),
};

export const keyApi = {
  list: () => invoke<SshKey[]>("key_list"),
  /** 同一个私钥已经导入过时失败。 */
  import: (req: KeyImportReq) => invoke<SshKey>("key_import", { req }),
  rename: (id: string, name: string) => invoke<SshKey>("key_rename", { id, name }),
  /** 还有 SSH 配置在用时失败。 */
  remove: (id: string) => invoke<void>("key_delete", { id }),
  /** 选择私钥文件并读出内容（name 是不含扩展名的文件名），取消时返回 null。 */
  readFile: () => invoke<{ name: string; content: string } | null>("key_read_file"),
};

export const connApi = {
  list: () => invoke<ConnView[]>("conn_list"),
  get: (id: string) => invoke<ConnView>("conn_get", { id }),
  /** 修改已有连接时，后端会关闭它已打开的会话。 */
  save: (req: SaveConnReq) => invoke<ConnView>("conn_save", { req }),
  duplicate: (id: string) => invoke<ConnView>("conn_duplicate", { id }),
  /** 连接所在的实例里的可插拔数据库，不是 CDB 时为空。 */
  containers: (id: string) => invoke<Pdb[]>("conn_containers", { id }),
  /** 用服务名打开一个 PDB 的连接：已有相同的直接返回，没有时复制原来的连接新建。 */
  forService: (id: string, service: string, name: string) => invoke<ConnView>("conn_for_service", { id, service, name }),
  remove: (id: string) => invoke<void>("conn_delete", { id }),
  reorder: (ids: string[]) => invoke<void>("conn_reorder", { ids }),
  /** 移到另一个分组（空字符串表示未分组），同时按 ids 调整顺序。 */
  move: (id: string, group: string, ids: string[]) => invoke<void>("conn_move", { id, group, ids }),
  /** 保存对象树里数据库的分组，不关闭已打开的会话。 */
  setDbGroups: (id: string, groups: DbGroup[]) => invoke<void>("conn_set_db_groups", { id, groups }),
  /** 用编辑器里尚未保存的内容测试连接。 */
  test: (req: SaveConnReq) => invoke<TestResult>("conn_test", { req }),
  /** 各种数据库的能力和可选字符集。 */
  kinds: () => invoke<KindInfo[]>("conn_kinds"),
  /** 选择 SQLite 数据库文件，取消时返回 null。 */
  pickSqliteFile: () => invoke<string | null>("pick_sqlite_file"),
  /** 选择位置并新建空的 SQLite 数据库文件，取消时返回 null。 */
  createSqliteFile: () => invoke<string | null>("create_sqlite_file"),
  /** 选择 Oracle Instant Client 所在的目录，取消时返回 null。 */
  pickOracleClient: () => invoke<string | null>("pick_oracle_client"),
  /** 选择 Oracle 钱包所在的目录，取消时返回 null。 */
  pickOracleWallet: () => invoke<string | null>("pick_oracle_wallet"),
  /** 选择 tnsnames.ora 并读出里面的别名，取消时返回 null。 */
  pickTnsnames: () => invoke<TnsNames | null>("pick_tnsnames"),
  /** 加载 Oracle Instant Client 并返回版本；dir 为空时由系统查找。restart 为真时这个目录要重新启动后才生效。 */
  oracleClient: (dir: string) => invoke<{ version: string; restart: boolean }>("oracle_client", { dir }),
  /** 选择 SSL 证书或证书私钥文件，取消时返回 null。 */
  pickKeyFile: (kind: "cert" | "key") => invoke<string | null>("pick_key_file", { kind }),
};

export const hostKeyApi = {
  /** 尚未回答的指纹确认请求。 */
  pending: () => invoke<HostKeyPrompt[]>("hostkey_pending"),
  answer: (requestId: string, accept: boolean) => invoke<void>("hostkey_answer", { requestId, accept }),
};

/** 打开的连接和对象树，见 src-tauri/src/service/pool.rs。 */
export const dbApi = {
  /** 不保存密码的连接第一次打开时要传 password，否则报 connPasswordRequired。 */
  open: (id: string, password?: string) => invoke<OpenInfo>("db_open", { id, password: password ?? null }),
  close: (id: string) => invoke<void>("db_close", { id }),
  /** 页面加载时调用，关掉上一次页面留下的会话。 */
  closeAll: () => invoke<void>("db_close_all"),
  /** 释放连在这个数据库上的会话，连接保持打开。 */
  closeDatabase: (id: string, database: string) => invoke<void>("db_close_database", { id, database }),
  /** 延迟（微秒）；会话都在使用中时为 null。 */
  ping: (id: string) => invoke<number | null>("db_ping", { id }),
  databases: (id: string) => invoke<string[]>("db_databases", { id }),
  schemas: (id: string, database: string) => invoke<string[]>("db_schemas", { id, database }),
  objects: (id: string, database: string, schema: string) => invoke<DbObject[]>("db_objects", { id, database, schema }),
  /** objects 为了快没有带上的表注释：[表名, 注释]，只有有注释的表。 */
  tableComments: (id: string, database: string, schema: string) =>
    invoke<[string, string][]>("db_table_comments", { id, database, schema }),
  /** 快速打开用的表和视图；databases 是 PostgreSQL 要读取的数据库，其他类型读取全部数据库。 */
  relations: (id: string, databases: string[]) => invoke<Relation[]>("db_relations", { id, databases }),
  columns: (id: string, database: string, schema: string, table: string) =>
    invoke<ColumnInfo[]>("db_columns", { id, database, schema, table }),
  /** 表的列和定位行用的键。 */
  tableMeta: (id: string, database: string, schema: string, table: string) =>
    invoke<TableMeta>("data_meta", { id, database, schema, table }),
  /** 拆分语句，返回 UTF-16 偏移。 */
  split: (kind: DbKind, sql: string) => invoke<Stmt[]>("sql_split", { kind, sql }),
  /** 读取实时语法检查用的服务器信息并缓存在后端。 */
  lintRefresh: (id: string, database: string) => invoke<void>("lint_refresh", { id, database }),
  /** 实时语法检查，只用本地缓存，不访问数据库。 */
  lint: (req: LintReq) => invoke<LintDiagnostic[]>("sql_lint", { req }),
  /** 对象列表页：表和视图的行数、大小等。 */
  tableStats: (id: string, database: string, schema: string) => invoke<TableStat[]>("db_table_stats", { id, database, schema }),
  /** 信息面板：一张表或视图的统计信息，不存在时为 null。 */
  tableStat: (id: string, database: string, schema: string, table: string) =>
    invoke<TableStat | null>("db_table_stat", { id, database, schema, table }),
  /** 信息面板：数据库的属性，schema 不为空时是模式的属性。 */
  databaseInfo: (id: string, database: string, schema: string) => invoke<DatabaseInfo>("db_database_info", { id, database, schema }),
  ddl: (id: string, database: string, schema: string, obj: ObjRef) => invoke<string>("db_ddl", { id, database, schema, obj }),
};

/** 对象管理，见 src-tauri/src/service/object.rs。 */
export const objectApi = {
  /** 新建数据库时可选的字符集和排序规则。 */
  databaseOptions: (id: string) => invoke<DatabaseOptions>("db_database_options", { id }),
  /** 要执行的语句，确认前预览。 */
  sql: (id: string, req: ObjectReq) => invoke<string[]>("object_sql", { id, req }),
  /** 序列现在的选项，修改前读取。 */
  sequence: (id: string, database: string, schema: string, name: string) => invoke<SequenceDef>("sequence_load", { id, database, schema, name }),
  /** 在临时会话上执行，多条语句时放在一个事务里（MySQL 除外）。 */
  run: (id: string, req: ObjectReq) => invoke<RunResult>("object_run", { id, req }),
  maintain: (id: string, database: string, tables: string[], op: Maintain) =>
    invoke<MaintainResult>("table_maintain", { id, database, tables, op }),
};

/** 表设计器，见 src-tauri/src/service/design.rs。 */
export const designApi = {
  load: (id: string, database: string, schema: string, table: string) => invoke<TableDef>("design_load", { id, database, schema, table }),
  info: (id: string, database: string) => invoke<DesignInfo>("design_info", { id, database }),
  /** 保存要执行的语句，没有修改时为空。 */
  sql: (id: string, req: DesignReq) => invoke<string[]>("design_sql", { id, req }),
  save: (id: string, req: DesignReq) => invoke<RunResult>("design_save", { id, req }),
};

/** 视图编辑，见 src-tauri/src/service/view.rs。 */
export const viewApi = {
  load: (id: string, database: string, schema: string, name: string) => invoke<ViewDef>("view_load", { id, database, schema, name }),
  /** 保存要执行的语句，没有修改时为空。 */
  sql: (id: string, req: ViewReq) => invoke<string[]>("view_sql", { id, req }),
  save: (id: string, req: ViewReq) => invoke<RunResult>("view_save", { id, req }),
};

/** 用户和权限，见 src-tauri/src/service/user.rs。 */
export const userApi = {
  info: (id: string) => invoke<UserInfo>("user_info", { id }),
  list: (id: string) => invoke<UserItem[]>("user_list", { id }),
  /** database 为空时读连接默认库里的表授权。 */
  load: (id: string, database: string, name: string, host: string) => invoke<UserDef>("user_load", { id, database, name, host }),
  /** 重新建出这个账户的语句，能读到时带上密码的摘要。 */
  script: (id: string, database: string, name: string, host: string) => invoke<string[]>("user_script", { id, database, name, host }),
  /** 预览要执行的语句，密码显示成星号；没有修改时为空。 */
  sql: (id: string, req: UserReq) => invoke<string[]>("user_sql", { id, req }),
  save: (id: string, req: UserReq) => invoke<RunResult>("user_save", { id, req }),
  /** 删除时要执行的语句。 */
  dropSql: (id: string, req: DropUserReq) => invoke<DropUserPlan>("user_drop_sql", { id, req }),
  drop: (id: string, req: DropUserReq) => invoke<void>("user_drop", { id, req }),
};

/** 定时作业，见 src-tauri/src/service/job.rs。 */
export const jobApi = {
  info: (id: string) => invoke<JobInfo>("job_info", { id }),
  list: (id: string) => invoke<JobItem[]>("job_list", { id }),
  load: (id: string, owner: string, name: string) => invoke<JobDetail>("job_load", { id, owner, name }),
  /** 正在运行的和最近的运行记录，新的在前。 */
  runs: (id: string, owner: string, name: string) => invoke<JobRun[]>("job_runs", { id, owner, name }),
  /** 要执行的语句；没有修改时 edited 为 false，sql 是新建这个作业的语句。 */
  sql: (req: JobReq) => invoke<{ sql: string; edited: boolean }>("job_sql", { req }),
  save: (id: string, req: JobReq) => invoke<RunResult>("job_save", { id, req }),
  op: (id: string, owner: string, name: string, op: JobOp) => invoke<void>("job_op", { id, owner, name, op }),
};

/** 函数、存储过程和事件，见 src-tauri/src/service/routine.rs。 */
export const routineApi = {
  load: (id: string, database: string, schema: string, obj: ObjRef) => invoke<RoutineDef>("routine_load", { id, database, schema, obj }),
  /** table 是新建触发器所属的表。 */
  template: (id: string, database: string, schema: string, kind: ObjectKind, table?: string) =>
    invoke<string>("routine_template", { id, database, schema, kind, table }),
  /** 出错时 position 是源码里的 UTF-16 偏移。 */
  save: (id: string, req: RoutineReq) => invoke<RoutineSaveResult>("routine_save", { id, req }),
  /** 填好参数的调用语句。 */
  call: (id: string, req: CallReq) => invoke<string>("routine_call", { id, req }),
};

/** 查询标签和表数据标签各自独占的会话，见 src-tauri/src/service/query.rs。 */
export const tabApi = {
  /** 提交前数出每处修改影响的行数，只返回不是正好一行的（caps.mutations）。 */
  impact: (id: string, req: EditReq) => invoke<EditImpact[]>("edit_impact", { id, req }),
  open: (connId: string, database: string) => invoke<TabInfo>("tab_open", { connId, database }),
  use: (id: string, database: string) => invoke<void>("tab_use", { id, database }),
  close: (id: string) => invoke<void>("tab_close", { id }),
  /**
   * 执行 sql，结果从 onEvent 推出，finished 一定是最后一条。base 是 sql 在编辑器里的起始偏移。
   * manual 为手动提交：没有事务时先开始事务。bulk 为批量执行：只推送进度、出错的语句和汇总。
   * 每处理完一批 rows 要调用 ack，否则后端发出几批未确认的结果后会暂停。
   */
  run: (id: string, sql: string, base: number, manual: boolean, bulk: BulkOpts | null, onEvent: (e: QueryEvent) => void) => {
    const channel = new Channel<QueryEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("query_run", { id, sql, base, manual, bulk, channel });
  },
  ack: (id: string) => invoke<void>("query_ack", { id }),
  cancel: (id: string) => invoke<void>("query_cancel", { id }),
  /** 提交（commit 为 true）或回滚会话上的事务。 */
  endTx: (id: string, commit: boolean) => invoke<void>("tx_end", { id, commit }),
  page: (id: string, req: PageReq) => invoke<PageResult>("data_page", { id, req }),
  /** 执行一条查询，最多取 limit 行；出错时 position 是 sql 里的 UTF-16 偏移。 */
  preview: (id: string, sql: string, limit: number) => invoke<PageResult>("query_preview", { id, sql, limit }),
  /** 一条语句的执行计划，base 是 sql 在编辑器里的起始偏移。 */
  explain: (id: string, sql: string, base: number) => invoke<Plan>("query_explain", { id, sql, base }),
  /** 按筛选条件统计行数，sql 是执行的 SELECT COUNT(*) 语句。 */
  count: (id: string, req: PageReq) => invoke<{ count: number; sql: string }>("data_count", { id, req }),
  /** 预览暂存修改对应的语句，执行顺序为删除、修改、新增。 */
  editSql: (id: string, req: EditReq) => invoke<string[]>("data_sql", { id, req }),
  /** 在一个事务里提交，修改和删除没有正好影响一行时整体回滚。 */
  apply: (id: string, req: EditReq, manual = false) => invoke<ApplyResult>("data_apply", { id, req, manual }),
  /** 按键重新读取几行，找不到的行为 null。 */
  rows: (id: string, req: RowsReq) => invoke<(Cell[] | null)[]>("data_rows", { id, req }),
  /** 读取单元格，二进制值带开头 limit 字节的十六进制。 */
  cell: (id: string, req: CellReq, limit: number) => invoke<Cell>("data_cell", { id, req, limit }),
  /** 把单元格的完整内容保存到文件，name 是建议的文件名；返回保存的路径，取消时返回 null。 */
  saveCell: (id: string, req: CellReq, name: string) => invoke<string | null>("data_cell_save", { id, req, name }),
};

/** 查询历史和 SQL 文件，见 src-tauri/src/commands/file.rs。 */
export const fileApi = {
  /** 最新的在前，connId 为空时返回全部连接的。 */
  history: (connId: string, query: string, limit = 200) => invoke<HistoryEntry[]>("history_list", { connId, query, limit }),
  clearHistory: (connId: string) => invoke<void>("history_clear", { connId }),
  /** 选择并读取 SQL 文件，取消时返回 null。 */
  openSql: () => invoke<SqlFile | null>("sql_file_open"),
  readSql: (path: string) => invoke<SqlFile>("sql_file_read", { path }),
  /** path 为空时先选择位置（name 是建议的文件名），返回保存的路径，取消时返回 null。 */
  saveSql: (path: string | null, name: string, content: string) => invoke<string | null>("sql_file_save", { path, name, content }),
  /** 保存的查询，见 src/lib/savedQueries.ts。 */
  savedQueries: (connId: string) => invoke<SavedQueryInfo[]>("saved_query_list", { connId }),
  savedQuery: (id: string) => invoke<SavedQuery>("saved_query_get", { id }),
  /** id 为空时在 connId、database 下新建；已有的查询只改名称和 SQL。 */
  saveQuery: (query: Omit<SavedQuery, "updatedAt">) => invoke<SavedQueryInfo>("saved_query_save", { query: { ...query, updatedAt: 0 } }),
  renameQuery: (id: string, name: string) => invoke<SavedQueryInfo>("saved_query_rename", { id, name }),
  deleteQuery: (id: string) => invoke<void>("saved_query_delete", { id }),
  /** 选择位置保存文本，name 是建议的文件名；返回保存的路径，取消时返回 null。 */
  saveText: (name: string, content: string) => invoke<string | null>("text_file_save", { name, content }),
  /** 与 saveText 相同，内容是字节。 */
  saveBytes: (name: string, data: Uint8Array) => invoke<string | null>("bytes_file_save", { name, data: Array.from(data) }),
  /** 选择要载入到单元格的文件，取消时返回 null。 */
  pickBinary: () => invoke<BinFile | null>("bin_file_pick"),
  /** 选择导出位置，取消时返回 null。 */
  exportPick: (name: string, format: ExportFormat) => invoke<string | null>("export_pick", { name, format }),
  /** 由服务器转换格式时选择保存位置。 */
  serverExportPick: (name: string, ext: ServerFileFormat) => invoke<string | null>("server_export_pick", { name, ext }),
  /** 在标签会话上导出，onProgress 收到已写入的行数，由服务器转换格式时是字节数；用 tabApi.cancel 停止。 */
  exportRun: (id: string, req: ExportReq, onProgress: (rows: number) => void) => {
    const channel = new Channel<number>();
    channel.onmessage = onProgress;
    return invoke<ExportResult>("export_run", { id, req, channel });
  },
};

function channel<T>(fn: (p: T) => void) {
  const c = new Channel<T>();
  c.onmessage = fn;
  return c;
}

/** 运行 SQL 文件、转储、导入向导：task 是前端生成的任务 ID，用 cancel(task) 停止。见 src-tauri/src/commands/transfer.rs。 */
export const transferApi = {
  newTask: () => crypto.randomUUID(),
  cancel: (task: string) => invoke<void>("task_cancel", { task }),
  pickRunFile: () => invoke<string | null>("run_file_pick"),
  runFile: (task: string, req: RunFileReq, onProgress: (p: RunFileProgress) => void) =>
    invoke<RunFileResult>("run_file", { task, req, channel: channel(onProgress) }),
  pickDump: (name: string) => invoke<string | null>("dump_pick", { name }),
  dump: (task: string, req: DumpReq, onProgress: (p: DumpProgress) => void) =>
    invoke<DumpResult>("dump_run", { task, req, channel: channel(onProgress) }),
  pickServerImport: () => invoke<string | null>("server_import_pick"),
  /** 文件原样发给服务器解析，进度是已发送和总共的字节数（caps.serverFormats）。 */
  serverImport: (task: string, req: ServerImportReq, onProgress: (p: { bytes: number; total: number }) => void) =>
    invoke<ServerImportResult>("server_import", { task, req, channel: channel(onProgress) }),
  pickImport: () => invoke<string | null>("import_pick"),
  preview: (path: string, source: SourceOptions, kind: DbKind) => invoke<ImportPreview>("import_preview", { path, source, kind }),
  import: (task: string, req: ImportReq, onProgress: (p: ImportProgress) => void) =>
    invoke<ImportResult>("import_run", { task, req, channel: channel(onProgress) }),
};

/** 数据传输，见 src-tauri/src/commands/sync.rs。 */
export const syncApi = {
  /** 表的字段映射：目标类型、是否精确对应、转换时会去掉的内容。 */
  map: (req: TransferMapReq) => invoke<TableMap[]>("transfer_map", { req }),
  run: (task: string, req: TransferReq, onEvent: (e: TransferEvent) => void) =>
    invoke<TransferResult>("transfer_run", { task, req, channel: channel(onEvent) }),
  /** 选择目标 SQL 文件的位置，取消时返回 null。 */
  pickFile: (name: string) => invoke<string | null>("transfer_pick_file", { name }),
  /** 保存日志文本，返回保存的路径，取消时返回 null。 */
  saveLog: (name: string, content: string) => invoke<string | null>("transfer_log_save", { name, content }),
};

/** 结构同步：比较、生成脚本、执行，以及结构快照。见 src-tauri/src/commands/sync.rs。 */
export const schemaSyncApi = {
  compare: (task: string, req: SchemaCompareReq, onProgress: (p: SchemaReadProgress) => void) =>
    invoke<SchemaCompareResult>("schema_compare", { task, req, channel: channel(onProgress) }),
  /** 按勾选的对象与表内细项生成同步计划与脚本。 */
  plan: (id: string, selections: SchemaObjectSelection[]) =>
    invoke<SchemaPlanResult>("schema_plan", { id, selections }),
  /** 释放结构比较缓存。 */
  close: (id: string) => invoke<void>("schema_sync_close", { id }),
  /** 把选中对象的语句排好顺序拼成脚本，没有语句时返回空字符串。 */
  script: (target: TransferEndpoint, steps: SyncStep[]) => invoke<string>("schema_script", { target, steps }),
  run: (task: string, req: SchemaRunReq, onEvent: (e: SchemaRunEvent) => void) =>
    invoke<SchemaRunResult>("schema_sync_run", { task, req, channel: channel(onEvent) }),
  /** 选择快照的保存位置，取消时返回 null。 */
  pickSnapshotSave: (name: string) => invoke<string | null>("schema_snapshot_pick_save", { name }),
  /** 选择快照文件，取消时返回 null。 */
  pickSnapshot: () => invoke<SnapshotInfo | null>("schema_snapshot_pick_open"),
  snapshotInfo: (path: string) => invoke<SnapshotInfo>("schema_snapshot_info", { path }),
  /** 读取结构保存为快照，停止时返回 null。 */
  saveSnapshot: (task: string, req: TransferEndpoint & { path: string }, onProgress: (p: SchemaReadProgress) => void) =>
    invoke<SnapshotInfo | null>("schema_snapshot_save", { task, req, channel: channel(onProgress) }),
};

/** 数据同步：比较、查看明细、生成脚本、执行。见 src-tauri/src/commands/sync.rs。 */
export const dataSyncApi = {
  /** task 同时作为比较结果的 ID。 */
  compare: (task: string, req: DataCompareReq, onProgress: (p: DataTableProgress) => void) =>
    invoke<DataCompareResult>("data_sync_compare", { task, req, channel: channel(onProgress) }),
  rows: (id: string, table: number, op: DataSyncOp, offset: number, limit: number) =>
    invoke<DataRowsPage>("data_sync_rows", { id, table, op, offset, limit }),
  /** 预览语句，太长时只有开头部分。 */
  script: (id: string, req: DataExecReq) => invoke<DataScriptPreview>("data_sync_script", { id, req }),
  /** 选择脚本的保存位置，取消时返回 null。 */
  pickScript: (name: string) => invoke<string | null>("data_sync_pick_script", { name }),
  saveScript: (id: string, req: DataExecReq, path: string) => invoke<void>("data_sync_script_save", { id, req, path }),
  run: (task: string, id: string, req: DataExecReq, onEvent: (e: DataRunEvent) => void) =>
    invoke<DataRunResult>("data_sync_run", { task, id, req, channel: channel(onEvent) }),
  /** 释放比较结果和它的临时文件。 */
  close: (id: string) => invoke<void>("data_sync_close", { id }),
};

const profileListeners = new Set<() => void>();
const profilesChanged = () => profileListeners.forEach((fn) => fn());

const runLogListeners = new Set<() => void>();
const runLogsChanged = () => runLogListeners.forEach((fn) => fn());

/** 数据传输、结构同步、数据同步的运行记录，最多保留最近 100 条。 */
export const runLogApi = {
  list: () => invoke<RunLog[]>("run_log_list"),
  get: (id: string) => invoke<RunLog>("run_log_get", { id }),
  /** 追加一条。失败时调用方自己提示，不在这里吞掉。 */
  add: (record: Omit<RunLog, "id">) => invoke<RunLog>("run_log_add", { record }).finally(runLogsChanged),
  clear: () => invoke<void>("run_log_clear").finally(runLogsChanged),
  onChanged: (fn: () => void) => {
    runLogListeners.add(fn);
    return () => {
      runLogListeners.delete(fn);
    };
  },
};

/** 保存的配置。 */
export const profileApi = {
  list: <T,>(kind: Profile["kind"]) => invoke<Profile<T>[]>("profile_list", { kind }),
  /** 三种工具的全部配置，按拖动排好的顺序。 */
  listAll: () => invoke<Profile[]>("profile_list", { kind: "" }),
  /** id 为空时新建，排到最后；返回保存后的配置。 */
  save: <T,>(profile: Profile<T>) => invoke<Profile<T>>("profile_save", { profile }).finally(profilesChanged),
  remove: (id: string) => invoke<void>("profile_delete", { id }).finally(profilesChanged),
  /** 按 items 的先后调整顺序，并放进各自的分组（空为不分组）。 */
  reorder: (items: { id: string; group: string }[]) => invoke<void>("profile_reorder", { items }).finally(profilesChanged),
  /** 三种工具的全部分组，按排好的顺序。 */
  groups: () => invoke<ProfileGroup[]>("profile_groups", { kind: "" }),
  /** id 为空时新建，排到最后；否则重命名。 */
  saveGroup: (group: ProfileGroup) => invoke<ProfileGroup>("profile_group_save", { group }).finally(profilesChanged),
  /** 删除分组，里面的配置改为不分组。 */
  removeGroup: (id: string) => invoke<void>("profile_group_delete", { id }).finally(profilesChanged),
  reorderGroups: (ids: string[]) => invoke<void>("profile_group_reorder", { ids }).finally(profilesChanged),
  /** 保存、删除配置或修改分组后通知，返回取消订阅的函数。 */
  onChanged: (fn: () => void) => {
    profileListeners.add(fn);
    return () => {
      profileListeners.delete(fn);
    };
  },
};

/** 服务器监控，见 src-tauri/src/commands/db.rs。 */
export const serverApi = {
  /** 后台变更，database、table 为空时列出全部（caps.mutations）。 */
  mutations: (id: string, database = "", table = "") => invoke<Mutation[]>("mutation_list", { id, database, table }),
  killMutation: (id: string, m: Pick<Mutation, "database" | "table" | "id">) =>
    invoke<void>("mutation_kill", { id, database: m.database, table: m.table, mutation: m.id }),
  storage: (id: string) => invoke<ServerStorage>("server_storage", { id }),
  cluster: (id: string) => invoke<ServerCluster>("server_cluster", { id }),
  processes: (id: string) => invoke<Grid>("server_processes", { id }),
  /** queryOnly 时只中断正在执行的语句，连接保留。 */
  /** pid 是进程列表第一列的值。 */
  kill: (id: string, pid: string, queryOnly: boolean) => invoke<void>("server_kill", { id, pid, queryOnly }),
  variables: (id: string, status: boolean, global: boolean) => invoke<Variable[]>("server_variables", { id, status, global }),
  /** 修改服务器变量（caps.variableEdit）。 */
  setVariable: (id: string, name: string, value: string) => invoke<void>("server_set_variable", { id, name, value }),
  /** 慢查询日志，最新的在前（caps.slowlog）。 */
  slowlog: (id: string, count: number) => invoke<SlowEntry[]>("server_slowlog", { id, count }),
  slowlogReset: (id: string) => invoke<void>("server_slowlog_reset", { id }),
  /** 集群节点；不是集群时为 null。 */
  clusterNodes: (id: string) => invoke<Grid | null>("server_cluster_nodes", { id }),
};

/** 导入导出连接，见 src-tauri/src/commands/conn.rs。 */
export const connFileApi = {
  /** 选择保存位置并导出，ids 为空时导出全部连接和设置；密码用 password 加密。取消时返回 null。 */
  exportTo: (ids: string[], password: string) => invoke<ConnExportResult | null>("conn_export", { ids, password }),
  /** 选择本应用导出的文件并检查格式，取消时返回 null。 */
  pickImport: () => invoke<string | null>("conn_import_pick"),
  /** 导入 pickImport 选好的文件，文件里带有设置时一并替换。 */
  importFrom: (path: string, password: string) => invoke<ConnImportResult>("conn_import", { path, password }),
  /** 选择 Navicat 导出的 .ncx 文件并导入，取消时返回 null。 */
  importNavicat: () => invoke<ImportConnResult | null>("conn_import_navicat"),
  /** 选择 DBeaver 的 data-sources.json 并导入（同目录有凭据文件时带上密码），取消时返回 null。 */
  importDbeaver: () => invoke<ImportConnResult | null>("conn_import_dbeaver"),
  /** 选择 Another Redis Desktop Manager 导出的 .ano 文件并导入，取消时返回 null。 */
  importArdm: () => invoke<ImportConnResult | null>("conn_import_ardm"),
};

export interface HttpHeader {
  name: string;
  value: string;
}

export interface HttpReq {
  method: string;
  url: string;
  headers: HttpHeader[];
  body: string;
  timeoutSecs: number;
  followRedirects: boolean;
}

export interface HttpResult {
  status: number;
  statusText: string;
  url: string;
  requestHeaders: HttpHeader[];
  headers: HttpHeader[];
  body: string;
  binary: boolean;
  truncated: boolean;
  size: number;
  elapsedMs: number;
}

export interface WsConnectReq {
  url: string;
  headers: HttpHeader[];
  protocol: string;
  timeoutSecs: number;
}

export interface WsConnectResult {
  id: number;
  url: string;
  status: number;
  statusText: string;
  protocol: string;
  requestHeaders: HttpHeader[];
  headers: HttpHeader[];
  elapsedMs: number;
}

export interface WsSendReq {
  kind: "text" | "binary" | "ping";
  data: string;
}

export interface WsEvent {
  id: number;
  kind: string;
  data: string;
  binary: boolean;
  size: number;
  truncated: boolean;
  code?: number;
  reason?: string;
}

export type AesMode = "cbc" | "ecb" | "ctr" | "gcm";
export type AesPadding = "pkcs7" | "zero" | "none";

export interface AesReq {
  decrypt: boolean;
  mode: AesMode;
  padding: AesPadding;
  key: string;
  keyEncoding: BinaryEncoding;
  iv: string;
  ivEncoding: BinaryEncoding;
  aad: string;
  input: string;
  plainEncoding: BinaryEncoding;
  cipherEncoding: BinaryEncoding;
}

export type RsaOp = "encrypt" | "decrypt" | "sign" | "verify";
export type RsaPadding = "oaep" | "pss" | "pkcs1";
export type RsaHash = "sha1" | "sha256" | "sha384" | "sha512";

export interface RsaReq {
  op: RsaOp;
  key: string;
  padding: RsaPadding;
  hash: RsaHash;
  mgfHash: RsaHash;
  input: string;
  signature: string;
  plainEncoding: BinaryEncoding;
  cipherEncoding: BinaryEncoding;
}

export interface RsaResult {
  output: string;
  /** 验签的结果，其他操作为 null。 */
  valid: boolean | null;
}

/** 工具窗口里由后端完成的部分：HTTP / WebSocket 请求和加解密。 */
export const toolApi = {
  aes: (req: AesReq) => invoke<string>("crypto_aes", { req }),
  rsa: (req: RsaReq) => invoke<RsaResult>("crypto_rsa", { req }),
  request: (req: HttpReq) => invoke<HttpResult>("http_request", { req }),
  cancel: () => invoke<void>("http_cancel"),
  wsConnect: (req: WsConnectReq) => invoke<WsConnectResult>("ws_connect", { req }),
  wsSend: (req: WsSendReq) => invoke<void>("ws_send", { req }),
  wsDisconnect: () => invoke<void>("ws_disconnect"),
};

export const updateApi = {
  status: () => invoke<UpdateInfo>("update_status"),
  /** proxy 为 true 时经设置里的默认代理访问 GitHub，否则直接访问。 */
  check: (proxy = false) => invoke<UpdateInfo>("update_check", { proxy }),
  /** 下载并安装，成功后程序会重启，不会正常返回。 */
  install: (proxy = false) => invoke<void>("update_install", { proxy }),
  openReleasePage: () => invoke<void>("open_release_page"),
};

/** 后端推送的事件，见 src-tauri/src/events.rs。 */
export const events = {
  onConnChanged: (fn: () => void) => sub<null>("conn:changed", () => fn()),
  /** SSH 配置新建、修改或删除，导入连接时也可能新建。 */
  onSshChanged: (fn: () => void) => sub<null>("ssh:changed", () => fn()),
  onKeysChanged: (fn: () => void) => sub<null>("keys:changed", () => fn()),
  /** 导入的文件带有设置，已经替换。 */
  onSettingsChanged: (fn: () => void) => sub<null>("settings:changed", () => fn()),
  onUpdate: (fn: (u: UpdateInfo) => void) => sub<UpdateInfo>("update:status", fn),
  onUpdateProgress: (fn: (p: { downloaded: number; total?: number }) => void) => sub("update:progress", fn),
  onHostKey: (fn: (p: HostKeyPrompt) => void) => sub<HostKeyPrompt>("hostkey:prompt", fn),
  /** 确认结束（已回答、超时或取消），载荷为请求 ID。 */
  onHostKeyDone: (fn: (requestId: string) => void) => sub<string>("hostkey:done", fn),
  /** macOS 菜单栏的数据管理里选了一项，载荷为页面名。 */
  onDataMenu: (fn: (page: Profile["kind"] | "runs") => void) => sub<Profile["kind"] | "runs">("menu:data", fn),
  /** 工具窗口的 WebSocket 收到消息、关闭或出错。 */
  onWsMessage: (fn: (e: WsEvent) => void) => sub<WsEvent>("ws:message", fn),
};

/** 订阅事件，返回同步的取消函数，方便在 useEffect 中直接使用。 */
function sub<T>(name: string, fn: (payload: T) => void): () => void {
  if (!isTauri()) return () => {};
  let un: UnlistenFn | undefined;
  let cancelled = false;
  listen<T>(name, (e) => fn(e.payload)).then((u) => {
    if (cancelled) u();
    else un = u;
  });
  return () => {
    cancelled = true;
    un?.();
  };
}
