//! 表结构模型：各驱动把表读成 TableDef，表设计器修改后由 core/sql/design 生成 CREATE / ALTER。
//! 数据库不支持的项为空。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TableDef {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    /// 主键的列，按主键里的顺序。
    pub primary_key: Vec<String>,
    /// 主键约束名，没有时由数据库命名。
    pub primary_key_name: String,
    /// Oracle 主键的索引怎么分区，写法同 `IndexDef.partition`。
    pub primary_key_partition: String,
    /// 达梦的聚集主键：表按主键的顺序存放。
    pub primary_key_cluster: bool,
    pub indexes: Vec<IndexDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    pub checks: Vec<CheckDef>,
    /// MySQL 的表选项。
    pub engine: String,
    pub charset: String,
    pub collation: String,
    pub auto_increment: Option<u64>,
    pub comment: String,
    /// SQLite 写在右括号后面的 WITHOUT ROWID、STRICT，重建表时原样保留。
    pub options: String,
    /// MySQL 实际使用的行格式，如 `DYNAMIC`。没读到时为空。
    /// 不看建表语句里有没有写 `ROW_FORMAT`：默认格式下写没写，实际格式都一样。
    pub row_format: String,
    /// MySQL 的 `KEY_BLOCK_SIZE`。没写或为 0 时为空。
    pub key_block_size: Option<u32>,
    /// PARTITION BY 后面的部分：MySQL 是分区方式和各分区的定义原文，PostgreSQL 是分区键，如 `RANGE (created_at)`，
    /// Oracle 是按数据字典拼出的完整写法，见 `core/db/oracle/partition`。
    pub partition_by: String,
    /// PostgreSQL：这张表是哪张表的分区，以及分区范围（`FOR VALUES ...` 或 `DEFAULT`）。
    /// 父表名和 inherits 一样，同一模式的只写表名，其他模式的是带引号的 `"模式"."表"`。
    pub partition_of: String,
    pub partition_bound: String,
    /// PostgreSQL 继承的父表（不含分区的父表）。
    pub inherits: Vec<String>,
    pub unlogged: bool,
    pub tablespace: String,
    /// PostgreSQL 的存储参数，如 `fillfactor=70`；达梦只有 `USING LONG ROW`（一行可以超过半页）。
    pub storage: Vec<String>,
    /// PostgreSQL 的排除约束，expr 是 `EXCLUDE USING ...` 的完整写法。
    pub exclusions: Vec<CheckDef>,
    /// Oracle 的全局临时表：ON COMMIT 后面的部分，`DELETE ROWS` 或 `PRESERVE ROWS`；普通表为空。
    pub temporary: String,
    /// ClickHouse 引擎后面的各个子句。
    pub merge_tree: MergeTree,
}

/// ClickHouse 表的排序键、TTL 等，都是表达式原文。分区键在 `TableDef.partition_by`。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeTree {
    pub order_by: String,
    /// 和排序键一样时为空。
    pub primary_key: String,
    pub sample_by: String,
    pub ttl: String,
    /// 如 `index_granularity = 8192`，逗号分隔。
    pub settings: String,
    /// 投影，expr 是括号里的查询。
    pub projections: Vec<CheckDef>,
}

