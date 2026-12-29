//! 数据库驱动抽象：每种数据库实现 [`Session`]，上层按 [`DbKind`] 的能力声明决定显示哪些功能。

pub mod clickhouse;
pub mod dameng;
pub mod explain;
pub mod mssql;
pub mod mysql;
pub mod oracle;
pub mod postgres;
mod running;
pub mod sqlite;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};

use crate::core::forward::Forwarder;
use crate::core::schema::{
    DatabaseOptions, DesignInfo, ForeignKeyDef, RoutineDef, SequenceDef, TableDef, UnitError,
    UserDef, UserInfo, UserItem, ViewDef,
};
use crate::core::sql::job::{JobDetail, JobInfo, JobItem, JobRun};
pub use crate::core::sql::lint::LintInfo;

/// 结果按批推送，每批的行数。
pub const BATCH_ROWS: usize = 500;
/// 二进制值只把开头这些字节转成十六进制给前端预览。
pub const BIN_PREVIEW: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    #[default]
    Mysql,
    Postgres,
    Sqlite,
    Redis,
    Elasticsearch,
    Opensearch,
    Oracle,
    Dameng,
    /// SQL Server 和 Azure SQL Database。
    Mssql,
    Clickhouse,
}

impl DbKind {
    pub const ALL: [DbKind; 10] = [
        DbKind::Mysql,
        DbKind::Postgres,
        DbKind::Sqlite,
        DbKind::Redis,
        DbKind::Elasticsearch,
        DbKind::Opensearch,
        DbKind::Oracle,
        DbKind::Dameng,
        DbKind::Mssql,
        DbKind::Clickhouse,
    ];

    /// 连接可选的字符集，不支持选择时为空。
    pub fn charsets(self) -> &'static [&'static str] {
        match self {
            DbKind::Mysql => mysql::CHARSETS,
            _ => &[],
        }
    }
}

/// 数据模型：决定对象树、标签和右键菜单的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DataModel {
    /// 关系型数据库，用 SQL 访问，实现 [`Session`]。
    Sql,
    /// 键值数据库（Redis），实现 [`crate::core::redis::KvSession`]。
    KeyValue,
    /// 搜索引擎（Elasticsearch、OpenSearch），通过 HTTP 访问，见 [`crate::core::search`]。
    Search,
}

/// 一次请求发送多条语句时的执行方式，大量写入语句据此合并发送。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Batch {
    /// 不合并发送。
    None,
    /// 依次执行，遇到出错的语句停下，前面的已经生效；每条语句回报一个结果（MySQL）。
    Sequential,
    /// 整批在一个隐式事务里，出错时整批都不生效，语法错误时一条都不执行；出错位置按整批算（PostgreSQL）。
    Atomic,
}

/// 驱动支持的能力，界面据此显示或隐藏功能。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub model: DataModel,
    /// 用户名可以不填（Redis 6.0 之前没有用户名，之后默认用户是 default）。
    pub optional_user: bool,
    /// SSL 有 prefer 模式：服务器支持时才加密。Redis 不协商加密，只能选择加密或不加密。
    pub ssl_prefer: bool,
    /// 数据库下面还有模式一层。
    pub schemas: bool,
    /// 一条连接只能访问一个数据库，切换数据库要重新连接。
    pub database_per_session: bool,
    /// 有多个数据库可选。
    pub databases: bool,
    /// 数据库这一层其实是模式（Oracle）：界面上称为模式，不能新建和删除。
    pub databases_are_schemas: bool,
    /// 有表设计器。
    pub table_design: bool,
    /// 可以参与数据传输、数据同步和结构同步。
    pub transfer: bool,
    /// 能取消正在执行的语句。
    pub cancel: bool,
    /// 有 TRUNCATE TABLE。
    pub truncate: bool,
    /// 表维护：分析、检查、优化、修复。
    pub maintenance: bool,
    /// 表和列可以有注释。
    pub comments: bool,
    /// 列和表可以指定字符集。
    pub charset: bool,
    /// 表选项：存储引擎、自增起始值。
    pub table_options: bool,
    /// 修改表时可以调整已有列的顺序。
    pub column_order: bool,
    /// 列可以设置 ON UPDATE。
    pub on_update: bool,
    /// 有函数和存储过程。
    pub routines: bool,
    /// 函数和存储过程可以新建、修改和执行，否则只能查看定义。
    pub routine_edit: bool,
    /// 有程序包，可以查看、编辑，执行包里的过程和函数（Oracle）。
    pub packages: bool,
    /// 自定义类型列在对象里，可以查看和编辑（Oracle）。
    pub types: bool,
    /// 有同义词（Oracle）。
    pub synonyms: bool,
    /// 触发器可以新建、修改、启用和停用。
    pub trigger_edit: bool,
    /// 序列可以新建和修改。
    pub sequence_edit: bool,
    /// 有服务器监控页（变量、进程等）。
    pub monitor: bool,
    /// 有定时执行的事件（MySQL 的 `CREATE EVENT`）。
    pub events: bool,
    /// 视图的 ALGORITHM、DEFINER、SQL SECURITY 选项。
    pub view_options: bool,
    /// 视图可以加 WITH CHECK OPTION。
    pub check_option: bool,
    /// 能查看进程列表、结束进程。
    pub processes: bool,
    /// 能查看服务器状态。
    pub server_status: bool,
    /// 变量和状态分会话和全局两种范围。
    pub variable_scope: bool,
    /// 能在服务器监控页修改变量（Redis 的 `CONFIG SET`）。
    pub variable_edit: bool,
    /// 有慢查询日志可以查看和清空（Redis 的 `SLOWLOG`）。
    pub slowlog: bool,
    /// 连接时可以设置会话的时区。
    pub time_zone: bool,
    /// 能管理用户、角色和权限。
    pub users: bool,
    /// 有定时作业（Oracle 的 `DBMS_SCHEDULER`）。
    pub jobs: bool,
    /// 一个实例里可以有多个可插拔数据库，各用自己的服务名连接（Oracle 的 PDB）。
    pub containers: bool,
    /// 一次请求能不能发送多条语句，以及出错时这一批的结果。
    pub batch: Batch,
    /// 事务里有语句出错后，整个事务只能回滚（PostgreSQL）；出错后还要继续时用保存点隔开。
    pub error_aborts_tx: bool,
    /// 有事务，可以手动提交。没有时每条语句单独生效（ClickHouse）。
    pub transactions: bool,
    /// 修改和删除是在后台进行的变更，主键也不保证唯一（ClickHouse）：表数据默认只读，打开编辑后才能改。
    pub mutations: bool,
    /// 导入导出由服务器转换格式，可以用 Parquet（ClickHouse）。
    pub server_formats: bool,
    /// 系统自带的数据库，列表里排在最后并标为系统。
    pub system_databases: &'static [&'static str],
}

