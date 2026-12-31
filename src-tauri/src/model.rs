use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::core::db::mssql::{MssqlAuth, MssqlOptions};
use crate::core::db::{Capabilities, DataModel, DbKind, OracleOptions, SslConfig, SslMode, oracle};
use crate::core::proxy::ProxyConfig;
use crate::core::ssh::{MAX_JUMPS, SshAuth, SshHost};
use crate::i18n::Msg;
use crate::util::new_id;

pub const DEFAULT_CONNECT_TIMEOUT: u32 = 10;
pub const MAX_CONNECT_TIMEOUT: u32 = 300;
pub const MAX_KEEPALIVE: u32 = 3600;

fn default_true() -> bool {
    true
}

fn default_timeout() -> u32 {
    DEFAULT_CONNECT_TIMEOUT
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

/// 保存的数据库连接。密码不写入 connections.json，由 secrets 加密存进 secrets.json。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: DbKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// 标记颜色，取值见前端 src/lib/format.ts 的 CONN_COLORS，为空表示不标记。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    /// 0 表示默认端口。
    #[serde(default)]
    pub port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// 只在请求里出现，保存时移到 secrets。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// 不保存密码时，每次打开连接都要输入（程序运行期间记住）。
    #[serde(default = "default_true")]
    pub save_password: bool,
    /// 默认数据库：PostgreSQL 连接后进入的库；MySQL 打开连接后选中的库。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub database: String,
    /// 只显示这些数据库，为空时显示全部。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show_databases: Vec<String>,
    /// 对象树里数据库的分组，按显示顺序。编辑连接时不修改，由 [`crate::service::conn::ConnService::set_db_groups`] 单独保存。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub db_groups: Vec<DbGroup>,
    /// SQLite 数据库文件。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    /// 连接超时（秒）。
    #[serde(default = "default_timeout")]
    pub connect_timeout: u32,
    /// 生产环境：界面上红色标出，执行写入语句和提交修改前确认。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub production: bool,
    /// 只读：会话设为只读，并拒绝执行查询以外的语句。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// MySQL 连接的字符集，为空时用 utf8mb4。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub charset: String,
    /// 会话时区，为空时用服务器的设置。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub time_zone: String,
    /// 保活间隔（秒）：空闲会话每隔这么久执行一次查询，0 表示不保活。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub keepalive: u32,
    /// 每个会话建立后执行的语句。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub init_sql: String,
    /// 经过的 SSH 隧道（[`SshProfile`] 的 ID），为空表示不用 SSH 隧道。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_id: String,
    /// 只在导入其他软件的连接时出现：文件里的 SSH 设置，导入时存为 SSH 配置（已有相同的就复用）并填入 ssh_id。
    #[serde(skip)]
    pub ssh: Option<SshProfile>,
    #[serde(default, skip_serializing_if = "SslConfig::is_default")]
    pub ssl: SslConfig,
    /// 代理：连接 SSH 服务器（开启 SSH 隧道时）或数据库时经过。
    #[serde(default, skip_serializing_if = "ProxyMode::is_none")]
    pub proxy_mode: ProxyMode,
    /// 自定义的代理，只在 proxy_mode 为 Custom 时有内容。
    #[serde(default, skip_serializing_if = "ProxyConfig::is_off")]
    pub proxy: ProxyConfig,
    /// 键值数据库（Redis）的选项。
    #[serde(default, skip_serializing_if = "KvConfig::is_default")]
    pub kv: KvConfig,
    /// 搜索引擎（Elasticsearch、OpenSearch）的选项。
    #[serde(default, skip_serializing_if = "SearchConfig::is_default")]
    pub search: SearchConfig,
    /// Oracle 的服务名、登录身份和客户端库目录。
    #[serde(default, skip_serializing_if = "OracleOptions::is_default")]
    pub oracle: OracleOptions,
    /// SQL Server 的实例名、登录方式和加密选项。
    #[serde(default, skip_serializing_if = "MssqlOptions::is_default")]
    pub mssql: MssqlOptions,
    /// ClickHouse 的路径前缀。
    #[serde(default, skip_serializing_if = "ClickhouseConfig::is_default")]
    pub clickhouse: ClickhouseConfig,
    #[serde(default)]
    pub created_at: Option<DateTime<Local>>,
}

/// ClickHouse 连接的选项。是否用 HTTPS 由 SSL 决定：关闭 SSL 时用 HTTP。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ClickhouseConfig {
    /// 经反向代理访问时的路径前缀，如 /ch，为空表示根路径。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
}

impl ClickhouseConfig {
    pub fn is_default(&self) -> bool {
        *self == ClickhouseConfig::default()
    }
}

/// 路径前缀写成 /a/b，根路径为空。
fn normalize_path(path: &str) -> String {
    match path.trim().trim_matches('/') {
        "" => String::new(),
        p => format!("/{p}"),
    }
}

/// 搜索引擎的认证方式。API Key 和 Bearer 令牌存在 password 里，和数据库密码一样加密保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SearchAuth {
    None,
    #[default]
    Basic,
    /// `Authorization: ApiKey xxx`，只有 Elasticsearch 有。
    ApiKey,
    Bearer,
    /// Amazon OpenSearch Service 的 IAM 认证（SigV4 签名），见 [`AwsConfig`]。
    Aws,
}

/// IAM 认证的选项。user 里是 Access Key ID，password 里是 Secret Access Key。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AwsConfig {
    /// 为空时从终端节点地址识别。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    /// 填写临时凭证的会话令牌。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temporary: bool,
    /// 只在请求里出现，保存时移到 secrets。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_token: String,
}

impl AwsConfig {
    pub fn is_default(&self) -> bool {
        *self == AwsConfig::default()
    }
}

/// 搜索引擎连接的选项。是否用 HTTPS 由 SSL 决定：关闭 SSL 时用 HTTP。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchConfig {
    #[serde(default)]
    pub auth: SearchAuth,
    /// 只在认证方式是 IAM 时有内容。
    #[serde(default, skip_serializing_if = "AwsConfig::is_default")]
    pub aws: AwsConfig,
    /// 经反向代理访问时的路径前缀，如 /es，为空表示根路径。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// 编辑窗口里按主机和端口分开填写；默认按完整地址（如 http://host:9200/es）填写。
    /// 只影响界面，连接都用主机、端口、SSL 和路径前缀。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_port: bool,
}

impl SearchConfig {
    pub fn is_default(&self) -> bool {
        *self == SearchConfig::default()
    }
}

/// 对象树里的一个数据库分组。一个数据库只属于一个分组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DbGroup {
    pub name: String,
    /// 分组里的数据库；服务器上已经没有的也保留，重新出现时仍在这个分组。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub databases: Vec<String>,
}

/// 去掉空名称和重名的分组；同一个数据库出现在多个分组时只留在第一个。
fn normalize_db_groups(groups: &mut Vec<DbGroup>) {
    let mut names = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    groups.retain_mut(|g| {
        trim(&mut g.name);
        if g.name.is_empty() || !names.insert(g.name.clone()) {
            return false;
        }
        g.databases
            .retain(|d| !d.is_empty() && seen.insert(d.clone()));
        true
    });
}