impl TableDef {
    /// PostgreSQL 的分区或继承表：继承来的列不写在 CREATE TABLE 里。
    pub fn has_parent(&self) -> bool {
        !self.partition_of.is_empty() || !self.inherits.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ColumnDef {
    pub name: String,
    /// 完整的类型，如 `varchar(20)`、`decimal(10,2) unsigned`、`timestamp(3) without time zone`。
    pub data_type: String,
    pub not_null: bool,
    /// 默认值表达式，字符串要带引号；为空表示没有默认值。
    pub default: String,
    /// MySQL AUTO_INCREMENT、PostgreSQL 标识列、SQLite AUTOINCREMENT。
    pub auto_increment: bool,
    /// 达梦自增列的起始值和增量，如 `100, 10`；为空时都是 1。
    pub identity: String,
    /// 生成列的表达式，为空表示不是生成列。
    pub generated: String,
    /// 生成列存储在表里（STORED），否则是虚拟列。
    pub stored: bool,
    /// MySQL 的 ON UPDATE，如 CURRENT_TIMESTAMP。
    pub on_update: String,
    pub charset: String,
    pub collation: String,
    pub comment: String,
    /// 读取时的列名，新加的列为空；保存时据此识别重命名。
    pub orig: String,
    /// PostgreSQL 标识列是 GENERATED ALWAYS（否则是 BY DEFAULT）。
    pub always: bool,
    /// PostgreSQL 从父表继承来的列（分区的列全部继承）。
    pub inherited: bool,
    /// ClickHouse 的压缩方式，不含外层的 CODEC( )。
    pub codec: String,
    /// ClickHouse 列的 TTL 表达式。
    pub ttl: String,
    /// ClickHouse 的 EPHEMERAL 列：只在写入时使用，不存储。
    pub ephemeral: bool,
}

/// 普通索引和唯一索引（主键单独放在 TableDef 里）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IndexDef {
    pub name: String,
    pub columns: Vec<IndexPart>,
    pub unique: bool,
    /// MySQL 的 FULLTEXT、SPATIAL。
    pub kind: String,
    /// 索引方法：MySQL BTREE / HASH，PostgreSQL btree / hash / gin / gist / brin 等。
    pub method: String,
    /// 由唯一约束建立（PostgreSQL、SQLite），删除时要删约束。
    pub constraint: bool,
    /// 读取时的完整定义；索引没有修改时按它重建，保留部分索引等设计器表达不了的写法。
    pub sql: String,
    /// PostgreSQL 分区上的索引挂在父表的哪个索引下面。父表索引用 ON ONLY 建、还没挂齐时才有，
    /// 建好后要 ATTACH；父表索引完整时分区的索引随父表自动建立，不单独读出。
    pub attach_to: String,
    /// Oracle 分区索引写在列清单后面的部分：`LOCAL` 或 `GLOBAL PARTITION BY ...`。
    pub partition: String,
    /// ClickHouse 跳数索引的 GRANULARITY，类型在 kind 里。
    pub granularity: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IndexPart {
    pub column: String,
    /// 表达式索引的表达式，此时 column 为空。
    pub expr: String,
    /// MySQL 前缀索引的长度。
    pub length: Option<u32>,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForeignKeyDef {
    /// SQLite 的外键没有名字。
    pub name: String,
    pub columns: Vec<String>,
    /// 引用的表所在的数据库（MySQL）或模式（PostgreSQL），为空表示同一个。
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// CASCADE、SET NULL、SET DEFAULT、RESTRICT、NO ACTION，为空表示数据库的默认行为。
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckDef {
    pub name: String,
    /// 条件表达式，不含外层的 CHECK ( )。
    pub expr: String,
}

/// 表设计器的选项：类型、存储引擎、字符集、排序规则等。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignInfo {
    /// 常用类型，类型框里可以选择，也可以直接输入。
    pub types: Vec<String>,
    pub engines: Vec<String>,
    pub charsets: Vec<Charset>,
    pub collations: Vec<Collation>,
    pub index_kinds: Vec<String>,
    pub index_methods: Vec<String>,
    pub fk_rules: Vec<String>,
    /// 在类型框里换成这些类型时自动填写的长度和小数位，没列出的类型保留原来的长度。
    pub sizes: Vec<TypeSize>,
    /// 外键只有 ON DELETE，没有 ON UPDATE。
    pub fk_delete_only: bool,
    /// 生成列只能是虚拟列，不能存储。
    pub virtual_only: bool,
    /// 自增列可以指定起始值和增量，写在列里（达梦的 `IDENTITY(1, 1)`）。
    pub identity_options: bool,
    /// 表有排序键、分区键、TTL 和设置，列有压缩方式和 TTL，索引是跳数索引（ClickHouse）。
    pub merge_tree: bool,
}

/// 类型的默认长度和小数位，length 为 None 时换成这个类型会清空长度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeSize {
    /// 小写的类型名，不含长度和 unsigned 这类后缀。
    pub name: String,
    pub length: Option<u32>,
    pub scale: Option<u32>,
}

impl TypeSize {
    /// `sized` 是有默认长度的类型；`plain` 里的其他类型换过去时清空长度。
    pub fn list(sized: &[(&str, u32, Option<u32>)], plain: &[&str]) -> Vec<TypeSize> {
        let mut out: Vec<TypeSize> = sized
            .iter()
            .map(|&(name, length, scale)| TypeSize {
                name: name.to_ascii_lowercase(),
                length: Some(length),
                scale,
            })
            .collect();
        for name in plain {
            let name = name.to_ascii_lowercase();
            if !out.iter().any(|t| t.name == name) {
                out.push(TypeSize {
                    name,
                    length: None,
                    scale: None,
                });
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Charset {
    pub name: String,
    /// 默认的排序规则。
    pub collation: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Collation {
    pub name: String,
    /// 所属字符集，PostgreSQL、SQLite 为空。
    pub charset: String,
}

/// 新建数据库时可选的字符集和排序规则；charset、collation 是不指定时服务器用的默认值。
/// PostgreSQL 的字符集是编码，排序规则是区域（LC_COLLATE），charset 为空的区域适用于任何编码。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseOptions {
    pub charsets: Vec<Charset>,
    pub collations: Vec<Collation>,
    pub charset: String,
    pub collation: String,
}

/// 视图编辑器用的视图定义，数据库不支持的选项为空。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewDef {
    pub name: String,
    /// 视图名后面括号里的列名（原文），为空时用查询结果的列名。
    pub columns: String,
    /// AS 后面的查询。
    pub definition: String,
    /// MySQL 的 ALGORITHM：UNDEFINED、MERGE、TEMPTABLE。
    pub algorithm: String,
    /// MySQL 的 DEFINER 原文，如 `` `root`@`%` ``。
    pub definer: String,
    /// MySQL 的 SQL SECURITY：DEFINER、INVOKER。
    pub security: String,
    /// WITH CHECK OPTION：CASCADED、LOCAL，为空表示没有。
    pub check_option: String,
    /// PostgreSQL 视图的其他选项，如 `security_invoker=true`，逗号分隔。替换视图时要写上，不然会被清掉。
    pub options: String,
}

/// 函数或存储过程：编辑用的源码和执行时要填写的参数。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineDef {
    /// 可以直接执行的 CREATE 语句，不带 DELIMITER。
    pub source: String,
    pub params: Vec<RoutineParam>,
    /// 函数的返回类型，存储过程为空。
    pub returns: String,
    /// 函数逐行返回结果（Oracle 的 PIPELINED），要放在 `TABLE()` 里查询。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pipelined: bool,
    /// 包里公开的过程和函数，按声明的先后；同名的重载各算一个。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<RoutineMember>,
}

/// 包里的一个过程或函数。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineMember {
    pub name: String,
    pub params: Vec<RoutineParam>,
    /// 函数的返回类型，过程为空。
    pub returns: String,
    pub pipelined: bool,
}

/// 编译错误。行、列从 1 开始，列按字节计，都相对保存在数据库里的源码。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnitError {
    /// 在包体或类型体里。
    pub body: bool,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// 序列的选项。数值可能超过 64 位，按文本保存。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SequenceDef {
    pub name: String,
    /// SQL Server 序列的类型，如 `bigint`，建好后不能改；其他数据库为空。
    pub data_type: String,
    /// 新建时是起始值；修改时不为空表示从这个值重新开始。
    pub start: String,
    pub increment: String,
    /// 为空时用数据库的默认值。
    pub min: String,
    pub max: String,
    /// 0 表示不缓存，为空时用数据库的默认值。
    pub cache: String,
    pub cycle: bool,
    pub order: bool,
    /// 数据字典里记的下一个值，只用来显示。
    pub last: String,
    /// 服务器支持从指定的值重新开始。
    pub restartable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoutineParam {
    pub name: String,
    /// IN、OUT、INOUT、VARIADIC；Oracle 函数的返回值是 RETURN。
    pub mode: String,
    /// Oracle 是可以用来声明变量的类型，不带长度。
    pub data_type: String,
    /// 有默认值，调用时可以不传。
    pub has_default: bool,
    /// 能不能直接作为查询的列返回。
    pub shape: ParamShape,
    /// 对象类型的各个属性（达梦），返回的对象按属性分列显示。
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ParamShape {
    #[default]
    Scalar,
    /// 游标，读成单独的结果集。
    Cursor,
    /// 对象类型。
    Object,
    /// 嵌套表和可变数组。
    Collection,
    /// 在包里声明的记录、集合等，只能在 PL/SQL 里使用。
    Opaque,
}

/// 用户列表里的一个账户（PostgreSQL 是角色）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserItem {
    pub name: String,
    /// MySQL 账户的主机部分，PostgreSQL 为空。
    pub host: String,
    /// MySQL 的角色，PostgreSQL 不能登录的组角色。
    pub role: bool,
    /// 当前登录的账户。
    pub current: bool,
    /// 数据库自带的账户（Oracle）。
    pub system: bool,
}

/// 授权的范围。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum GrantLevel {
    /// 库；Oracle 是整个模式（23ai 起）。
    #[default]
    Database,
    /// PostgreSQL 的模式。
    Schema,
    /// 表、视图、物化视图。
    Table,
    Column,
    Sequence,
    Function,
    Procedure,
    /// Oracle 的程序包、类型和目录。
    Package,
    Type,
    Directory,
    /// PostgreSQL 模式内现有的全部表（`ON ALL TABLES IN SCHEMA`），只用于授予，读回来是各张表。
    AllTables,
}

/// 一级授权：数据库、模式、表、列、序列或例程上的一组权限。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Grant {
    pub level: GrantLevel,
    /// MySQL 的库名可以带 `%`、`_` 通配；PostgreSQL 除数据库一级外都是当前库。
    pub database: String,
    /// PostgreSQL 对象所在的模式，MySQL 为空。
    pub schema: String,
    /// 表、序列或例程的名称；列一级是列所在的表。数据库、模式一级为空。
    pub name: String,
    /// 列一级的列名。
    pub column: String,
    /// PostgreSQL 例程的参数类型（`pg_get_function_identity_arguments`），区分重载。
    pub args: String,
    /// 大写的权限名，如 SELECT、CREATE TEMPORARY TABLES。
    pub privileges: Vec<String>,
    /// 可以把这些权限转授给别人（WITH GRANT OPTION）。
    pub grant_option: bool,
    /// Oracle、SQL Server 的每项权限各自能不能转授，这里是能转授的，不用 grant_option。
    pub grantable: Vec<String>,
    /// SQL Server 明确拒绝（DENY）的权限，不在 privileges 里。
    pub denied: Vec<String>,
}

/// Oracle 用户在一个表空间上的配额。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Quota {
    pub tablespace: String,
    /// `UNLIMITED`，或字节数，可以带单位，如 `100M`。
    pub limit: String,
    /// 已经用掉的字节数，只用于显示。
    pub used: u64,
}