impl DbKind {
    pub fn default_port(self) -> u16 {
        match self {
            DbKind::Mysql => 3306,
            DbKind::Postgres => 5432,
            DbKind::Sqlite => 0,
            DbKind::Redis => 6379,
            DbKind::Elasticsearch | DbKind::Opensearch => 9200,
            DbKind::Oracle => 1521,
            DbKind::Dameng => 5236,
            DbKind::Mssql => 1433,
            // HTTP 接口；HTTPS 默认是 8443，见 [`DbKind::tls_port`]。
            DbKind::Clickhouse => 8123,
        }
    }

    /// 加密连接用另一个默认端口时返回它。
    pub fn tls_port(self) -> Option<u16> {
        (self == DbKind::Clickhouse).then_some(8443)
    }

    /// 用 PL/SQL 的写法：例程、包、匿名块以单独一行的 `/` 结尾，没加引号的名称转成大写。
    pub fn plsql(self) -> bool {
        matches!(self, DbKind::Oracle | DbKind::Dameng)
    }

    /// 连接的是数据库文件，不需要主机、端口和用户。
    pub fn is_file(self) -> bool {
        self == DbKind::Sqlite
    }

    pub fn caps(self) -> Capabilities {
        match self {
            DbKind::Mysql => Capabilities {
                model: DataModel::Sql,
                optional_user: false,
                ssl_prefer: true,
                schemas: false,
                database_per_session: false,
                databases: true,
                databases_are_schemas: false,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: true,
                maintenance: true,
                comments: true,
                charset: true,
                table_options: true,
                column_order: true,
                on_update: true,
                routines: true,
                routine_edit: true,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: true,
                view_options: true,
                check_option: true,
                processes: true,
                server_status: true,
                variable_scope: true,
                variable_edit: false,
                slowlog: false,
                time_zone: true,
                users: true,
                jobs: false,
                containers: false,
                batch: Batch::Sequential,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &["information_schema", "mysql", "performance_schema", "sys"],
            },
            DbKind::Postgres => Capabilities {
                model: DataModel::Sql,
                optional_user: false,
                ssl_prefer: true,
                schemas: true,
                database_per_session: true,
                databases: true,
                databases_are_schemas: false,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: true,
                maintenance: false,
                comments: true,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: true,
                routine_edit: true,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: false,
                view_options: false,
                check_option: true,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: true,
                users: true,
                jobs: false,
                containers: false,
                batch: Batch::Atomic,
                error_aborts_tx: true,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &["postgres"],
            },
            DbKind::Sqlite => Capabilities {
                model: DataModel::Sql,
                optional_user: false,
                ssl_prefer: true,
                schemas: false,
                database_per_session: false,
                databases: false,
                databases_are_schemas: false,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: false,
                maintenance: false,
                comments: false,
                charset: false,
                table_options: false,
                column_order: true,
                on_update: false,
                routines: false,
                routine_edit: false,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: false,
                view_options: false,
                check_option: false,
                processes: false,
                server_status: false,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: false,
                users: false,
                jobs: false,
                containers: false,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &[],
            },
            DbKind::Redis => Capabilities {
                model: DataModel::KeyValue,
                optional_user: true,
                ssl_prefer: false,
                schemas: false,
                database_per_session: false,
                databases: true,
                databases_are_schemas: false,
                table_design: false,
                transfer: false,
                cancel: true,
                truncate: false,
                maintenance: false,
                comments: false,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: false,
                routine_edit: false,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: false,
                view_options: false,
                check_option: false,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: true,
                slowlog: true,
                time_zone: false,
                users: false,
                jobs: false,
                containers: false,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &[],
            },
            DbKind::Elasticsearch | DbKind::Opensearch => Capabilities {
                model: DataModel::Search,
                optional_user: true,
                ssl_prefer: false,
                schemas: false,
                database_per_session: false,
                databases: false,
                databases_are_schemas: false,
                table_design: false,
                transfer: false,
                cancel: true,
                truncate: false,
                maintenance: false,
                comments: false,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: false,
                routine_edit: false,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: false,
                view_options: false,
                check_option: false,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: false,
                users: false,
                jobs: false,
                containers: false,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &[],
            },
            DbKind::Oracle => Capabilities {
                model: DataModel::Sql,
                optional_user: false,
                ssl_prefer: false,
                schemas: false,
                database_per_session: false,
                databases: true,
                databases_are_schemas: true,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: true,
                maintenance: false,
                comments: true,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: true,
                routine_edit: true,
                packages: true,
                types: true,
                synonyms: true,
                trigger_edit: true,
                sequence_edit: true,
                monitor: true,
                events: false,
                view_options: false,
                check_option: true,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: true,
                users: true,
                jobs: true,
                containers: true,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: oracle::SYSTEM_SCHEMAS,
            },
            DbKind::Dameng => Capabilities {
                model: DataModel::Sql,
                optional_user: false,
                ssl_prefer: true,
                schemas: false,
                database_per_session: false,
                databases: true,
                databases_are_schemas: true,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: true,
                maintenance: false,
                comments: true,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: true,
                routine_edit: true,
                packages: true,
                types: true,
                synonyms: true,
                trigger_edit: true,
                sequence_edit: true,
                monitor: true,
                events: false,
                view_options: false,
                check_option: true,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: true,
                users: true,
                jobs: false,
                containers: false,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: dameng::SYSTEM_SCHEMAS,
            },
            DbKind::Mssql => Capabilities {
                model: DataModel::Sql,
                // Windows 身份验证不填用户名，其他方式由 Connection::validate 检查。
                optional_user: true,
                ssl_prefer: true,
                schemas: true,
                // Azure SQL Database 不能用 USE 切换，每个数据库单独建立会话。
                database_per_session: true,
                databases: true,
                databases_are_schemas: false,
                table_design: true,
                transfer: true,
                cancel: true,
                truncate: true,
                maintenance: false,
                comments: true,
                charset: false,
                table_options: false,
                column_order: false,
                on_update: false,
                routines: true,
                routine_edit: true,
                packages: false,
                types: true,
                synonyms: true,
                trigger_edit: true,
                sequence_edit: true,
                monitor: true,
                events: false,
                view_options: false,
                check_option: true,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: false,
                users: true,
                jobs: true,
                containers: false,
                // 执行的单位已经是批次，不再合并。
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: true,
                mutations: false,
                server_formats: false,
                system_databases: &["master", "model", "msdb", "tempdb"],
            },
            DbKind::Clickhouse => Capabilities {
                model: DataModel::Sql,
                // 不填时服务器用 default 用户。
                optional_user: true,
                ssl_prefer: false,
                schemas: false,
                database_per_session: false,
                databases: true,
                databases_are_schemas: false,
                table_design: true,
                transfer: false,
                cancel: true,
                truncate: true,
                maintenance: false,
                comments: true,
                charset: false,
                table_options: false,
                column_order: true,
                on_update: false,
                routines: false,
                routine_edit: false,
                packages: false,
                types: false,
                synonyms: false,
                trigger_edit: false,
                sequence_edit: false,
                monitor: true,
                events: false,
                view_options: false,
                check_option: false,
                processes: true,
                server_status: true,
                variable_scope: false,
                variable_edit: false,
                slowlog: false,
                time_zone: false,
                users: false,
                jobs: false,
                containers: false,
                batch: Batch::None,
                error_aborts_tx: false,
                transactions: false,
                mutations: true,
                server_formats: true,
                system_databases: clickhouse::SYSTEM_DATABASES,
            },
        }
    }