/// 连接用哪个代理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    #[default]
    None,
    /// 设置里的默认代理。
    Default,
    /// 连接里单独填写的代理。
    Custom,
}

impl ProxyMode {
    pub fn is_none(&self) -> bool {
        *self == ProxyMode::None
    }
}

pub const DEFAULT_COMMAND_TIMEOUT: u32 = 30;
pub const MAX_COMMAND_TIMEOUT: u32 = 3600;
pub const DEFAULT_SCAN_COUNT: u32 = 500;
pub const MAX_SCAN_COUNT: u32 = 100_000;
const MAX_SEPARATOR_LEN: usize = 8;

/// Redis 连接的选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KvConfig {
    /// 对象树、键查看等读写的命令超时（秒），0 不限制。命令行标签不限制，阻塞命令可以一直等。
    #[serde(default = "default_command_timeout")]
    pub command_timeout: u32,
    /// 键名按这个分隔符分组成文件夹，为空时不分组。
    #[serde(default = "default_separator")]
    pub separator: String,
    /// 每次 SCAN 的 COUNT。
    #[serde(default = "default_scan_count")]
    pub scan_count: u32,
    #[serde(default, skip_serializing_if = "SentinelConfig::is_off")]
    pub sentinel: SentinelConfig,
    #[serde(default, skip_serializing_if = "ClusterConfig::is_off")]
    pub cluster: ClusterConfig,
}

pub const SENTINEL_PORT: u16 = 26379;
pub const REDIS_PORT: u16 = 6379;
const MAX_SENTINELS: usize = 16;
const MAX_SEEDS: usize = 16;

/// Redis Cluster：连接的主机和端口填第一个种子节点，其他节点从槽位表里发现。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClusterConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 其他种子节点的地址（host:port），前面的连不上时依次尝试。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

impl ClusterConfig {
    pub fn is_off(&self) -> bool {
        *self == ClusterConfig::default()
    }
}

/// Redis Sentinel：连接的主机和端口填第一个 Sentinel，主节点的地址向 Sentinel 查询。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SentinelConfig {
    /// 主节点名称，为空时直接连接主机。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub master: String,
    /// 其他 Sentinel 的地址（host:port），前面的连不上时依次尝试。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    /// 登录 Sentinel 的用户名和密码，与 Redis 的分开设置，都为空时不认证。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// 只在请求里出现，保存时移到 secrets。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl SentinelConfig {
    pub fn enabled(&self) -> bool {
        !self.master.is_empty()
    }

    pub fn is_off(&self) -> bool {
        *self == SentinelConfig::default()
    }
}

/// 解析 host:port（IPv6 写成 [::1]:26379），没写端口时用 default_port。
pub fn parse_addr(s: &str, default_port: u16) -> Option<(String, u16)> {
    let s = s.trim();
    let port = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0);
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, tail) = rest.split_once(']')?;
        match tail.strip_prefix(':') {
            Some(p) => (h, port(p)?),
            None if tail.is_empty() => (h, default_port),
            None => return None,
        }
    } else {
        match s.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, port(p)?),
            // 没有方括号的 IPv6 地址
            Some(_) => (s, default_port),
            None => (s, default_port),
        }
    };
    (!host.is_empty() && !host.contains(char::is_whitespace)).then(|| (host.to_string(), port))
}

fn default_command_timeout() -> u32 {
    DEFAULT_COMMAND_TIMEOUT
}

fn default_separator() -> String {
    ":".into()
}

fn default_scan_count() -> u32 {
    DEFAULT_SCAN_COUNT
}

impl Default for KvConfig {
    fn default() -> Self {
        KvConfig {
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            separator: default_separator(),
            scan_count: DEFAULT_SCAN_COUNT,
            sentinel: SentinelConfig::default(),
            cluster: ClusterConfig::default(),
        }
    }
}

impl KvConfig {
    pub fn is_default(&self) -> bool {
        *self == KvConfig::default()
    }

    pub fn command_timeout(&self) -> Option<std::time::Duration> {
        (self.command_timeout > 0)
            .then(|| std::time::Duration::from_secs(self.command_timeout.into()))
    }
}

pub const MAX_SSH_NAME_CHARS: usize = 100;

/// 设置里保存的 SSH 隧道：登录 SSH 服务器（可经跳板机），由它连接数据库；多个连接可以选同一个。
/// 密码不写入 ssh.json，由 secrets 按 [`SshProfile::secret_id`] 加密存进 secrets.json。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SshProfile {
    /// 新建时为空，保存时生成。
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub server: SshHost,
    /// 依次经过的跳板机，最后一台连接 server。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jumps: Vec<SshHost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Local>>,
}

impl SshProfile {
    /// 在 secrets 里保存密码用的 ID，不会和连接 ID 重复。
    pub fn secret_id(&self) -> String {
        format!("{}{}", crate::secrets::SSH_ID_PREFIX, self.id)
    }

    /// 依次要登录的主机：跳板机在前，隧道主机在最后。
    pub fn chain(&self) -> Vec<SshHost> {
        let mut hops = self.jumps.clone();
        hops.push(self.server.clone());
        hops
    }

    /// 去掉首尾空白，清掉认证方式用不到的字段，给跳板机补上 ID；名称为空时用 用户@主机。
    pub fn normalize(&mut self) {
        trim(&mut self.name);
        normalize_host(&mut self.server);
        self.server.id.clear();
        self.jumps.truncate(MAX_JUMPS);
        for j in &mut self.jumps {
            normalize_host(j);
            if j.id.is_empty() {
                j.id = new_id();
            }
        }
        if self.name.is_empty() {
            let h = &self.server;
            let addr = if h.port() == 22 {
                h.host.clone()
            } else {
                h.addr()
            };
            self.name = if h.user.is_empty() {
                addr
            } else {
                format!("{}@{addr}", h.user)
            };
        }
    }

    pub fn validate(&self) -> Result<(), Msg> {
        if self.name.chars().count() > MAX_SSH_NAME_CHARS {
            let max = MAX_SSH_NAME_CHARS;
            return Err(msg!("err.ssh.nameTooLong", "名称最多 {max} 个字符", max));
        }
        validate_host(&self.server)?;
        for (i, j) in self.jumps.iter().enumerate() {
            validate_host(j).map_err(|reason| {
                msg!(
                    "err.conn.jumpInvalid",
                    "跳板机 {n}：{reason}",
                    n = i + 1,
                    reason
                )
            })?;
        }
        Ok(())
    }

    /// 清掉密码和登录前填入的私钥；导入时的私钥文件路径不动。
    pub fn clear_secrets(&mut self) {
        for h in self.hosts_mut() {
            h.password.clear();
            h.key_data.clear();
            if h.key_file.is_empty() {
                h.passphrase.clear();
            }
        }
    }

    pub fn hosts_mut(&mut self) -> impl Iterator<Item = &mut SshHost> {
        std::iter::once(&mut self.server).chain(&mut self.jumps)
    }