/// 在别的范围授予、这里只能查看的权限：在 PDB 里是根容器授予的，在根容器里是另一种范围的。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Inherited {
    pub global: Vec<String>,
    /// 写成 `SELECT ON "模式"."对象"`。
    pub grants: Vec<String>,
    pub roles: Vec<RoleGrant>,
}

/// 授予账户的一个角色（PostgreSQL 的成员关系）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoleGrant {
    pub name: String,
    /// MySQL 8.0 角色的主机部分，MariaDB 和 PostgreSQL 为空。
    pub host: String,
    /// 可以把这个角色再授予别人（WITH ADMIN OPTION）。
    pub admin: bool,
    /// 登录后默认启用（MySQL 8.0、MariaDB）。
    pub default: bool,
    /// PostgreSQL 16 起：成员自动继承这个角色的权限（INHERIT 选项）。
    pub inherit: bool,
    /// PostgreSQL 16 起：成员可以 SET ROLE 成这个角色（SET 选项）。
    pub set: bool,
}

impl Default for RoleGrant {
    fn default() -> Self {
        RoleGrant {
            name: String::new(),
            host: String::new(),
            admin: false,
            default: false,
            inherit: true,
            set: true,
        }
    }
}

/// PostgreSQL 默认权限作用的对象（`ALTER DEFAULT PRIVILEGES ... ON ...`）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum DefaultObject {
    #[default]
    Tables,
    Sequences,
    Functions,
    Types,
    Schemas,
}