    pub fn is_sql(self) -> bool {
        self.caps().model == DataModel::Sql
    }

    /// 给标识符加引号，内部的引号按 SQL 规则重复一次（Oracle 的标识符里不能有双引号）。
    pub fn quote_ident(self, name: &str) -> String {
        match self {
            DbKind::Mysql => format!("`{}`", name.replace('`', "``")),
            DbKind::Clickhouse => crate::core::sql::clickhouse::ident(name),
            DbKind::Mssql => format!("[{}]", name.replace(']', "]]")),
            DbKind::Postgres
            | DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Oracle
            | DbKind::Dameng => {
                format!("\"{}\"", name.replace('"', "\"\""))
            }
        }
    }

    /// 表的完整名称：MySQL 是库名.表名，Oracle 和达梦是模式名.表名（模式在 database 里），PostgreSQL 和 SQL Server 是模式名.表名，SQLite 是库名.表名（main 库省略）。
    pub fn qualified(self, database: &str, schema: &str, table: &str) -> String {
        let prefix = match self {
            DbKind::Mysql | DbKind::Oracle | DbKind::Dameng | DbKind::Clickhouse => database,
            DbKind::Postgres | DbKind::Mssql => schema,
            DbKind::Sqlite if database == "main" => "",
            DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => database,
        };
        if prefix.is_empty() {
            self.quote_ident(table)
        } else {
            format!("{}.{}", self.quote_ident(prefix), self.quote_ident(table))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SslMode {
    /// 不加密。
    Disable,
    /// 服务器支持时加密，不校验证书。
    #[default]
    Prefer,
    /// 必须加密，不校验证书。
    Require,
    /// 必须加密，校验证书由可信的 CA 签发。
    VerifyCa,
    /// 在 VerifyCa 的基础上校验证书里的主机名。
    VerifyFull,
}

impl SslMode {
    pub fn verify(self) -> bool {
        matches!(self, SslMode::VerifyCa | SslMode::VerifyFull)
    }
}

/// SSL/TLS 设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SslConfig {
    #[serde(default)]
    pub mode: SslMode,
    /// CA 证书（PEM），为空时用系统信任的根证书。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ca_file: String,
    /// 客户端证书：PKCS#12 文件（.p12 / .pfx），或和 key_file 配对的 PEM 证书（只有 PostgreSQL 支持）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cert_file: String,
    /// 客户端私钥（PEM，PKCS#8 或 PKCS#1 RSA，不能加密；达梦的国密私钥可以加密）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_file: String,
    /// PKCS#12 文件、达梦的国密私钥或 Oracle 钱包的密码。不写入 connections.json，由 secrets 保存。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl SslConfig {
    pub fn is_default(&self) -> bool {
        *self == SslConfig::default()
    }

    /// 客户端证书是 PKCS#12 文件。
    pub fn pkcs12(&self) -> bool {
        let f = self.cert_file.to_ascii_lowercase();
        f.ends_with(".p12") || f.ends_with(".pfx")
    }
}

/// 经 SSH 隧道或代理连接时，由上层准备本机转发端口。
#[async_trait]
pub trait Dialer: Send + Sync {
    async fn dial(&self) -> Result<Arc<Forwarder>, crate::error::ApiError>;
    /// 经同样的隧道或代理转发到另一个地址（Sentinel 返回的主节点、Cluster 的其他节点）。
    fn retarget(&self, host: &str, port: u16) -> Arc<dyn Dialer>;
    /// 同上，转发端口按 HTTP 代理应答 CONNECT，客户端可以继续用真实的主机名核对证书。
    fn retarget_http(&self, host: &str, port: u16) -> Arc<dyn Dialer>;
}

/// 经 Sentinel 找到 Redis 主节点：依次询问各个 Sentinel，用第一个回答的。
#[derive(Clone, Default)]
pub struct SentinelOptions {
    pub master: String,
    pub addrs: Vec<(String, u16)>,
    pub user: String,
    pub password: String,
}

/// Oracle 连接特有的设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OracleOptions {
    /// 服务名；sid 为 true 时是 SID。
    pub service: String,
    pub sid: bool,
    pub role: OracleRole,
    /// Oracle Instant Client 所在目录，为空时由系统查找。
    pub client_dir: String,
    /// 连接描述（`(DESCRIPTION=…)`，从 tnsnames.ora 选择或直接填写）。不为空时按它连接，
    /// 主机、端口和服务名只用来显示。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub descriptor: String,
    /// 钱包所在的目录，加密连接时使用；为空时信任系统的根证书。密码在 [`SslConfig::password`]。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub wallet_dir: String,
    /// 服务器证书的 DN，核对服务器名称时使用；为空时核对主机名。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cert_dn: String,
}

impl OracleOptions {
    pub fn is_default(&self) -> bool {
        *self == OracleOptions::default()
    }
}

/// 以什么身份登录 Oracle。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OracleRole {
    #[default]
    Default,
    Sysdba,
    Sysoper,
}

