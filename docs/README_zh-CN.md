![Rain Data](../public/logo.svg)

# Rain Data

基于 Tauri 的轻量数据库客户端，支持 MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle、达梦 DM8、SQL Server、ClickHouse、Redis、Elasticsearch 和 OpenSearch。

Languages: [English](../README.md) · 简体中文 · [繁體中文](./README_zh-TW.md)

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-data?style=flat-square)](https://github.com/rain-kit/rain-data/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

## 界面

![查询和结果](./images/query-zh-CN.png)

![表数据](./images/table-zh-CN.png)

![快捷键](./images/shortcuts-zh-CN.png)

## 安装

前往 [Release 页面](https://github.com/rain-kit/rain-data/releases) 下载对应平台的安装包。

> [!NOTE]
> 安装包暂未签名。
>
> - **Windows**：SmartScreen 拦截时点击“更多信息”，再点“仍要运行”。
> - **macOS**：提示“已损坏，无法打开”时，在终端执行一次：
>
>   ```shell
>   xattr -cr "/Applications/Rain Data.app"
>   ```

## 功能

- **连接管理**：MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle（12c 及以上）、达梦 DM8、SQL Server（2012 及以上）和 Azure SQL Database、ClickHouse、Redis、Elasticsearch（7.0 及以上）、OpenSearch（1.0 及以上），分组（可以新建空分组，拖动调整连接和分组的顺序）、颜色标记、备注、复制连接，保存前测试连接；SSH 隧道（含多级跳板）在“设置 → SSH”里统一保存，编辑连接时从列表选择，多个连接可以共用一个；私钥在同一页的“密钥”里导入，加密保存在程序里，SSH 配置直接选择；SSL、HTTP / SOCKS5 代理（每个连接可以不用代理、使用设置里的默认代理或单独填写）；生产环境和只读标记；导入导出连接，可以从其他客户端导入（Navicat 导出的 `.ncx` 文件、DBeaver 工作区的 `data-sources.json`、Another Redis Desktop Manager 导出的 `.ano` 文件）。
- **对象树**：连接 → 数据库 → 模式 → 对象，表、视图、函数、存储过程、触发器、事件、序列（Oracle 和达梦还有包、类型和同义词，SQL Server 还有类型和同义词，ClickHouse 还有字典），以及每个数据库下列出已保存 SQL 的“查询”；MySQL、PostgreSQL、Oracle、达梦、SQL Server、ClickHouse 连接下的数据库（Oracle 和达梦为模式）可以单独打开和关闭，关闭时一起关掉它的所有标签；还可以新建数据库分组，用右键菜单或拖动把数据库放进分组，分组可以重命名、删除和拖动排序；查看 DDL，重命名、复制、清空、删除；单击表或数据库时中间的对象列表显示整个数据库的表及行数、大小等信息；右侧信息面板显示选中连接的状态、地址、SSH 隧道和代理等连接信息，选中数据库的字符集、大小和对象数量，或选中表的行数、大小、引擎和 DDL。底部栏显示当前连接的状态和延迟（每 5 秒刷新），以及当前标签最近执行的 SQL 和执行状态，最右侧的按钮可以显示或隐藏连接列表和信息面板。
- **SQL 查询**
  - 语法高亮，关键字、数据库名（模式名）、表名、列名补全（含同一连接下其他数据库的表），格式化，查询历史；查询可以命名保存到所在数据库下（`Ctrl+S`，不保存为文件），在对象树的“查询”里打开、重命名和删除。
  - 实时语法检查：输入时在本地检查，断开连接也能用；标出语法错误、未闭合的引号和括号、当前服务器版本不支持的写法，以及不存在的数据库、表和列（同一连接下其他数据库的表也检查）、未定义的别名和有歧义的列。
  - `Ctrl+Enter` 执行光标所在语句或选中部分，`Ctrl+Shift+Enter` 执行全部，执行中随时停止；多条语句的结果分别显示，出错时在编辑器里标出位置。
  - 执行计划、手动事务，危险语句执行前确认。
  - 执行的 INSERT、UPDATE、DELETE 超过 1000 条时先选择执行方式：出错时继续、每次执行多条语句、关闭自动提交（在一个事务里执行、执行完再提交），只显示进度和出错的语句。
- **结果表格**：虚拟滚动，十万行结果也流畅；冻结和隐藏列、多选、复制为 INSERT / CSV / JSON / Markdown；来自单表的结果可以直接修改。
- **表数据**：分页，筛选与多列排序面板（按列组合条件、添加括号或手写 WHERE 条件，多列升序或降序排序）；直接编辑单元格、增删行，提交前预览 SQL，失败整体回滚；外键跳转和选择参考值。
- **设计和编辑**：表设计器（字段、索引、外键、约束、表选项），视图、函数、存储过程、MySQL 事件编辑。
- **导入导出**：CSV、JSON、Excel、SQL、Markdown 导出，导入向导，转储和运行 SQL 文件（GB 级文件边读边执行）。
- **传输和同步**：不同数据库之间的数据传输，结构同步（支持按表内字段、主键、索引、外键、约束和表属性单独勾选同步）和数据同步（百万行的表也只占很少内存）；保存的配置可以在页面上右键新建分组，拖动配置放进分组。
- **服务器监控**：进程列表、服务器变量和状态。
- **用户和权限**（MySQL、PostgreSQL、Oracle、达梦、SQL Server）：新建、修改和删除用户和角色，设置密码、认证插件、密码有效期、账户锁定和 MySQL 的资源限制（PostgreSQL 为角色属性），授予服务器、数据库、模式、表、列、序列和例程的权限，授予角色、设置默认角色和管理角色成员（PostgreSQL 16 起可以设置 INHERIT 和 SET 选项）；设置 PostgreSQL 以后新建对象的默认权限；删除 PostgreSQL 角色时可以先在每个数据库里转移它拥有的对象。Oracle 可以设置表空间、配额和概要文件，授予系统权限、对象权限和列权限（每项单独设置能不能转授），在根容器里管理公用用户和授权范围，删除用户前列出它拥有的对象。保存和删除前预览要执行的语句，可以把用户导出成 SQL。
- **Oracle**：按服务名、SID 或连接描述连接（可以从 `tnsnames.ora` 文件选择别名），支持 SYSDBA、SYSOPER 角色、TCPS、钱包、SSH 隧道和代理。需要另外安装 Oracle 的 [Instant Client](https://www.oracle.com/database/technologies/instant-client/downloads.html)（Basic 或 Basic Light），在连接编辑窗口里选择目录并检测；Linux 上还要把这个目录写进 `/etc/ld.so.conf.d` 下的 `.conf` 文件，执行 `sudo ldconfig`。连接下面直接列出模式。PL/SQL 块和用 `/` 分隔的脚本可以直接执行，`DBMS_OUTPUT` 的输出和执行结果按顺序显示。表数据、表设计器、执行计划、导入导出、数据传输、数据同步和结构同步都可以用，分区表和临时表保留原来的定义。函数、存储过程、包、类型和触发器可以编辑（新代码编译出错时恢复原来的定义），函数、存储过程和包里的子程序可以填写参数执行，显示返回值、`OUT` 参数和游标；序列可以新建和修改，同义词可以新建。服务器监控列出会话，可以取消正在执行的语句或结束会话。`DBMS_SCHEDULER` 作业可以新建、编辑、启用、停用、立即执行、停止和删除，查看运行记录。连到 CDB 的根容器时，可以列出并打开各个可插拔数据库。Windows ARM 没有对应的 Instant Client。
- **达梦 DM8**：不用安装客户端。支持 SSL、国密 SSL（TLCP，SM2、SM3、SM4）和 SM4 通信加密，以及 SSH 隧道和代理；连接的服务器版本后面显示实际使用的加密方式。UTF-8 和 GB18030 的实例、区分和不区分大小写的实例都能用。连接下面直接列出模式。PL/SQL 块和用 `/` 分隔的脚本可以直接执行，`PRINT` 和 `DBMS_OUTPUT` 的输出和执行结果按顺序显示。表数据、表设计器（含自增列）、执行计划、导入导出、数据传输、数据同步和结构同步都可以用。函数、存储过程、包、类型和触发器可以编辑（新代码编译出错时恢复原来的定义），函数、存储过程和包里的子程序可以填写参数执行。服务器监控列出会话，可以取消正在执行的语句或结束会话。可以管理用户、角色、配额和权限，管理员、审计员和安全员各自只显示能修改的账户。
- **SQL Server**：不用安装客户端。可以用 SQL Server 登录名、Windows 身份验证（Windows 上是当前用户，macOS、Linux 用 Kerberos）或 Microsoft Entra ID（浏览器登录或服务主体）登录；按端口或实例名连接，加密可以选优先、必须或严格（TDS 8.0），校验证书时使用系统信任的根证书，支持 SSH 隧道和代理。脚本按 `GO`（含 `GO n`）分成批次执行，同一批次里的语句可以共用变量；多个结果集、`PRINT` 和 `RAISERROR` 的消息按顺序显示。表数据、表设计器（自增列、计算列，聚集索引、筛选索引和包含列）、执行计划、导入导出、数据传输、数据同步和结构同步都可以用。视图、函数、存储过程和触发器可以编辑，函数和存储过程可以填写参数执行，显示 `OUTPUT` 参数和返回值。服务器监控显示会话和阻塞它的会话。可以新建、修改和运行 SQL Server 代理作业，包括步骤、计划和运行记录。可以管理登录名、数据库用户、角色和权限，包括 `DENY` 和列权限。
- **ClickHouse**：走 HTTP 或 HTTPS 接口，可以加路径前缀，支持 SSH 隧道和代理，不用安装客户端。查询执行时显示读取的行数和字节数，可以随时停止；`SET` 和临时表在整个标签里有效，自己写了 `FORMAT` 的语句按原文显示返回的内容。表数据默认只读，打开编辑后才能改：修改和删除由服务器在后台进行，提交前列出每处修改影响几行，提交后显示进度和失败原因。表设计器可以设置引擎、排序键、分区键、TTL、压缩方式、跳数索引和投影，已有的表上不能改的项会禁用。CSV、TSV、JSON、Parquet 文件可以由服务器转换格式来导入导出。服务器监控显示正在执行的查询、后台变更、磁盘和分区占用，以及集群的分片和副本。不参与数据传输、结构同步、数据同步和用户管理。
- **Redis**：键按前缀浏览，按名称搜索键（默认模糊匹配，可以勾选精确搜索），查看和编辑各类型的值，命令行、Lua、发布订阅、大键分析和服务器监控；支持 ACL（可以新建、编辑和删除 ACL 用户）、Sentinel、Cluster 和 TLS。不参与数据传输、结构同步和数据同步。
- **Elasticsearch / OpenSearch**：HTTP 或 HTTPS，可以加路径前缀；不认证、用户名密码、API Key（Elasticsearch）、Bearer Token 或 AWS IAM（Amazon OpenSearch Service 的 SigV4 签名，填写访问密钥）；SSH 隧道和代理。连接时识别版本和发行版，服务器没有的功能不显示。对象树列出索引（健康状态、文档数和大小）、别名和数据流，选中后右侧信息面板显示它的字段映射和详情。索引概览显示集群健康状态，索引可以按列表或卡片查看。文档标签用时间点快照翻页，文档再多也能翻到底（不支持的版本最多翻到结果窗口上限），筛选和排序面板和表数据的一样（按字段或在所有字段里快速搜索，用 AND、OR 和括号组合，或手写 Query DSL），可以按多个字段排序、选择取回的 `_source` 字段，网格、表单或 JSON 视图查看，右侧显示详情；可以新增、编辑（直接改字段只更新改过的字段，也可以整篇修改；期间被别人改过时保存会失败）和删除文档。控制台执行「方法 路径」加 JSON 请求体写成的请求，带补全（包括路径里索引的字段名），多个请求的结果并排显示（可以固定、最大化或上下堆叠），可以用 JSON、表格（`_cat` 和搜索结果）或聚合树查看，可以复制为 curl，大响应可以保存到文件；服务器支持时还有 SQL、ES|QL 和 PPL 模式。可以新建、删除、打开、关闭、刷新、flush、强制合并、清缓存和清空索引，修改索引设置和映射，添加和删除别名。可以把文档（全部或符合当前条件的）导出为 NDJSON、JSON、CSV 或 Excel，也可以从这些格式用 `_bulk` 导入，显示进度、可以停止并列出失败的条目。服务器监控显示集群概览、节点、分片（可以查看未分配的原因）、任务（可以取消）和集群设置。只读连接拒绝写请求，删除或清空索引要输入索引名确认。
- **工具**：右上角的扳手按钮打开工具窗口，有 JSON 格式化、Base64 / Hex / URL / Unicode 编解码、JWT 解析、二维码生成和识别、文本处理（大小写、分割、替换、行、空白，以及转成 JSON 数组或 SQL 字符串列表）、文本对比、AES 加密和解密（CBC、ECB、CTR、GCM）、RSA 加密、解密、签名和验签（OAEP、PSS、PKCS#1 v1.5）、哈希计算（文本和文件）、UUID、随机密码、时间戳转换、进制转换、HTTP 请求（方法、地址、查询参数、认证、请求头和请求体，显示状态、耗时和大小，可以在响应体、请求头和响应头之间切换，可以停止，可以复制为 cURL 或 PowerShell），以及 WebSocket（连接 `ws` 或 `wss` 地址，可设置认证、请求头、子协议和超时；第一页是消息，连接后发送文本或十六进制二进制消息；下方按分页显示收发记录、握手请求头或响应头，点一条消息可以查看内容；“定时发送”单独一页，默认关闭，打开后默认每 10 秒发送一次 Ping，也可以改成按间隔发送文本或二进制消息）。除 HTTP 和 WebSocket 请求外都在本机计算。
- **快捷键**：设置页可以查看和修改全部快捷键，`Ctrl+P` 快速打开表、视图和 SQL 文件。
- **安全**：密码加密后保存在本机，与连接配置分开；也可以选择不保存密码。

后续要接入的数据库见 [待办](./todolist.md)，各版本的变化见 [更新日志](../ChangeLog.md)。

## 开发

需要 Node.js 22+ 和 Rust（stable）。

```shell
npm ci
npm run tauri dev
```

检查：

```shell
npx tsc --noEmit
cd src-tauri && cargo test
```

集成测试会用 Docker 启动 MySQL、PostgreSQL 和 Redis（含 Redis 5、TLS、Cluster 和 Sentinel），以及 Elasticsearch 8、7.17、7.10.2 OSS 和 OpenSearch 2、1；没有 Docker 时只测试 SQLite，设置 `RAIN_DATA_SKIP_DOCKER=1` 可以跳过。Oracle 的测试还需要 Instant Client，用 `RAIN_DATA_ORACLE_CLIENT` 指定目录，找不到时跳过；数据库用 Docker 启动 Oracle 23ai Free，设置 `RAIN_DATA_ORACLE=主机:端口/服务名` 和 `RAIN_DATA_ORACLE_PASSWORD`（`system` 的密码）时用已有的数据库。达梦的测试需要 DM8 的 Docker 镜像，它不能从仓库拉取，要从[达梦官网](https://download.dameng.com/eco/dm8/dm8_20241022_x86_rh6_64_single.tar)下载后用 `docker load -i` 导入，没有时跳过；设置 `RAIN_DATA_DAMENG=主机:端口[,主机:端口]` 和 `RAIN_DATA_DAMENG_PASSWORD`（`SYSDBA` 的密码）时用已有的实例。SQL Server 的测试用 Docker 启动 2022、2019 和 2017，不是 x64 的机器上跳过；设置 `RAIN_DATA_MSSQL=主机:端口[,主机:端口]` 和 `RAIN_DATA_MSSQL_PASSWORD`（`sa` 的密码）时用已有的服务器。ClickHouse 的测试用 Docker 启动 26.8 和 26.3；设置 `RAIN_DATA_CLICKHOUSE=主机:端口[,主机:端口]`（HTTP 端口）、`RAIN_DATA_CLICKHOUSE_USER` 和 `RAIN_DATA_CLICKHOUSE_PASSWORD` 时用已有的服务器。

生成一个包含各种对象和类型的 SQLite 示例库，并添加到连接列表（`--rows` 是大表的行数，`--tables` 额外生成多少张空表）。本机已经有 Redis 时，加上 `--redis 主机:端口` 会写入示例键并添加连接：

```shell
cd src-tauri && cargo run --example dev_db -- --rows 100000
cd src-tauri && cargo run --example dev_db -- --redis 127.0.0.1:6379 --redis-password redispw
```

性能测试默认跳过，设置 `RAIN_DATA_PERF=1` 运行（`RAIN_DATA_PERF_ROWS`、`RAIN_DATA_PERF_TABLES`、`RAIN_DATA_PERF_SQL_MB` 调整关系型负载的规模，`RAIN_DATA_PERF_STMTS` 调整批量执行测试的 INSERT 条数，`RAIN_DATA_PERF_MEMBERS` 调整 Redis 大 hash 和大 zset 的成员数）：

```shell
cd src-tauri && cargo test --release --test perf -- --nocapture
```

## 许可

[MIT](../LICENSE)