/// 一条默认权限：owner 以后在 schema 里（为空时是所有模式）新建的这类对象，自动授予这些权限。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DefaultGrant {
    pub owner: String,
    pub schema: String,
    pub object: DefaultObject,
    pub privileges: Vec<String>,
    pub grant_option: bool,
}

/// 一类对象可以设置的默认权限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultInfo {
    pub object: DefaultObject,
    pub privileges: Vec<String>,
}

/// 用户和权限页编辑的账户。数据库不支持的项保持默认值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserDef {
    pub name: String,
    /// MySQL 账户的主机部分，如 `%`、`localhost`；MariaDB 的角色为空。
    pub host: String,
    /// MySQL 8.0、MariaDB 的角色（`CREATE ROLE`），没有密码和账户选项。
    pub role: bool,
    /// MySQL 的认证插件，为空时用服务器默认的。
    pub plugin: String,
    /// 要设置的新密码，为空表示不修改。读取时总是空的。
    pub password: String,
    /// MySQL 的密码有效期：空字符串跟随服务器设置，`never` 永不过期，`interval` 每 expire_days 天过期。
    pub expire: String,
    pub expire_days: u32,
    /// MySQL 的密码已过期，下次登录要先改密码。
    pub expired: bool,
    /// MySQL 的账户已锁定。
    pub locked: bool,
    /// PostgreSQL 的角色属性。
    pub login: bool,
    pub superuser: bool,
    pub create_db: bool,
    pub create_role: bool,
    pub inherit: bool,
    pub replication: bool,
    pub bypass_rls: bool,
    /// PostgreSQL 的连接数上限，-1 表示不限制。
    pub conn_limit: i32,
    /// PostgreSQL 密码的有效期（原文），为空表示一直有效。
    pub valid_until: String,
    pub comment: String,
    /// MySQL 的全局权限（`*.*`）。
    pub global: Vec<String>,
    pub global_grant: bool,
    /// 库、表等各级授权，按范围、库、模式、名称排序。
    pub grants: Vec<Grant>,
    /// 授予这个账户的角色，按名称排序。
    pub roles: Vec<RoleGrant>,
    /// PostgreSQL 里属于这个角色的成员，按名称排序。
    pub members: Vec<RoleGrant>,
    /// PostgreSQL 当前库里授予这个角色的默认权限，按所有者、模式、对象排序。
    pub default_grants: Vec<DefaultGrant>,
    /// MySQL 的资源限制，0 表示不限制。
    pub max_queries: u32,
    pub max_updates: u32,
    pub max_connections: u32,
    pub max_user_connections: u32,
    /// Oracle 的角色启用时要密码。
    pub password_set: bool,
    /// Oracle 的默认表空间、临时表空间和概要文件。
    pub default_tablespace: String,
    pub temp_tablespace: String,
    pub profile: String,
    pub quotas: Vec<Quota>,
    /// global 里可以转授的（Oracle 的 WITH ADMIN OPTION），不用 global_grant。
    pub global_admin: Vec<String>,
    /// 连到 Oracle 的根容器时授权的范围：`all` 所有容器，`current` 只在根容器。其他时候为空。
    pub scope: String,
    pub inherited: Inherited,
    /// 界面上不能编辑的授权，是完整的 GRANT 语句，只用于显示和导出。
    pub others: Vec<String>,
    /// SQL Server：下面的用户、角色和 grants 属于哪个数据库。
    pub database: String,
    /// SQL Server 登录名的默认数据库。
    pub default_database: String,
    /// 登录名在 database 里对应的用户，为空表示不能进入这个库。
    pub db_user: String,
    /// 数据库用户的默认模式。
    pub default_schema: String,
    /// SQL Server 服务器一级拒绝的权限，不在 global 里。
    pub global_denied: Vec<String>,
    /// SQL Server 登录名：按 Windows 的密码策略检查、密码会过期、下次登录要改密码。
    pub check_policy: bool,
    pub check_expiration: bool,
    pub must_change: bool,
}