/// 建立会话所需的参数，密码已经填好。
#[derive(Clone)]
pub struct ConnectOptions {
    pub kind: DbKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// 连接后进入的数据库，为空时用服务器默认值（PostgreSQL 为 postgres）。
    pub database: String,
    /// SQLite 数据库文件。
    pub file: PathBuf,
    pub connect_timeout: Duration,
    /// 以只读方式连接：数据库会拒绝写入。
    pub read_only: bool,
    /// MySQL 连接的字符集（SET NAMES），为空时用 utf8mb4；不是 UTF-8 时收发的文本按它转换。
    pub charset: String,
    /// 会话时区，为空时用服务器的设置。
    pub time_zone: String,
    /// 每个会话建立后执行的语句。
    pub init_sql: String,
    pub ssl: SslConfig,
    /// 校验证书用的主机名。经转发端口连接时 host 是 127.0.0.1，这里是数据库的真实主机名；为空时用 host。
    pub tls_host: String,
    /// 不为空时先经它准备转发端口，再连接 127.0.0.1 上的转发端口。
    pub dialer: Option<Arc<dyn Dialer>>,
    /// 连接用的转发端口，会话存在期间保持。
    pub forward: Option<Arc<Forwarder>>,
    /// Redis 经 Sentinel 连接时不为空，host 和 port 不再使用。
    pub sentinel: Option<Arc<SentinelOptions>>,
    /// Redis Cluster 的种子节点（第一个是 host 和 port），不为空时按 Cluster 连接。
    pub cluster: Option<Arc<Vec<(String, u16)>>>,
    /// Oracle 的服务名、角色和客户端库目录。
    pub oracle: OracleOptions,
    /// Oracle 连接前准备好的转发端口和钱包。
    pub prepared: Option<Arc<oracle::Prepared>>,
    /// SQL Server 的实例名和登录方式。
    pub mssql: mssql::MssqlOptions,
    /// 取得 Entra ID 访问令牌，用它登录 SQL Server 时不为空。
    pub token: Option<Arc<dyn mssql::TokenSource>>,
    /// ClickHouse 经反向代理访问时的路径前缀。
    pub path: String,
}

impl ConnectOptions {
    pub fn tls_host(&self) -> &str {
        if self.tls_host.is_empty() {
            &self.host
        } else {
            &self.tls_host
        }
    }
}

impl fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("database", &self.database)
            .field("file", &self.file)
            .field("read_only", &self.read_only)
            .field("charset", &self.charset)
            .field("time_zone", &self.time_zone)
            .field("ssl", &self.ssl.mode)
            .field("tunnel", &self.dialer.is_some())
            .field("sentinel", &self.sentinel.as_ref().map(|s| &s.master))
            .field("cluster", &self.cluster.is_some())
            .field("oracle", &self.oracle)
            .field("mssql", &self.mssql)
            .finish_non_exhaustive()
    }
}

/// 读取证书、私钥文件。
pub(crate) fn read_pem(path: &str) -> DbResult<Vec<u8>> {
    let p = crate::util::expand_home(path);
    std::fs::read(&p).map_err(|e| DbError::new(format!("{}: {e}", p.display())))
}

/// 驱动返回的错误。message 是数据库返回的原文，界面直接显示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError {
    pub message: String,
    /// 出错位置：语句内的字符偏移（按 Unicode 字符计，从 0 开始）。
    pub position: Option<usize>,
    /// 连接已经不可用，需要重新连接。
    pub connection_lost: bool,
    /// 能说清楚原因时（如缺少哪个权限），界面显示它，不显示数据库的原文。
    pub reason: Option<Box<crate::i18n::Msg>>,
}

impl DbError {
    pub fn new(message: impl Into<String>) -> Self {
        DbError {
            message: message.into(),
            position: None,
            connection_lost: false,
            reason: None,
        }
    }

    pub fn because(self, reason: crate::i18n::Msg) -> Self {
        DbError {
            reason: Some(Box::new(reason)),
            ..self
        }
    }

    pub fn lost(message: impl Into<String>) -> Self {
        DbError {
            connection_lost: true,
            ..DbError::new(message)
        }
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DbError {}

pub type DbResult<T> = Result<T, DbError>;

/// 结果集里的一个值。数字和日期都用数据库返回的文本，不经过转换，避免丢精度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    Null,
    Text(String),
    /// 二进制值：只带开头部分的十六进制和总长度。
    Bin {
        hex: String,
        len: usize,
    },
}

impl Cell {
    pub fn bin(bytes: &[u8]) -> Cell {
        Cell::bin_upto(bytes, BIN_PREVIEW)
    }

    /// 二进制值，十六进制只带开头 limit 个字节。
    pub fn bin_upto(bytes: &[u8], limit: usize) -> Cell {
        Cell::Bin {
            hex: hex_upper(&bytes[..bytes.len().min(limit)]),
            len: bytes.len(),
        }
    }

    /// UTF-8 文本按文本处理，否则按二进制处理。
    pub fn from_bytes(bytes: Vec<u8>) -> Cell {
        Cell::from_bytes_upto(bytes, BIN_PREVIEW)
    }

    pub fn from_bytes_upto(bytes: Vec<u8>, limit: usize) -> Cell {
        match String::from_utf8(bytes) {
            Ok(s) => Cell::Text(s),
            Err(e) => Cell::bin_upto(e.as_bytes(), limit),
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Cell::Text(s) => Some(s),
            _ => None,
        }
    }
}

/// 大写十六进制。
pub fn hex_upper(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0xf) as usize] as char);
    }
    s
}

/// 解析十六进制（大小写都可以），长度为奇数或有其他字符时返回 None。
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.as_bytes();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    s.chunks(2)
        .map(|p| Some((digit(p[0])? << 4) | digit(p[1])?))
        .collect()
}

/// 序列化为 null、字符串或 { hex, len }。
impl Serialize for Cell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Cell::Null => s.serialize_none(),
            Cell::Text(t) => s.serialize_str(t),
            Cell::Bin { hex, len } => {
                let mut m = s.serialize_struct("Bin", 2)?;
                m.serialize_field("hex", hex)?;
                m.serialize_field("len", len)?;
                m.end()
            }
        }
    }
}

/// 结果集的列。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub name: String,
    /// 数据库的类型名，可能为空（拿不到类型时）。
    pub type_name: String,
    /// 数值类型，表格里右对齐。
    pub numeric: bool,
    /// 直接取自表的列时，它所在的表和原来的列名；表达式、常量等为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ColumnSource>,
}

/// 结果列来自的表和列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSource {
    /// MySQL 是库名，SQLite 是附加的库名（main 等），PostgreSQL 为空（就是会话所在的数据库）。
    pub database: String,
    /// PostgreSQL 的模式名，其他数据库为空。
    pub schema: String,
    pub table: String,
    pub column: String,
}