    /// 用到的密钥（密钥管理里的 ID）。
    pub fn key_ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.server)
            .chain(&self.jumps)
            .filter(|h| h.auth == SshAuth::Key && !h.key_id.is_empty())
            .map(|h| h.key_id.as_str())
    }

    /// 要保存的密码：(凭据种类, 值)，只有密码认证的主机有；跳板机的种类带它的 ID，增删跳板机时不会错位。
    /// 私钥密码跟着密钥保存在密钥管理里。
    pub fn secrets_mut(&mut self) -> Vec<(String, &mut String)> {
        let hosts = std::iter::once(("ssh".to_string(), &mut self.server))
            .chain(self.jumps.iter_mut().map(|j| (format!("jump.{}", j.id), j)));
        hosts
            .filter(|(_, h)| h.auth == SshAuth::Password)
            .map(|(prefix, h)| (format!("{prefix}.password"), &mut h.password))
            .collect()
    }

    /// 登录的主机、用户、认证方式、密钥和跳板机都相同（不比较名称和密码），导入时据此复用已有的配置。
    pub fn same_target(&self, other: &SshProfile) -> bool {
        let key = |h: &SshHost| {
            (
                h.host.to_lowercase(),
                h.port(),
                h.user.clone(),
                h.auth,
                h.key_id.clone(),
            )
        };
        key(&self.server) == key(&other.server)
            && self.jumps.len() == other.jumps.len()
            && self
                .jumps
                .iter()
                .zip(&other.jumps)
                .all(|(a, b)| key(a) == key(b))
    }
}

fn normalize_host(h: &mut SshHost) {
    trim(&mut h.host);
    trim(&mut h.user);
    trim(&mut h.key_id);
    trim(&mut h.key_file);
    if h.port == 22 {
        h.port = 0;
    }
    if h.auth != SshAuth::Password {
        h.password.clear();
    }
    if h.auth != SshAuth::Key {
        h.key_id.clear();
        h.key_file.clear();
        h.key_data.clear();
        h.passphrase.clear();
    }
}

fn validate_host(h: &SshHost) -> Result<(), Msg> {
    if h.host.is_empty() {
        return Err(msg!("err.conn.sshHostRequired", "SSH 主机不能为空"));
    }
    if h.user.is_empty() {
        return Err(msg!("err.conn.sshUserRequired", "SSH 用户名不能为空"));
    }
    if h.auth == SshAuth::Key && h.key_id.is_empty() && h.key_file.is_empty() {
        return Err(msg!("err.conn.sshKeyRequired", "请选择密钥"));
    }
    Ok(())
}

/// 密钥管理里的一个私钥。私钥内容和私钥密码不写入 keys.json，由 secrets 按 [`SshKey::secret_id`] 加密保存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SshKey {
    pub id: String,
    pub name: String,
    /// 如 ssh-ed25519、ssh-rsa、ecdsa-sha2-nistp256。
    pub algorithm: String,
    /// RSA 密钥的位数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits: Option<u32>,
    /// SHA256:xxxx，同一个私钥只保存一次。
    pub fingerprint: String,
    /// 私钥设置了密码。
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Local>>,
}

impl SshKey {
    pub fn secret_id(id: &str) -> String {
        format!("{}{id}", crate::secrets::KEY_ID_PREFIX)
    }
}

/// 导入私钥：从文件读出或粘贴的内容。name 为空时用私钥的备注，没有备注时用类型。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyImportReq {
    #[serde(default)]
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub passphrase: String,
}

fn trim(s: &mut String) {
    let t = s.trim();
    if t.len() != s.len() {
        *s = t.to_string();
    }
}

impl Connection {
    /// 实际使用的端口。
    pub fn port(&self) -> u16 {
        if self.port == 0 {
            self.default_port()
        } else {
            self.port
        }
    }

    /// 没有填写端口时用的端口，ClickHouse 加密和不加密的不一样。
    fn default_port(&self) -> u16 {
        self.kind
            .tls_port()
            .filter(|_| self.ssl.mode != SslMode::Disable)
            .unwrap_or(self.kind.default_port())
    }

    /// 读取旧版本保存或导出的连接：那时没有 proxy_mode，填了代理就是自定义代理。
    /// 新版本保存时不用代理就会清空 proxy，所以对新数据没有影响。
    pub fn upgrade(&mut self) {
        if self.proxy_mode.is_none() && self.proxy.enabled() {
            self.proxy_mode = ProxyMode::Custom;
        }
    }

    /// 去掉首尾空白、填充默认值，清掉当前类型用不到的字段。
    pub fn normalize(&mut self) {
        for s in [
            &mut self.name,
            &mut self.group,
            &mut self.color,
            &mut self.host,
            &mut self.user,
            &mut self.database,
            &mut self.file,
            &mut self.charset,
            &mut self.time_zone,
            &mut self.ssh_id,
        ] {
            trim(s);
        }
        if self.init_sql.trim().is_empty() {
            self.init_sql.clear();
        }
        let caps = self.kind.caps();
        if !caps.charset {
            self.charset.clear();
        }
        if !caps.time_zone {
            self.time_zone.clear();
        }
        if caps.model != DataModel::Sql {
            self.init_sql.clear();
        }
        if caps.model == DataModel::Search {
            let s = &mut self.search;
            s.path = normalize_path(&s.path);
            match s.auth {
                SearchAuth::None => {
                    self.user.clear();
                    self.password.clear();
                }
                SearchAuth::ApiKey | SearchAuth::Bearer => self.user.clear(),
                SearchAuth::Basic => {}
                SearchAuth::Aws => {
                    let a = &mut s.aws;
                    trim(&mut a.region);
                    a.region.make_ascii_lowercase();
                    a.session_token = a.session_token.trim().to_string();
                    if !a.temporary {
                        a.session_token.clear();
                    }
                }
            }
            if s.auth != SearchAuth::Aws {
                s.aws = AwsConfig::default();
            }
            if self.kind != DbKind::Elasticsearch && s.auth == SearchAuth::ApiKey {
                s.auth = SearchAuth::Basic;
            }
            self.database.clear();
            self.show_databases.clear();
        } else {
            self.search = SearchConfig::default();
        }
        if self.kind == DbKind::Oracle {
            trim(&mut self.oracle.service);
            // 默认的模式就是登录的用户。
            self.database.clear();
            self.normalize_oracle();
        } else {
            self.oracle = OracleOptions::default();
        }
        if self.kind == DbKind::Mssql {
            self.normalize_mssql();
        } else {
            self.mssql = MssqlOptions::default();
        }
        if self.kind == DbKind::Clickhouse {
            self.clickhouse.path = normalize_path(&self.clickhouse.path);
        } else {
            self.clickhouse = ClickhouseConfig::default();
        }
        if caps.model == DataModel::KeyValue {
            if self.kv.scan_count == 0 {
                self.kv.scan_count = DEFAULT_SCAN_COUNT;
            }
            let s = &mut self.kv.sentinel;
            trim(&mut s.master);
            if s.master.is_empty() {
                *s = SentinelConfig::default();
            } else {
                trim(&mut s.user);
                s.nodes.iter_mut().for_each(trim);
                s.nodes.retain(|n| !n.is_empty());
                s.nodes.dedup();
            }
            let c = &mut self.kv.cluster;
            if !c.enabled || self.kv.sentinel.enabled() {
                *c = ClusterConfig::default();
            } else {
                c.nodes.iter_mut().for_each(trim);
                c.nodes.retain(|n| !n.is_empty());
                c.nodes.dedup();
                // Cluster 只有 0 号数据库。
                self.database.clear();
            }
        } else {
            self.kv = KvConfig::default();
        }
        if !caps.ssl_prefer && self.ssl.mode == SslMode::Prefer {
            self.ssl.mode = SslMode::Disable;
        }
        self.show_databases.iter_mut().for_each(trim);
        self.show_databases.retain(|d| !d.is_empty());
        self.show_databases.dedup();
        if caps.model == DataModel::Sql && caps.databases {
            normalize_db_groups(&mut self.db_groups);
        } else {
            self.db_groups.clear();
        }
        if self.connect_timeout == 0 {
            self.connect_timeout = DEFAULT_CONNECT_TIMEOUT;
        }
        if self.kind.is_file() {
            self.host.clear();
            self.port = 0;
            self.user.clear();
            self.password.clear();
            self.database.clear();
            self.show_databases.clear();
            self.save_password = true;
            self.keepalive = 0;
            self.ssh_id.clear();
            self.ssh = None;
            self.ssl = SslConfig::default();
            self.proxy_mode = ProxyMode::None;
            self.proxy = ProxyConfig::default();
        } else {
            self.file.clear();
            // 填了实例名时，端口为 0 表示向 SQL Server Browser 查询。
            if self.port == self.default_port() && self.mssql.instance.is_empty() {
                self.port = 0;
            }
            if let Some(p) = &mut self.ssh {
                p.normalize();
            }
            for s in [
                &mut self.ssl.ca_file,
                &mut self.ssl.cert_file,
                &mut self.ssl.key_file,
            ] {
                trim(s);
            }
            if self.ssl.pkcs12() {
                self.ssl.key_file.clear();
            } else if !self.ssl_password() {
                self.ssl.password.clear();
            }
            if self.proxy_mode == ProxyMode::Custom && self.proxy.enabled() {
                trim(&mut self.proxy.host);
                trim(&mut self.proxy.user);
                if self.proxy.user.is_empty() {
                    self.proxy.password.clear();
                }
            } else {
                if self.proxy_mode == ProxyMode::Custom {
                    self.proxy_mode = ProxyMode::None;
                }
                self.proxy = ProxyConfig::default();
            }
        }
        if !self.save_password {
            self.password.clear();
        }
        if self.name.is_empty() {
            self.name = self.default_name();
        }
    }