impl Default for UserDef {
    fn default() -> Self {
        UserDef {
            name: String::new(),
            host: String::new(),
            role: false,
            plugin: String::new(),
            password: String::new(),
            expire: String::new(),
            expire_days: 0,
            expired: false,
            locked: false,
            login: false,
            superuser: false,
            create_db: false,
            create_role: false,
            inherit: true,
            replication: false,
            bypass_rls: false,
            conn_limit: -1,
            valid_until: String::new(),
            comment: String::new(),
            global: Vec::new(),
            global_grant: false,
            grants: Vec::new(),
            roles: Vec::new(),
            members: Vec::new(),
            default_grants: Vec::new(),
            max_queries: 0,
            max_updates: 0,
            max_connections: 0,
            max_user_connections: 0,
            password_set: false,
            default_tablespace: String::new(),
            temp_tablespace: String::new(),
            profile: String::new(),
            quotas: Vec::new(),
            global_admin: Vec::new(),
            scope: String::new(),
            inherited: Inherited::default(),
            others: Vec::new(),
            database: String::new(),
            default_database: String::new(),
            db_user: String::new(),
            default_schema: String::new(),
            global_denied: Vec::new(),
            check_policy: false,
            check_expiration: false,
            must_change: false,
        }
    }
}

/// 一种授权范围上可以授予的权限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelInfo {
    pub level: GrantLevel,
    pub privileges: Vec<String>,
    /// 这一级可以带 WITH GRANT OPTION。
    pub grant_option: bool,
}