/// 接收执行结果：每个结果集依次是 columns、若干次 rows、done；不返回行的语句只有 done。
#[async_trait]
pub trait ResultSink: Send {
    /// 二进制值最多转换多少字节，导出时要完整的值。
    fn binary_limit(&self) -> usize {
        BIN_PREVIEW
    }
    /// 是否需要额外查询列类型。只计数的批量请求可能含多条语句，不能预处理。
    fn wants_column_types(&self) -> bool {
        true
    }
    /// 需要列的 source。PostgreSQL 要多查一次系统表才能拿到，只在需要时查。
    fn wants_source(&self) -> bool {
        false
    }
    /// 要接收 [`ResultSink::message`]。Oracle 要多查一次才能拿到输出，只在需要时查。
    fn wants_messages(&self) -> bool {
        false
    }
    async fn columns(&mut self, columns: Vec<Column>);
    /// 返回 false 表示不再需要后面的行，驱动停止读取当前结果集。
    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool;
    /// affected 是不返回行的语句影响的行数。
    async fn done(&mut self, affected: Option<u64>);
    /// 读取了多少行，执行期间会多次调用（ClickHouse）。
    async fn progress(&mut self, _p: Progress) {}
    /// 语句执行时数据库输出的文字（Oracle 的 DBMS_OUTPUT、编译警告），不关心时忽略。
    async fn message(&mut self, _text: String) {}
}

/// 语句已经读取的行数和字节数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub read_rows: u64,
    pub read_bytes: u64,
    /// 预计要读取的行数，不知道时为 0。
    pub total_rows: u64,
    /// 是最后的数字；否则实际读取的可能更多。
    pub exact: bool,
}

/// 由服务器转换的文件格式和它用到的设置（ClickHouse）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerFormat {
    pub name: String,
    pub settings: Vec<(String, String)>,
}

/// 要写进表的文件内容。以错误结束时放弃写入。
pub type ByteStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = std::io::Result<Vec<u8>>> + Send>>;

/// 接收服务器转换好的文件内容。
#[async_trait]
pub trait ByteSink: Send {
    /// 返回 false 表示不再需要后面的内容。
    async fn write(&mut self, bytes: &[u8]) -> bool;
}

/// 在另一个任务里中断会话上正在执行的语句。
#[async_trait]
pub trait Canceller: Send + Sync {
    async fn cancel(&self) -> DbResult<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Function,
    Procedure,
    Trigger,
    Event,
    Sequence,
    /// Oracle 的程序包，包头和包体算一个对象。
    Package,
    /// Oracle 的自定义类型，类型头和类型体算一个对象。
    Type,
    Synonym,
    /// ClickHouse 的字典，可以像表一样查询。
    Dictionary,
}

impl ObjectKind {
    /// 表、视图、物化视图：可以查询数据。
    pub fn is_relation(self) -> bool {
        matches!(
            self,
            ObjectKind::Table
                | ObjectKind::View
                | ObjectKind::MaterializedView
                | ObjectKind::Dictionary
        )
    }
}

/// 对象树里的一个对象。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbObject {
    pub name: String,
    pub kind: ObjectKind,
    pub comment: String,
    /// 触发器所属的表；同义词指向的对象。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub table: String,
    /// PostgreSQL 函数、存储过程的参数类型，用来区分同名的重载；公有同义词是 [`PUBLIC_SYNONYM`]。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub args: String,
    /// 触发器已停用。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// 有编译错误，或依赖的对象改过、还没有重新编译（Oracle）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub invalid: bool,
}

/// 公有同义词的 `args`。
pub const PUBLIC_SYNONYM: &str = "PUBLIC";

impl DbObject {
    pub fn new(name: String, kind: ObjectKind, comment: String) -> Self {
        DbObject {
            name,
            kind,
            comment,
            table: String::new(),
            args: String::new(),
            disabled: false,
            invalid: false,
        }
    }
}

/// [`Session::relations`] 每次最多返回的个数。
pub const MAX_RELATIONS: usize = 20_000;

/// [`Session::lint_info`] 读取全部库或模式的表时最多这么多个，超过时只读不带前缀的表名的查找范围。
pub const MAX_LINT_RELATIONS: usize = 200_000;

/// 快速打开里的一个表或视图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
}

/// 主键不保证唯一的表怎样定位和修改一行，见 [`Session::edit_info`]。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditInfo {
    /// 用来定位一行的列，为空表示这张表不能编辑。
    pub key: Vec<String>,
    /// 不能修改的列（排序键、分区键），新增行时可以填。
    pub locked: Vec<String>,
}

/// 指定一个对象：同一模式下按种类和名称区分，触发器还要所属的表，PostgreSQL 的例程还要参数类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjRef {
    pub kind: ObjectKind,
    pub name: String,
    #[serde(default)]
    pub table: String,
    #[serde(default)]
    pub args: String,
}

/// 对象列表页的一行：表、视图的统计信息，数据库提供不了的项为空。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TableStat {
    pub name: String,
    pub kind: Option<ObjectKind>,
    /// 估算的行数。
    pub rows: Option<u64>,
    /// 行数来自统计信息，而这张表还没有收集过。
    pub no_stats: bool,
    pub data_size: Option<u64>,
    pub index_size: Option<u64>,
    pub engine: String,
    pub collation: String,
    pub auto_increment: Option<u64>,
    pub created: String,
    pub updated: String,
    pub owner: String,
    pub comment: String,
}

/// 信息面板里数据库或模式的属性，数据库提供不了的项为空。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseInfo {
    /// 默认字符集；PostgreSQL、SQLite 是编码。
    pub charset: String,
    pub collation: String,
    pub owner: String,
    /// 占用的空间（字节）。
    pub size: Option<u64>,
    pub comment: String,
    /// SQLite 的数据库文件，内存数据库为空。
    pub file: String,
}

/// 表的一列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
    pub auto_increment: bool,
    /// 生成列：值由表达式计算，不能写入。
    pub generated: bool,
    pub comment: String,
    pub value_kind: ValueKind,
    /// 枚举、SET 的成员（按定义顺序），布尔列的真、假两个值（和表格里显示的一致）；其他列为空。
    pub options: Vec<String>,
}

/// 列的值从哪些固定选项里取，前端据此用下拉框代替文本框。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ValueKind {
    #[default]
    Plain,
    /// 取 options 中的一个。
    Enum,
    /// 取 options 中的任意几个，用逗号连接（MySQL SET）。
    Set,
    /// options 是真、假两个值。
    Bool,
}