    /// 主机可以写成 `主机\实例名,端口`，拆开保存；清掉登录方式用不到的内容。
    fn normalize_mssql(&mut self) {
        if let Some((h, p)) = self.host.rsplit_once(',')
            && let Ok(p) = p.trim().parse::<u16>()
        {
            self.port = p;
            self.host = h.trim_end().to_string();
        }
        if let Some((h, i)) = self.host.split_once('\\') {
            self.mssql.instance = i.to_string();
            self.host = h.to_string();
        }
        let o = &mut self.mssql;
        for s in [&mut o.instance, &mut o.tenant, &mut o.client_id, &mut o.spn] {
            trim(s);
        }
        // 默认实例就是没有实例名。
        if o.instance.eq_ignore_ascii_case("MSSQLSERVER") {
            o.instance.clear();
        }
        match o.auth {
            MssqlAuth::Windows => {
                self.user.clear();
                self.password.clear();
                self.save_password = true;
            }
            MssqlAuth::EntraInteractive => {
                self.password.clear();
                self.save_password = true;
            }
            MssqlAuth::Sql | MssqlAuth::EntraPrincipal => {}
        }
        if !o.auth.entra() {
            o.tenant.clear();
        }
        if o.auth != MssqlAuth::EntraInteractive {
            o.client_id.clear();
        }
        if o.auth != MssqlAuth::Windows {
            o.spn.clear();
        }
        // TDS 8.0 一定校验证书。校验时用系统信任的 CA，并且一定核对主机名，没有单独的 VerifyCa。
        if o.strict || self.ssl.mode.verify() {
            self.ssl.mode = SslMode::VerifyFull;
        }
        self.ssl.ca_file.clear();
        self.ssl.cert_file.clear();
        self.ssl.key_file.clear();
        self.ssl.password.clear();
    }

    /// Oracle 的加密：校验 CA，或者再核对服务器名称。填了连接描述时，是否加密由里面的协议决定。
    fn normalize_oracle(&mut self) {
        let o = &mut self.oracle;
        for s in [
            &mut o.client_dir,
            &mut o.descriptor,
            &mut o.wallet_dir,
            &mut o.cert_dn,
        ] {
            trim(s);
        }
        let mut ssl = SslConfig {
            mode: match self.ssl.mode {
                SslMode::Disable | SslMode::Prefer => SslMode::Disable,
                SslMode::Require | SslMode::VerifyCa => SslMode::VerifyCa,
                SslMode::VerifyFull => SslMode::VerifyFull,
            },
            password: std::mem::take(&mut self.ssl.password),
            ..Default::default()
        };
        if let Some(d) = oracle::net::Descriptor::parse(&o.descriptor) {
            if let Some(a) = d.addresses().into_iter().next() {
                self.host = a.host;
                self.port = a.port;
            }
            (o.service, o.sid) = d.service().unwrap_or_default();
            ssl.mode = match ssl.mode {
                _ if !d.tls() => SslMode::Disable,
                SslMode::Disable if d.dn_match() => SslMode::VerifyFull,
                SslMode::Disable => SslMode::VerifyCa,
                m => m,
            };
        }
        if ssl.mode == SslMode::Disable {
            o.wallet_dir.clear();
        }
        if ssl.mode != SslMode::VerifyFull {
            o.cert_dn.clear();
        }
        self.ssl = ssl;
    }

    /// 有客户端证书（PKCS#12）、达梦的国密私钥或 Oracle 钱包的密码要保存。
    fn ssl_password(&self) -> bool {
        self.ssl.mode != SslMode::Disable
            && (self.ssl.pkcs12()
                || !self.oracle.wallet_dir.is_empty()
                || self.kind == DbKind::Dameng && !self.ssl.key_file.is_empty())
    }