impl LevelInfo {
    pub fn new(level: GrantLevel, privileges: &[&str], grant_option: bool) -> Self {
        LevelInfo {
            level,
            privileges: privileges.iter().map(|s| s.to_string()).collect(),
            grant_option,
        }
    }
}

/// 可以授予的一项权限和数据库给的说明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Privilege {
    pub name: String,
    pub comment: String,
}

/// 用户和权限页的服务器信息：能编辑哪些项、各级可以授予哪些权限。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    /// 账户由用户名和主机组成（MySQL）。
    pub host: bool,
    /// 服务器上可用的认证插件，为空时不能选。
    pub plugins: Vec<String>,
    /// 可以设置密码有效期和立即过期。
    pub password_expire: bool,
    /// 可以锁定账户。
    pub lock: bool,
    /// 有能否登录、超级用户、建库、建角色这些角色属性（PostgreSQL）。
    pub role_attrs: bool,
    /// 账户可以写注释。
    pub comment: bool,
    /// 全局权限，为空时没有服务器权限这一级。
    pub global: Vec<Privilege>,
    /// 各级授权范围和可以授予的权限，按界面上的顺序。
    pub levels: Vec<LevelInfo>,
    /// 表的授权属于某个数据库，读取时要指定数据库（PostgreSQL）。
    pub per_database: bool,
    /// 有角色，可以把角色授予账户。
    pub roles: bool,
    /// 角色也有主机部分（MySQL 8.0）。
    pub role_host: bool,
    /// 可以设置登录后默认启用的角色；single_default_role 时只能选一个（MariaDB）。
    pub default_roles: bool,
    pub single_default_role: bool,
    /// 可以编辑属于这个角色的成员（PostgreSQL）。
    pub members: bool,
    /// 成员关系有 INHERIT、SET 选项（PostgreSQL 16 起）。
    pub role_options: bool,
    /// 可以设置的默认权限，为空时不支持（PostgreSQL 才有）。
    pub default_privileges: Vec<DefaultInfo>,
    /// 有资源限制（MySQL）。
    pub resource_limits: bool,
    /// 可以选的表空间、临时表空间和概要文件（Oracle、达梦），为空时没有这一项。
    pub tablespaces: Vec<String>,
    pub temp_tablespaces: Vec<String>,
    pub profiles: Vec<String>,
    /// 没有写配额的表空间不限制用量，概要文件可以不设（达梦）；Oracle 没有配额就不能使用。
    pub unlimited_quotas: bool,
    /// 可以让密码立即过期，下次登录时必须修改（Oracle）。
    pub expire_now: bool,
    /// 新建的用户自动带有的权限和角色（达梦），界面上默认选中，没有选的建好后撤销。
    pub auto_privileges: Vec<String>,
    pub auto_roles: Vec<String>,
    /// 每项权限单独设置能不能转授（Oracle）。
    pub privilege_options: bool,
    /// 账户不能改名，新建时名称转成大写（Oracle）。
    pub fixed_name: bool,
    /// 角色可以设置密码（Oracle）。
    pub role_password: bool,
    /// 授予的角色默认就是登录后启用的，角色之间的授予没有这一项（Oracle）。
    pub role_default_on: bool,
    /// 连到 CDB 的根容器，授权分所有容器和当前容器两种范围（Oracle）。
    pub scopes: bool,
    /// 用户可以没有密码，这样的用户不能登录（Oracle 18c 起）。
    pub no_authentication: bool,
    /// 权限可以明确拒绝（SQL Server 的 DENY），比其他途径得到的授权优先。
    pub deny: bool,
    /// 账户分服务器一级的登录名和各个数据库里的用户、角色（SQL Server），`host` 是所在的数据库。
    pub logins: bool,
    /// 可以选的数据库：登录名的默认数据库，新建用户和角色所在的库（SQL Server）。
    pub account_databases: Vec<String>,
    /// 登录名有密码策略和默认数据库；Azure SQL Database 没有。
    pub password_policy: bool,
    /// 用 `USE` 切换到要修改的数据库；Azure SQL Database 不能切换。
    #[serde(skip)]
    pub switch_database: bool,
    /// MySQL 语法上是 MariaDB。
    #[serde(skip)]
    pub mariadb: bool,
    /// 字符串里的反斜杠是转义字符（MySQL 没开 NO_BACKSLASH_ESCAPES）。
    #[serde(skip)]
    pub backslash_escapes: bool,
}