/// 一个数据库会话（一条物理连接）。
#[async_trait]
pub trait Session: Send {
    fn canceller(&self) -> Arc<dyn Canceller>;
    /// 连接已经断开。
    fn is_closed(&self) -> bool;
    /// 驱动能直接取得的事务状态；用于识别语句失败时数据库自动回滚整个事务的情况。
    fn in_transaction(&self) -> Option<bool> {
        None
    }
    /// 执行一条语句，结果写入 sink；存储过程等可能产生多个结果集。
    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()>;
    /// 保活：和服务器交互一次，不改变会话状态。
    async fn ping(&mut self) -> DbResult<()> {
        self.execute("SELECT 1", &mut Collect::with_limit(1)).await
    }
    /// 切换当前数据库。PostgreSQL 不支持，由上层重新连接。
    async fn use_database(&mut self, database: &str) -> DbResult<()>;
    async fn current_database(&mut self) -> DbResult<String>;
    async fn server_version(&mut self) -> DbResult<String>;
    /// 连接后才知道的能力：按服务器的版本关掉没有的功能。
    fn adjust_caps(&self, _caps: &mut Capabilities) {}
    async fn databases(&mut self) -> DbResult<Vec<String>>;
    /// 当前数据库下的模式，没有模式的数据库返回空列表。
    async fn schemas(&mut self) -> DbResult<Vec<String>>;
    /// 数据库（或模式）下的全部对象：表、视图、例程、触发器等，各类按名称排序。
    async fn objects(&mut self, database: &str, schema: &str) -> DbResult<Vec<DbObject>>;
    /// objects 为了快没有带上的表注释（表名、注释），只返回有注释的表；objects 已经带上时返回空列表。
    async fn table_comments(
        &mut self,
        _database: &str,
        _schema: &str,
    ) -> DbResult<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    /// 快速打开用的表、视图和物化视图，最多 [`MAX_RELATIONS`] 个，按名称排序：MySQL、SQLite 是全部数据库，
    /// PostgreSQL 是当前数据库的全部模式（不含系统模式，database 为空）。
    async fn relations(&mut self) -> DbResult<Vec<Relation>>;
    /// 表和视图的统计信息，对象列表页用。
    async fn table_stats(&mut self, database: &str, schema: &str) -> DbResult<Vec<TableStat>>;
    /// 一张表或视图的统计信息，不存在时返回 None。默认从 table_stats 里找。
    async fn table_stat(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        Ok(self
            .table_stats(database, schema)
            .await?
            .into_iter()
            .find(|s| s.name == table))
    }
    /// 信息面板用的数据库属性；schema 不为空时是这个模式的属性。
    async fn database_info(&mut self, database: &str, schema: &str) -> DbResult<DatabaseInfo>;
    /// 对象的定义（可以直接执行的 SQL），对象不存在或没有权限查看时返回 None。
    async fn ddl(&mut self, database: &str, schema: &str, obj: &ObjRef)
    -> DbResult<Option<String>>;
    async fn columns(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>>;
    /// 执行查询，结果由服务器转换成 format，原样交给 out。只有 `server_formats` 的数据库支持。
    async fn export_as(
        &mut self,
        _sql: &str,
        _format: &ServerFormat,
        _out: &mut dyn ByteSink,
    ) -> DbResult<()> {
        Err(DbError::new("not supported"))
    }
    /// 执行 `INSERT ... FORMAT`，数据是 body，返回写入的行数。只有 `server_formats` 的数据库支持。
    async fn import_as(
        &mut self,
        _sql: &str,
        _format: &ServerFormat,
        _body: ByteStream,
    ) -> DbResult<u64> {
        Err(DbError::new("not supported"))
    }
    /// 主键不保证唯一时，怎样定位和修改一行；其他数据库按主键和唯一索引，返回 None。
    async fn edit_info(&mut self, _database: &str, _table: &str) -> DbResult<Option<EditInfo>> {
        Ok(None)
    }
    /// 主键以外的唯一索引，每个是按顺序排列的列名；不含表达式索引和部分索引。
    async fn unique_keys(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>>;
    /// 表设计器用的表结构，表不存在时返回 None。
    async fn table_def(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>>;
    /// 调用 table_defs 时一批多少张表：一次查询读出这么多，批次之间检查是否停止、报告进度。
    fn read_batch(&self) -> usize {
        crate::core::sync::schema::READ_BATCH
    }
    /// 一次读出多张表的结构（结构比较用），按 tables 的顺序，不存在的表跳过。默认逐张调用 table_def。
    async fn table_defs(
        &mut self,
        database: &str,
        schema: &str,
        tables: &[String],
    ) -> DbResult<Vec<TableDef>> {
        let mut out = Vec::with_capacity(tables.len());
        for t in tables {
            if let Some(def) = self.table_def(database, schema, t).await? {
                out.push(def);
            }
        }
        Ok(out)
    }
    /// 一次读出多个对象的定义，和 objs 一一对应，读不到的为 None。默认逐个调用 ddl。
    async fn ddls(
        &mut self,
        database: &str,
        schema: &str,
        objs: &[ObjRef],
    ) -> DbResult<Vec<Option<String>>> {
        let mut out = Vec::with_capacity(objs.len());
        for o in objs {
            out.push(self.ddl(database, schema, o).await?);
        }
        Ok(out)
    }
    /// 表的外键，按名称排序（SQLite 按声明顺序）；视图和不存在的表返回空列表。
    async fn foreign_keys(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>>;
    /// 表设计器的选项：类型、存储引擎、字符集、排序规则等。
    async fn design_info(&mut self) -> DbResult<DesignInfo>;
    /// 新建数据库时可选的字符集和排序规则。
    async fn database_options(&mut self) -> DbResult<DatabaseOptions> {
        Ok(DatabaseOptions::default())
    }
    /// 视图编辑器用的视图定义，视图不存在时返回 None。
    async fn view_def(
        &mut self,
        database: &str,
        schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>>;
    /// 函数或存储过程的源码和参数，不存在、没有权限查看或数据库没有例程时返回 None。
    async fn routine_def(
        &mut self,
        database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>>;
    /// 例程、包、类型和触发器最近一次编译的错误，按出现的顺序。
    async fn unit_errors(&mut self, _database: &str, _obj: &ObjRef) -> DbResult<Vec<UnitError>> {
        Ok(Vec::new())
    }
    /// 序列的选项，不存在时返回 None。
    async fn sequence_def(
        &mut self,
        _database: &str,
        _schema: &str,
        _name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        Err(DbError::new("unsupported"))
    }
    /// 服务器上的连接和正在执行的语句，第一列是进程 ID。没有进程列表的数据库返回空表。
    async fn processes(&mut self) -> DbResult<Grid> {
        Ok(Grid::default())
    }
    /// 结束进程；query_only 时只中断正在执行的语句，连接保留。
    /// id 是 [`Session::processes`] 第一列的值。
    async fn kill(&mut self, _id: &str, _query_only: bool) -> DbResult<()> {
        Err(DbError::new("unsupported"))
    }
    /// 服务器变量（status 为 true 时是状态值），global 选择全局还是当前会话的值。
    async fn variables(&mut self, status: bool, global: bool) -> DbResult<Vec<Variable>>;
    /// 实时语法检查用的信息：版本、表名大小写规则、不带前缀的表名的查找范围，以及同一连接下各库或模式的表。
    async fn lint_info(&mut self, _database: &str) -> DbResult<LintInfo> {
        Ok(LintInfo::default())
    }
    /// 一条语句的执行计划，不执行语句本身。返回 None 时由 [`explain::explain`] 用 EXPLAIN 语句读取。
    async fn explain(&mut self, _sql: &str) -> DbResult<Option<explain::Plan>> {
        Ok(None)
    }
    /// 用户和权限页的服务器信息：可以编辑的项和各级可以授予的权限。
    async fn user_info(&mut self) -> DbResult<UserInfo> {
        Err(DbError::new("unsupported"))
    }
    /// 全部账户和角色，按名称排序。
    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        Err(DbError::new("unsupported"))
    }
    /// 一个账户的属性和授权，不存在时返回 None。PostgreSQL 的表授权只读 database 这个库里的。
    async fn user_def(
        &mut self,
        _name: &str,
        _host: &str,
        _database: &str,
    ) -> DbResult<Option<UserDef>> {
        Err(DbError::new("unsupported"))
    }
    /// 重新建出这个账户的语句（建账户、设置属性、授权），能读到时带上密码的摘要；不存在时返回 None。
    async fn user_script(
        &mut self,
        _name: &str,
        _host: &str,
        _database: &str,
    ) -> DbResult<Option<Vec<String>>> {
        Err(DbError::new("unsupported"))
    }
    /// 用户拥有的对象，删除时要一起删掉才列出（Oracle）。
    async fn owned_objects(&mut self, _name: &str) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }
    /// 编辑定时作业时可以选的内容。
    async fn job_info(&mut self) -> DbResult<JobInfo> {
        Err(DbError::new("unsupported"))
    }
    /// 能看到的全部定时作业。
    async fn jobs(&mut self) -> DbResult<Vec<JobItem>> {
        Err(DbError::new("unsupported"))
    }
    /// 一个作业的定义和状态，不存在时返回 None。
    async fn job(&mut self, _owner: &str, _name: &str) -> DbResult<Option<JobDetail>> {
        Err(DbError::new("unsupported"))
    }
    /// 作业的运行记录，新的在前。
    async fn job_runs(&mut self, _owner: &str, _name: &str) -> DbResult<Vec<JobRun>> {
        Err(DbError::new("unsupported"))
    }
    /// 实例里的可插拔数据库，不是 CDB 时为空。
    async fn containers(&mut self) -> DbResult<Vec<Pdb>> {
        Ok(Vec::new())
    }
    async fn close(self: Box<Self>);
}

/// 一个可插拔数据库（PDB）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pdb {
    pub name: String,
    /// 打开状态，如 READ WRITE、READ ONLY、MOUNTED。
    pub open_mode: String,
    /// 只允许有 RESTRICTED SESSION 权限的用户连接。
    pub restricted: bool,
    /// 连接用的服务名，默认的服务排在最前；没有打开时为空。
    pub services: Vec<String>,
    /// 当前连接所在的。
    pub current: bool,
}

/// 数字形式的进程 ID。
pub fn process_id(id: &str) -> DbResult<u64> {
    id.parse()
        .map_err(|_| DbError::new(format!("invalid process id: {id}")))
}

/// 列名和文本值组成的表格，列由数据库决定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Grid {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

/// 一个服务器变量或状态值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 所在的分组（Redis `INFO` 的节名），没有分组时为空。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group: String,
}

/// 执行并把第一个结果集的列名和值转成文本表格。
pub async fn query_grid(s: &mut dyn Session, sql: &str) -> DbResult<Grid> {
    let mut c = Collect::default();
    s.execute(sql, &mut c).await?;
    Ok(Grid {
        columns: c.columns.into_iter().map(|c| c.name).collect(),
        rows: c
            .rows
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|v| match v {
                        Cell::Null => None,
                        Cell::Text(t) => Some(t),
                        Cell::Bin { hex, .. } => Some(hex),
                    })
                    .collect()
            })
            .collect(),
    })
}