    fn default_name(&self) -> String {
        if self.kind.is_file() {
            return std::path::Path::new(&self.file)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        if self.port == 0 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn validate(&self) -> Result<(), Msg> {
        if self.kind.is_file() {
            if self.file.is_empty() {
                return Err(msg!("err.conn.fileRequired", "请选择数据库文件"));
            }
        } else {
            if self.kind == DbKind::Oracle
                && !self.oracle.descriptor.is_empty()
                && oracle::net::Descriptor::parse(&self.oracle.descriptor).is_none()
            {
                let value = &self.oracle.descriptor;
                if !value.contains('(') {
                    return Err(msg!(
                        "err.conn.oracleAlias",
                        "没有找到 TNS 别名“{value}”，请从 tnsnames.ora 选择，或填写完整的连接描述",
                        value
                    ));
                }
                return Err(msg!(
                    "err.conn.oracleDescriptor",
                    "连接描述无法识别，应写成 (DESCRIPTION=(ADDRESS=(PROTOCOL=…)(HOST=…)(PORT=…))(CONNECT_DATA=…))，并且括号要配对"
                ));
            }
            if self.host.is_empty() {
                return Err(msg!("err.conn.hostRequired", "主机不能为空"));
            }
            if self.user.is_empty() && !self.kind.caps().optional_user {
                return Err(msg!("err.conn.userRequired", "用户名不能为空"));
            }
            if self.kind == DbKind::Mssql {
                let principal = self.mssql.auth == MssqlAuth::EntraPrincipal;
                if self.user.is_empty() && (principal || self.mssql.auth == MssqlAuth::Sql) {
                    return Err(msg!("err.conn.userRequired", "用户名不能为空"));
                }
                if principal && self.mssql.tenant.is_empty() {
                    return Err(msg!("err.conn.mssqlTenant", "用服务主体登录时要填写租户"));
                }
                let tunneled =
                    !self.ssh_id.is_empty() || self.ssh.is_some() || !self.proxy_mode.is_none();
                if self.port == 0 && !self.mssql.instance.is_empty() && tunneled {
                    return Err(msg!(
                        "err.conn.mssqlPort",
                        "经 SSH 隧道或代理连接时查询不到实例的端口，请填写端口"
                    ));
                }
            }
            if self.kind == DbKind::Oracle && self.oracle.cert_dn.contains('"') {
                let value = &self.oracle.cert_dn;
                return Err(msg!(
                    "err.conn.oracleCertDn",
                    "证书 DN 不能包含引号：{value}",
                    value
                ));
            }
            if self.kind == DbKind::Oracle && self.oracle.descriptor.is_empty() {
                if self.oracle.service.is_empty() {
                    return Err(msg!("err.conn.oracleServiceRequired", "请填写服务名或 SID"));
                }
                let names = [&self.host, &self.oracle.service];
                if let Some(value) = names.into_iter().find(|s| !oracle::valid_name(s)) {
                    return Err(msg!(
                        "err.conn.oracleNameInvalid",
                        "主机和服务名不能包含空格、括号、等号或引号：{value}",
                        value
                    ));
                }
            }
            if self.kind.caps().model == DataModel::KeyValue {
                let bad = std::iter::once(&self.database)
                    .filter(|d| !d.is_empty())
                    .chain(&self.show_databases)
                    .find(|d| d.parse::<u32>().is_err());
                if let Some(value) = bad {
                    return Err(msg!(
                        "err.conn.dbNumberInvalid",
                        "数据库应填写编号，例如 0：{value}",
                        value
                    ));
                }
            }
            if let Some(p) = &self.ssh {
                p.validate()?;
            }
            if self.proxy.enabled() && (self.proxy.host.is_empty() || self.proxy.port == 0) {
                return Err(msg!("err.conn.proxyRequired", "请填写代理的主机和端口"));
            }
            if !self.ssl.pkcs12() && self.ssl.cert_file.is_empty() != self.ssl.key_file.is_empty() {
                return Err(msg!(
                    "err.conn.sslPairRequired",
                    "客户端证书和客户端私钥需要同时填写"
                ));
            }
        }
        if self.connect_timeout > MAX_CONNECT_TIMEOUT {
            let (value, max) = (self.connect_timeout, MAX_CONNECT_TIMEOUT);
            return Err(msg!(
                "err.conn.timeoutInvalid",
                "连接超时应在 1 到 {max} 秒之间：{value}",
                max,
                value
            ));
        }
        if self.keepalive > MAX_KEEPALIVE {
            let (value, max) = (self.keepalive, MAX_KEEPALIVE);
            return Err(msg!(
                "err.conn.keepaliveInvalid",
                "保活间隔应在 0 到 {max} 秒之间：{value}",
                max,
                value
            ));
        }
        if self.kv.command_timeout > MAX_COMMAND_TIMEOUT {
            let (value, max) = (self.kv.command_timeout, MAX_COMMAND_TIMEOUT);
            return Err(msg!(
                "err.conn.commandTimeoutInvalid",
                "命令超时应在 0 到 {max} 秒之间：{value}",
                max,
                value
            ));
        }
        if !(10..=MAX_SCAN_COUNT).contains(&self.kv.scan_count) {
            let (value, max) = (self.kv.scan_count, MAX_SCAN_COUNT);
            return Err(msg!(
                "err.conn.scanCountInvalid",
                "每次扫描的数量应在 10 到 {max} 之间：{value}",
                max,
                value
            ));
        }
        let s = &self.kv.sentinel;
        if s.nodes.len() + 1 > MAX_SENTINELS {
            let max = MAX_SENTINELS;
            return Err(msg!(
                "err.conn.sentinelTooMany",
                "最多填写 {max} 个 Sentinel",
                max
            ));
        }
        if let Some(value) = s
            .nodes
            .iter()
            .find(|n| parse_addr(n, SENTINEL_PORT).is_none())
        {
            return Err(msg!(
                "err.conn.sentinelAddrInvalid",
                "Sentinel 地址应写成 主机:端口：{value}",
                value
            ));
        }
        let c = &self.kv.cluster;
        if c.nodes.len() + 1 > MAX_SEEDS {
            let max = MAX_SEEDS;
            return Err(msg!(
                "err.conn.clusterTooMany",
                "最多填写 {max} 个种子节点",
                max
            ));
        }
        if let Some(value) = c.nodes.iter().find(|n| parse_addr(n, REDIS_PORT).is_none()) {
            return Err(msg!(
                "err.conn.clusterAddrInvalid",
                "节点地址应写成 主机:端口：{value}",
                value
            ));
        }
        if (self.kind.caps().model == DataModel::Search || self.kind == DbKind::Clickhouse)
            && self.host.contains(|c: char| c == '/' || c.is_whitespace())
        {
            return Err(msg!(
                "err.conn.searchHostInvalid",
                "主机只填写主机名或 IP，不带 http:// 和路径；要填写完整地址请切换到 URL"
            ));
        }
        let path = if self.kind == DbKind::Clickhouse {
            &self.clickhouse.path
        } else {
            &self.search.path
        };
        if !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-_.~%".contains(c))
        {
            let value = path;
            return Err(msg!(
                "err.conn.searchPathInvalid",
                "路径前缀只能包含字母、数字和 /-_.~%：{value}",
                value
            ));
        }
        if self.search.auth == SearchAuth::Aws {
            let a = &self.search.aws;
            if self.user.is_empty() {
                return Err(msg!("err.conn.awsKeyRequired", "请填写 Access Key ID"));
            }
            if !a
                .region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                let value = &a.region;
                return Err(msg!(
                    "err.conn.awsRegionInvalid",
                    "区域应写成 us-east-1 这样的代码：{value}",
                    value
                ));
            }
            if a.region.is_empty()
                && crate::core::search::aws::region_from_host(&self.host).is_none()
            {
                return Err(msg!(
                    "err.conn.awsRegionRequired",
                    "无法从地址识别区域，请填写区域，例如 us-east-1"
                ));
            }
        }
        if self.kv.separator.chars().count() > MAX_SEPARATOR_LEN {
            let max = MAX_SEPARATOR_LEN;
            return Err(msg!(
                "err.conn.separatorInvalid",
                "分隔符最多 {max} 个字符",
                max
            ));
        }
        if !self.charset.is_empty() && !self.kind.charsets().contains(&self.charset.as_str()) {
            let value = &self.charset;
            return Err(msg!(
                "err.conn.charsetInvalid",
                "不支持的字符集：{value}",
                value
            ));
        }
        if !self
            .time_zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-:/_".contains(c))
        {
            let value = &self.time_zone;
            return Err(msg!(
                "err.conn.timeZoneInvalid",
                "时区格式不正确，例如 +08:00 或 Asia/Shanghai：{value}",
                value
            ));
        }
        Ok(())
    }

    pub fn clear_secrets(&mut self) {
        self.password.clear();
        if let Some(p) = &mut self.ssh {
            p.clear_secrets();
        }
        self.proxy.password.clear();
        self.ssl.password.clear();
        self.kv.sentinel.password.clear();
        self.search.aws.session_token.clear();
    }

    /// 要保存的密码类字段：(凭据种类, 值)。数据库密码只在勾选保存密码时保存，代理等的密码只在用到时保存。
    /// SSH 的密码随 SSH 配置保存，见 [`SshProfile::secrets_mut`]。
    pub fn secrets_mut(&mut self) -> Vec<(String, &mut String)> {
        let mut out = Vec::new();
        if self.kind.is_file() {
            return out;
        }
        let ssl = self.ssl_password();
        if self.save_password {
            out.push((crate::secrets::PASSWORD.to_string(), &mut self.password));
        }
        if self.proxy_mode == ProxyMode::Custom && !self.proxy.user.is_empty() {
            out.push(("proxy.password".to_string(), &mut self.proxy.password));
        }
        if ssl {
            out.push(("ssl.password".to_string(), &mut self.ssl.password));
        }
        if self.kv.sentinel.enabled() {
            out.push((
                "sentinel.password".to_string(),
                &mut self.kv.sentinel.password,
            ));
        }
        if self.search.auth == SearchAuth::Aws && self.search.aws.temporary {
            out.push((
                "aws.sessionToken".to_string(),
                &mut self.search.aws.session_token,
            ));
        }
        out
    }
}

/// 返回给前端的连接：不包含密码，只告诉前端是否已保存。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnView {
    #[serde(flatten)]
    pub conn: Connection,
    pub has_password: bool,
    /// 已保存的密码种类（见 [`Connection::secrets_mut`]），编辑时据此提示“留空保持不变”。
    pub saved_secrets: Vec<String>,
    pub caps: Capabilities,
}