/// 外键动作，与 SQL 写法一致。
pub const FK_RULES: [&str; 5] = [
    "CASCADE",
    "SET NULL",
    "SET DEFAULT",
    "RESTRICT",
    "NO ACTION",
];

/// 去掉外面一层完整的括号：`(a > 0)` → `a > 0`，`(a) + (b)` 不变。
pub fn strip_parens(s: &str) -> &str {
    let t = s.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return t;
    }
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (i, c) in t.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && i != t.len() - 1 {
                        return t;
                    }
                }
                _ => {}
            },
        }
    }
    t[1..t.len() - 1].trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_sizes() {
        let list = TypeSize::list(
            &[("VARCHAR", 255, None), ("decimal", 10, Some(2))],
            &["int", "Decimal", "TEXT"],
        );
        let size = |n: &str| {
            list.iter()
                .find(|t| t.name == n)
                .map(|t| (t.length, t.scale))
        };
        assert_eq!(size("varchar"), Some((Some(255), None)));
        assert_eq!(size("decimal"), Some((Some(10), Some(2))));
        assert_eq!(size("int"), Some((None, None)));
        assert_eq!(size("text"), Some((None, None)));
        assert_eq!(list.len(), 4);
    }

    #[test]
    fn strip_outer_parens() {
        assert_eq!(strip_parens("(a > 0)"), "a > 0");
        assert_eq!(strip_parens(" ((a > 0)) "), "(a > 0)");
        assert_eq!(strip_parens("(a) + (b)"), "(a) + (b)");
        assert_eq!(strip_parens("(x = ')')"), "x = ')'");
        assert_eq!(strip_parens("a"), "a");
    }
}