/// 两列（名称、值）的查询结果转成变量列表，有第三列时作为说明。
pub async fn query_variables(s: &mut dyn Session, sql: &str) -> DbResult<Vec<Variable>> {
    Ok(query_strings(s, sql)
        .await?
        .into_iter()
        .map(|r| {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten().unwrap_or_default();
            Variable {
                name: next(),
                value: next(),
                description: next(),
                group: String::new(),
            }
        })
        .collect())
}

/// 数据库返回的数字文本，空或不是非负整数时为 None。
pub(crate) fn parse_u64(v: Option<String>) -> Option<u64> {
    v?.trim().parse().ok()
}

/// 去掉结尾的空白和分号，再加上一个分号。
pub(crate) fn terminate(sql: &str) -> String {
    format!("{};", sql.trim_end().trim_end_matches(';').trim_end())
}

/// 把 (索引名, 列名) 按出现顺序分组。
pub(crate) fn group_keys(pairs: impl IntoIterator<Item = (String, String)>) -> Vec<Vec<String>> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (index, column) in pairs {
        match out.last_mut() {
            Some((name, cols)) if *name == index => cols.push(column),
            _ => out.push((index, vec![column])),
        }
    }
    out.into_iter().map(|(_, cols)| cols).collect()
}

/// 建立会话。不处理超时，由调用方用 connect_timeout 限制。
pub async fn connect(opts: &ConnectOptions) -> DbResult<Box<dyn Session>> {
    Ok(match opts.kind {
        DbKind::Mysql => Box::new(mysql::MysqlSession::connect(opts).await?),
        DbKind::Postgres => Box::new(postgres::PgSession::connect(opts).await?),
        DbKind::Sqlite => Box::new(sqlite::SqliteSession::open(opts).await?),
        DbKind::Oracle => Box::new(oracle::OracleSession::connect(opts).await?),
        DbKind::Dameng => Box::new(dameng::DmSession::connect(opts).await?),
        DbKind::Mssql => Box::new(mssql::MssqlSession::connect(opts).await?),
        DbKind::Clickhouse => Box::new(clickhouse::ChSession::connect(opts).await?),
        DbKind::Redis => return Err(DbError::new("Redis does not support SQL sessions")),
        DbKind::Elasticsearch | DbKind::Opensearch => {
            return Err(DbError::new(
                "Elasticsearch and OpenSearch do not support SQL sessions",
            ));
        }
    })
}