/// 等待用户确认的 SSH 主机指纹。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyPrompt {
    pub request_id: String,
    /// 测试尚未保存的连接时为空。
    pub conn_id: String,
    pub conn_name: String,
    pub host: String,
    pub key_type: String,
    pub fingerprint: String,
}

/// 新建或修改连接。编辑已有连接时，密码留空表示保持原值。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SaveConnReq {
    #[serde(flatten)]
    pub conn: Connection,
    #[serde(default)]
    pub clear_password: bool,
}

/// 测试连接的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub elapsed_ms: u64,
    pub server_version: String,
    /// Redis 的部署方式：standalone、cluster、sentinel。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 连上了但需要提醒的情况，如搜索引擎的类型和连接类型不一致。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Msg>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn mysql(id: &str, group: &str) -> Connection {
        Connection {
            id: id.into(),
            name: id.into(),
            kind: DbKind::Mysql,
            group: group.into(),
            host: "127.0.0.1".into(),
            user: "root".into(),
            password: "pw".into(),
            save_password: true,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            ..Default::default()
        }
    }

    #[test]
    fn normalize_fills_defaults() {
        let mut c = Connection {
            kind: DbKind::Postgres,
            host: " db.local ".into(),
            port: 5432,
            user: "u".into(),
            show_databases: vec![" a ".into(), "".into(), "a".into()],
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.host, "db.local");
        assert_eq!(c.port, 0);
        assert_eq!(c.port(), 5432);
        assert_eq!(c.name, "db.local");
        assert_eq!(c.show_databases, ["a"]);
        assert_eq!(c.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
        assert!(c.validate().is_ok());

        let mut s = Connection {
            kind: DbKind::Sqlite,
            host: "x".into(),
            file: "/data/app.db".into(),
            ..Default::default()
        };
        s.normalize();
        assert!(s.host.is_empty());
        assert_eq!(s.name, "app");
        assert!(s.secrets_mut().is_empty());
    }

    #[test]
    fn normalize_oracle() {
        let mut c = Connection {
            kind: DbKind::Oracle,
            host: "db.local".into(),
            port: 1521,
            user: "hr".into(),
            oracle: OracleOptions {
                service: " FREEPDB1 ".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        c.normalize();
        assert_eq!((c.port, c.oracle.service.as_str()), (0, "FREEPDB1"));
        assert!(c.validate().is_ok());
        c.oracle.service = "a)(b".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.oracleNameInvalid");
        c.oracle.service.clear();
        assert_eq!(
            c.validate().unwrap_err().i18n,
            "err.conn.oracleServiceRequired"
        );
        c.kind = DbKind::Mysql;
        c.oracle.sid = true;
        c.normalize();
        assert!(c.oracle.is_default());
        assert!(!serde_json::to_string(&c).unwrap().contains("oracle"));
    }

    #[test]
    fn oracle_security() {
        let mut c = Connection {
            kind: DbKind::Oracle,
            host: "db".into(),
            user: "u".into(),
            save_password: true,
            ssl: SslConfig {
                mode: SslMode::VerifyFull,
                ca_file: "/ca.pem".into(),
                password: "pw".into(),
                ..Default::default()
            },
            oracle: OracleOptions {
                service: "s".into(),
                wallet_dir: " /w ".into(),
                cert_dn: "CN=db".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        c.normalize();
        c.validate().unwrap();
        assert_eq!(
            (c.oracle.wallet_dir.as_str(), c.ssl.ca_file.as_str()),
            ("/w", "")
        );
        let kinds = |c: &mut Connection| -> Vec<String> {
            c.secrets_mut().into_iter().map(|(k, _)| k).collect()
        };
        assert_eq!(kinds(&mut c), ["password", "ssl.password"]);
        c.ssl.mode = SslMode::Disable;
        c.normalize();
        assert!(c.oracle.wallet_dir.is_empty() && c.oracle.cert_dn.is_empty());
        assert_eq!(kinds(&mut c), ["password"]);
        assert!(c.ssl.password.is_empty());

        // 连接描述决定是否加密，主机和服务名跟着它。
        c.oracle.descriptor = "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCPS)(HOST=h)(PORT=1522))\
             (CONNECT_DATA=(SID=X))(SECURITY=(SSL_SERVER_DN_MATCH=NO)))"
            .into();
        c.normalize();
        c.validate().unwrap();
        assert_eq!((c.host.as_str(), c.port), ("h", 1522));
        assert_eq!((c.oracle.service.as_str(), c.oracle.sid), ("X", true));
        assert_eq!(c.ssl.mode, SslMode::VerifyCa);
        c.oracle.descriptor = "(DESCRIPTION=(ADDRESS=(HOST=h))".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.oracleDescriptor");
        c.oracle.descriptor = "orcl".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.oracleAlias");
    }

    /// 只有达梦的 PEM 私钥可以加密，密码要留下来；其他数据库和不加密时清掉。
    #[test]
    fn key_password() {
        let saved = |kind: DbKind, mode: SslMode, key: &str| {
            let mut c = Connection {
                kind,
                host: "db".into(),
                ssl: SslConfig {
                    mode,
                    cert_file: "/client.pem".into(),
                    key_file: key.into(),
                    password: "1234".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            c.normalize();
            let listed = c.secrets_mut().iter().any(|(k, _)| k == "ssl.password");
            assert_eq!(listed, !c.ssl.password.is_empty());
            listed
        };
        assert!(saved(DbKind::Dameng, SslMode::VerifyFull, "/key.pem"));
        assert!(!saved(DbKind::Dameng, SslMode::VerifyFull, " "));
        assert!(!saved(DbKind::Dameng, SslMode::Disable, "/key.pem"));
        assert!(!saved(DbKind::Postgres, SslMode::VerifyFull, "/key.pem"));
    }

    #[test]
    fn normalize_search() {
        let mut c = Connection {
            kind: DbKind::Opensearch,
            host: "es.local".into(),
            user: "u".into(),
            password: "pw".into(),
            database: "x".into(),
            init_sql: "SELECT 1".into(),
            search: SearchConfig {
                auth: SearchAuth::ApiKey,
                path: " es/v1/ ".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.search.path, "/es/v1");
        assert_eq!(c.search.auth, SearchAuth::Basic, "OpenSearch 没有 API Key");
        assert!(c.database.is_empty() && c.init_sql.is_empty());
        assert!(c.validate().is_ok());

        c.kind = DbKind::Elasticsearch;
        c.search.auth = SearchAuth::ApiKey;
        c.normalize();
        assert_eq!((c.search.auth, c.user.as_str()), (SearchAuth::ApiKey, ""));
        c.search.auth = SearchAuth::None;
        c.normalize();
        assert!(c.password.is_empty());

        c.search.path = "/a b".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.searchPathInvalid");
        c.search.path.clear();
        c.host = "http://es.local".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.searchHostInvalid");

        let mut m = mysql("m", "");
        m.search.path = "/es".into();
        m.normalize();
        assert!(m.search.is_default());
    }

    #[test]
    fn normalize_search_aws() {
        let mut c = Connection {
            kind: DbKind::Opensearch,
            host: "search-logs.us-east-1.es.amazonaws.com".into(),
            user: " AKID ".into(),
            password: "secret".into(),
            search: SearchConfig {
                auth: SearchAuth::Aws,
                aws: AwsConfig {
                    region: " EU-West-1 ".into(),
                    temporary: true,
                    session_token: " tok ".into(),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.user, "AKID");
        assert_eq!(c.search.aws.region, "eu-west-1");
        assert_eq!(c.search.aws.session_token, "tok");
        assert!(c.secrets_mut().iter().any(|(k, _)| k == "aws.sessionToken"));
        assert!(c.validate().is_ok());

        c.search.aws.region.clear();
        assert!(c.validate().is_ok(), "区域从地址识别");
        c.host = "es.example.com".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.awsRegionRequired");
        c.search.aws.region = "us_east".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.awsRegionInvalid");
        c.search.aws.region = "us-east-1".into();
        c.user.clear();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.awsKeyRequired");

        c.search.aws.temporary = false;
        c.normalize();
        assert!(c.search.aws.session_token.is_empty());
        assert!(!c.secrets_mut().iter().any(|(k, _)| k == "aws.sessionToken"));

        c.search.auth = SearchAuth::Basic;
        c.normalize();
        assert!(c.search.aws.is_default());
    }

    #[test]
    fn normalize_db_groups() {
        let g = |name: &str, dbs: &[&str]| DbGroup {
            name: name.into(),
            databases: dbs.iter().map(|d| d.to_string()).collect(),
        };
        let mut c = mysql("a", "");
        c.db_groups = vec![
            g(" biz ", &["a", "b", "a"]),
            g("", &["c"]),
            g("biz", &["d"]),
            g("log", &["b", "", "e"]),
            g("empty", &[]),
        ];
        c.normalize();
        assert_eq!(
            c.db_groups,
            [g("biz", &["a", "b"]), g("log", &["e"]), g("empty", &[])]
        );
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["dbGroups"][2], serde_json::json!({ "name": "empty" }));

        let mut s = Connection {
            kind: DbKind::Sqlite,
            file: "a.db".into(),
            db_groups: vec![g("x", &["main"])],
            ..Default::default()
        };
        s.normalize();
        assert!(s.db_groups.is_empty());
        let mut r = Connection {
            kind: DbKind::Redis,
            host: "h".into(),
            db_groups: vec![g("x", &["0"])],
            ..Default::default()
        };
        r.normalize();
        assert!(r.db_groups.is_empty());
    }

    #[test]
    fn validation() {
        let mut c = mysql("a", "");
        c.host.clear();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.hostRequired");
        let c = Connection {
            kind: DbKind::Sqlite,
            ..Default::default()
        };
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.fileRequired");
        let mut c = mysql("a", "");
        c.charset = "klingon".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.charsetInvalid");
        c.charset = "gbk".into();
        c.time_zone = "+08:00'; DROP".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.timeZoneInvalid");
        c.time_zone = "America/Port-au-Prince".into();
        c.keepalive = MAX_KEEPALIVE + 1;
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.keepaliveInvalid");
        c.keepalive = 60;
        assert!(c.validate().is_ok());
    }

    #[test]
    fn addr() {
        assert_eq!(parse_addr("h", 26379), Some(("h".into(), 26379)));
        assert_eq!(parse_addr(" h:26380 ", 26379), Some(("h".into(), 26380)));
        assert_eq!(parse_addr("[::1]:7000", 26379), Some(("::1".into(), 7000)));
        assert_eq!(parse_addr("[::1]", 26379), Some(("::1".into(), 26379)));
        assert_eq!(
            parse_addr("fe80::1", 26379),
            Some(("fe80::1".into(), 26379))
        );
        for bad in ["", "h:0", "h:x", ":1", "[::1]x", "a b:1"] {
            assert_eq!(parse_addr(bad, 26379), None, "{bad}");
        }
    }

    #[test]
    fn kv_options() {
        let mut c = Connection {
            kind: DbKind::Redis,
            host: "h".into(),
            kv: KvConfig {
                command_timeout: 0,
                separator: "/".into(),
                scan_count: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.kv.scan_count, DEFAULT_SCAN_COUNT);
        assert_eq!(c.kv.command_timeout(), None);
        assert!(c.validate().is_ok());
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["kv"]["separator"], "/");
        c.kv.separator = "123456789".into();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.separatorInvalid");
        c.kv.separator = ":".into();
        c.kv.scan_count = 5;
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.scanCountInvalid");
        c.kv.scan_count = DEFAULT_SCAN_COUNT;
        c.kv.command_timeout = MAX_COMMAND_TIMEOUT + 1;
        assert_eq!(
            c.validate().unwrap_err().i18n,
            "err.conn.commandTimeoutInvalid"
        );
        c.kv.command_timeout = DEFAULT_COMMAND_TIMEOUT;
        assert!(c.kv.is_default());
        assert!(serde_json::to_value(&c).unwrap().get("kv").is_none());

        c.kv.sentinel = SentinelConfig {
            master: " mymaster ".into(),
            nodes: vec![" s2:26380 ".into(), "".into(), "[::1]".into()],
            password: "pw".into(),
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.kv.sentinel.master, "mymaster");
        assert_eq!(c.kv.sentinel.nodes, ["s2:26380", "[::1]"]);
        assert!(c.validate().is_ok());
        assert!(
            c.secrets_mut()
                .iter()
                .any(|(k, _)| k == "sentinel.password")
        );
        c.kv.sentinel.nodes.push("s3:x".into());
        assert_eq!(
            c.validate().unwrap_err().i18n,
            "err.conn.sentinelAddrInvalid"
        );
        c.kv.sentinel.master = "  ".into();
        c.normalize();
        assert!(c.kv.sentinel.is_off());

        c.kv.cluster = ClusterConfig {
            enabled: true,
            nodes: vec![" n2:7001 ".into(), "".into(), "n2:7001".into()],
        };
        c.normalize();
        assert_eq!(c.kv.cluster.nodes, ["n2:7001"]);
        assert!(c.validate().is_ok());
        c.kv.cluster.nodes.push("n3:x".into());
        assert_eq!(
            c.validate().unwrap_err().i18n,
            "err.conn.clusterAddrInvalid"
        );
        c.kv.cluster.enabled = false;
        c.normalize();
        assert!(c.kv.cluster.is_off());

        // 其他类型丢掉 Redis 的选项。
        let mut m = mysql("a", "");
        m.kv.separator = "/".into();
        m.normalize();
        assert!(m.kv.is_default());
    }

    #[test]
    fn normalize_session_params() {
        let mut c = Connection {
            kind: DbKind::Postgres,
            host: "h".into(),
            user: "u".into(),
            charset: "gbk".into(),
            time_zone: " UTC ".into(),
            init_sql: " \n ".into(),
            keepalive: 30,
            ..Default::default()
        };
        c.normalize();
        assert_eq!(
            (
                c.charset.as_str(),
                c.time_zone.as_str(),
                c.init_sql.as_str()
            ),
            ("", "UTC", "")
        );
        assert_eq!(c.keepalive, 30);
        let mut s = Connection {
            kind: DbKind::Sqlite,
            file: "a.db".into(),
            time_zone: "UTC".into(),
            keepalive: 30,
            init_sql: "PRAGMA foreign_keys = ON".into(),
            ..Default::default()
        };
        s.normalize();
        assert_eq!((s.time_zone.as_str(), s.keepalive), ("", 0));
        assert_eq!(s.init_sql, "PRAGMA foreign_keys = ON");
    }

    #[test]
    fn proxy_modes() {
        use crate::core::proxy::ProxyKind;
        let custom = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: " 127.0.0.1 ".into(),
            port: 1080,
            user: "u".into(),
            password: "pw".into(),
        };

        // 旧版本只有 proxy，读取时当作自定义代理。
        let mut old = mysql("a", "");
        old.proxy = custom.clone();
        let mut v = serde_json::to_value(&old).unwrap();
        assert!(v.get("proxyMode").is_none());
        v["proxy"]["password"] = "".into();
        let mut c: Connection = serde_json::from_value(v).unwrap();
        c.upgrade();
        c.normalize();
        assert_eq!(c.proxy_mode, ProxyMode::Custom);
        assert_eq!(c.proxy.host, "127.0.0.1");
        assert!(c.secrets_mut().iter().any(|(k, _)| k == "proxy.password"));

        // 默认代理和不用代理时丢掉自定义的内容，不保存代理密码。
        for mode in [ProxyMode::Default, ProxyMode::None] {
            let mut c = mysql("a", "");
            c.proxy_mode = mode;
            c.proxy = custom.clone();
            c.normalize();
            assert_eq!((c.proxy_mode, c.proxy.is_off()), (mode, true));
            assert!(!c.secrets_mut().iter().any(|(k, _)| k == "proxy.password"));
            c.upgrade();
            assert_eq!(c.proxy_mode, mode, "新数据不受 upgrade 影响");
        }
        let v = serde_json::to_value({
            let mut c = mysql("a", "");
            c.proxy_mode = ProxyMode::Default;
            c
        })
        .unwrap();
        assert_eq!(v["proxyMode"], "default");

        // 自定义代理没有选类型时当作不用代理。
        let mut c = mysql("a", "");
        c.proxy_mode = ProxyMode::Custom;
        c.normalize();
        assert_eq!(c.proxy_mode, ProxyMode::None);

        let mut c = mysql("a", "");
        c.proxy_mode = ProxyMode::Custom;
        c.proxy = ProxyConfig {
            kind: ProxyKind::Http,
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.validate().unwrap_err().i18n, "err.conn.proxyRequired");

        let mut s = Connection {
            kind: DbKind::Sqlite,
            file: "a.db".into(),
            proxy_mode: ProxyMode::Default,
            ..Default::default()
        };
        s.normalize();
        assert_eq!(s.proxy_mode, ProxyMode::None);
    }

    #[test]
    fn ssh_profile() {
        let host = |host: &str, auth| SshHost {
            host: host.into(),
            port: 22,
            user: " ops ".into(),
            auth,
            key_id: " k1 ".into(),
            password: "pw".into(),
            ..Default::default()
        };
        let mut p = SshProfile {
            server: host(" bastion ", SshAuth::Password),
            jumps: vec![host("j1", SshAuth::Key), host("j2", SshAuth::Agent)],
            ..Default::default()
        };
        p.normalize();
        assert_eq!(p.name, "ops@bastion");
        assert_eq!((p.server.port, p.server.key_id.as_str()), (0, ""));
        assert_eq!(
            (p.jumps[0].key_id.as_str(), p.jumps[0].password.as_str()),
            ("k1", "")
        );
        assert!(p.jumps.iter().all(|j| !j.id.is_empty()));
        assert!(p.validate().is_ok());
        assert_eq!(p.key_ids().collect::<Vec<_>>(), ["k1"]);
        let kinds: Vec<String> = p.secrets_mut().into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, ["ssh.password"], "私钥密码跟着密钥保存");

        let mut q = p.clone();
        q.name = "other".into();
        q.server.host = "BASTION".into();
        q.clear_secrets();
        assert!(p.same_target(&q), "名称、大小写和密码不影响");
        let mut other_key = q.clone();
        other_key.jumps[0].key_id = "k2".into();
        assert!(!p.same_target(&other_key));
        q.jumps.pop();
        assert!(!p.same_target(&q));

        p.server.user.clear();
        assert_eq!(p.validate().unwrap_err().i18n, "err.conn.sshUserRequired");
        p.server.user = "u".into();
        p.jumps[1].host.clear();
        assert_eq!(p.validate().unwrap_err().i18n, "err.conn.jumpInvalid");

        // 文件类型的连接不用 SSH。
        let mut s = Connection {
            kind: DbKind::Sqlite,
            file: "a.db".into(),
            ssh_id: "x".into(),
            ..Default::default()
        };
        s.normalize();
        assert!(s.ssh_id.is_empty());
    }

    #[test]
    fn deserialize_defaults() {
        let c: Connection = serde_json::from_str(r#"{"id":"x","kind":"postgres"}"#).unwrap();
        assert!(c.save_password);
        assert_eq!(c.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
        assert_eq!(c.kind, DbKind::Postgres);
    }
}