/// 会话建立后执行的语句：设置时区，再执行初始化 SQL。
pub fn init_statements(opts: &ConnectOptions) -> Vec<String> {
    let mut out = Vec::new();
    let tz = opts.time_zone.trim();
    if !tz.is_empty() && opts.kind.caps().time_zone {
        let lit = crate::core::sql::dml::text_literal(opts.kind, tz, true);
        out.push(match opts.kind {
            DbKind::Postgres => format!("SET TIME ZONE {lit}"),
            // 只认 `+08:00` 这种偏移。
            DbKind::Dameng
                if ["UTC", "GMT", "Z"]
                    .iter()
                    .any(|z| tz.eq_ignore_ascii_case(z)) =>
            {
                "SET TIME ZONE '+00:00'".into()
            }
            DbKind::Dameng => format!("SET TIME ZONE {lit}"),
            DbKind::Oracle => format!("ALTER SESSION SET TIME_ZONE = {lit}"),
            _ => format!("SET time_zone = {lit}"),
        });
    }
    let sql = &opts.init_sql;
    out.extend(
        crate::core::sql::split::split(sql, opts.kind)
            .iter()
            .map(|s| s.text(sql).trim().to_string())
            .filter(|s| !s.is_empty()),
    );
    out
}

/// 执行 [`init_statements`]，出错时返回出错的语句和错误。
pub async fn init_session(
    s: &mut dyn Session,
    opts: &ConnectOptions,
) -> Result<(), (String, DbError)> {
    for sql in init_statements(opts) {
        if let Err(e) = s.execute(&sql, &mut Collect::with_limit(1)).await {
            return Err((sql, e));
        }
    }
    Ok(())
}

/// 收集第一个结果集，最多 limit 行；用于元数据查询和表数据分页。
#[derive(Default)]
pub struct Collect {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: Option<u64>,
    pub limit: Option<usize>,
    /// 二进制值最多转换的字节数，为空时用 BIN_PREVIEW。
    pub binary: Option<usize>,
    sets: usize,
}

impl Collect {
    pub fn with_limit(limit: usize) -> Self {
        Collect {
            limit: Some(limit),
            ..Default::default()
        }
    }
}

#[async_trait]
impl ResultSink for Collect {
    fn binary_limit(&self) -> usize {
        self.binary.unwrap_or(BIN_PREVIEW)
    }

    async fn columns(&mut self, columns: Vec<Column>) {
        self.sets += 1;
        if self.sets == 1 {
            self.columns = columns;
        }
    }

    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool {
        if self.sets != 1 {
            return false;
        }
        self.rows.extend(rows);
        match self.limit {
            Some(n) if self.rows.len() >= n => {
                self.rows.truncate(n);
                false
            }
            _ => true,
        }
    }

    async fn done(&mut self, affected: Option<u64>) {
        if self.affected.is_none() {
            self.affected = affected;
        }
    }
}

/// 执行并收集第一个结果集的全部行，每个值转成可选字符串。
pub async fn query_strings(s: &mut dyn Session, sql: &str) -> DbResult<Vec<Vec<Option<String>>>> {
    let mut c = Collect::default();
    s.execute(sql, &mut c).await?;
    Ok(c.rows
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| match v {
                    Cell::Null => None,
                    Cell::Text(t) => Some(t),
                    Cell::Bin { hex, .. } => Some(hex),
                })
                .collect()
        })
        .collect())
}

/// 单个值的查询结果，例如 SELECT VERSION()。
pub async fn query_scalar(s: &mut dyn Session, sql: &str) -> DbResult<String> {
    Ok(query_strings(s, sql)
        .await?
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next().flatten())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_statements_per_kind() {
        let mut o = ConnectOptions {
            kind: DbKind::Postgres,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            file: PathBuf::new(),
            connect_timeout: Duration::from_secs(1),
            read_only: false,
            charset: String::new(),
            time_zone: "UTC".into(),
            init_sql: "SET a = 1;\n\n-- x\nSET b = ';';".into(),
            ssl: Default::default(),
            tls_host: String::new(),
            dialer: None,
            forward: None,
            prepared: None,
            mssql: Default::default(),
            token: None,
            path: String::new(),
            sentinel: None,
            cluster: None,
            oracle: Default::default(),
        };
        assert_eq!(
            init_statements(&o),
            ["SET TIME ZONE 'UTC'", "SET a = 1", "SET b = ';'"]
        );
        o.kind = DbKind::Mysql;
        o.init_sql.clear();
        assert_eq!(init_statements(&o), ["SET time_zone = 'UTC'"]);
        o.kind = DbKind::Oracle;
        assert_eq!(init_statements(&o), ["ALTER SESSION SET TIME_ZONE = 'UTC'"]);
        o.kind = DbKind::Dameng;
        assert_eq!(init_statements(&o), ["SET TIME ZONE '+00:00'"]);
        o.kind = DbKind::Sqlite;
        assert!(init_statements(&o).is_empty());
    }

    #[test]
    fn quoting() {
        assert_eq!(DbKind::Mysql.quote_ident("a`b"), "`a``b`");
        assert_eq!(DbKind::Postgres.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(DbKind::Mysql.qualified("db", "", "t"), "`db`.`t`");
        assert_eq!(
            DbKind::Postgres.qualified("db", "public", "t"),
            "\"public\".\"t\""
        );
        assert_eq!(DbKind::Sqlite.qualified("main", "", "t"), "\"t\"");
        assert_eq!(DbKind::Sqlite.qualified("aux", "", "t"), "\"aux\".\"t\"");
    }

    #[test]
    fn cell_serialization() {
        assert_eq!(
            serde_json::to_value(Cell::Null).unwrap(),
            serde_json::Value::Null
        );
        assert_eq!(serde_json::to_value(Cell::Text("1".into())).unwrap(), "1");
        assert_eq!(
            serde_json::to_value(Cell::bin(&[0xde, 0xad])).unwrap(),
            serde_json::json!({ "hex": "DEAD", "len": 2 })
        );
        assert!(matches!(
            Cell::from_bytes(vec![0xff, 0xfe]),
            Cell::Bin { len: 2, .. }
        ));
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex_upper(&[0x00, 0x0f, 0xab]), "000FAB");
        assert_eq!(parse_hex("000fAB"), Some(vec![0x00, 0x0f, 0xab]));
        assert_eq!(parse_hex(""), Some(vec![]));
        assert_eq!(parse_hex("abc"), None);
        assert_eq!(parse_hex("zz"), None);
    }
}
