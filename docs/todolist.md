# 待办：接入更多数据库

已支持 MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle、达梦、SQL Server、ClickHouse、Redis、Elasticsearch 和 OpenSearch。MariaDB 使用 MySQL 连接，驱动按服务器版本区分。MongoDB 还没有排版本。Elasticsearch / OpenSearch 还有下面没勾上的 P2。Oracle、达梦、SQL Server 和 ClickHouse 的功能已经写完，0.2 到此结束；还没测完和没有环境的项见文末。

优先级：**P0** 该数据库首个版本必须有；**P1** 随后补齐；**P2** 有需求再做。Oracle、达梦、SQL Server 和 ClickHouse 例外：每种数据库的 P0、P1、P2 在同一个版本里全部做完，才开始下一种，优先级只表示先做哪个。

## 约定

- SQL 类实现 `Session`，差异放在 `Dialect` 和能力声明里。能读出统一结构模型并补上类型映射的，自动支持数据传输、数据同步和结构同步。
- 实时语法检查：在 `core/sql/lint` 里补上 sqlparser 方言、要检查的语句范围和版本规则，并实现 `Session::lint_info`（版本、表名大小写、不带前缀的表名的查找范围，以及同一连接下各库或模式的表）。没实现时只做结构检查，不检查表和列。
- MongoDB 新增 `DocSession`，单独的对象树、数据视图和查询编辑器，共用连接管理、SSH 隧道、密码存储、标签框架、导入导出任务框架。
- Elasticsearch 和 OpenSearch 共用一套 HTTP 客户端，对象是索引和文档。文档的表格、JSON 展示与 MongoDB 同一套交互，查询用 Query DSL，不实现 `Session`。连接类型分开选，也可以根据根路径返回的版本信息识别。

## Oracle

`odpic-sys`（ODPI-C）；官方的 `oracledb` 不需要 Instant Client，等它能取消语句、保留时区后再换。12c 及以上。功能已经做完，在 Oracle 23ai 上测过；12c、19c 和 macOS 还没有在真实环境里验证。不随安装包附带 Instant Client（许可），连接页检测本机是否已安装并给出下载指引。

- [x] P0 主机、端口（默认 1521）、服务名或 SID；用户名密码，角色（默认 / SYSDBA / SYSOPER）
- [x] P0 SSH 隧道、HTTP / SOCKS5 代理
- [x] P0 对象树：模式 → 表、视图，按需加载；`ALTER SESSION SET CURRENT_SCHEMA` 后跟随当前模式
- [x] P0 语法高亮；SQL 按分号拆分，PL/SQL 块以单独一行的 `/` 结束
- [x] P0 执行、取消（OCI break）；`DBMS_OUTPUT` 与影响行数按顺序显示在消息页；出错位置换算成 UTF-16 偏移
- [x] P0 分页（`OFFSET ... FETCH`）、排序、筛选、编辑；`IDENTITY` 列新增行时不写
- [x] P0 类型：`NUMBER`、`FLOAT`、`BINARY_FLOAT`、`BINARY_DOUBLE`、`VARCHAR2`、`NVARCHAR2`、`CHAR`、`NCHAR`、`DATE`、`TIMESTAMP`、`TIMESTAMP WITH TIME ZONE`、`TIMESTAMP WITH LOCAL TIME ZONE`、`INTERVAL`、`CLOB`、`NCLOB`、`BLOB`、`RAW`、`ROWID`、`XMLType`；`LONG` 只读
- [x] P1 TCPS、钱包；`tnsnames.ora` 别名
- [x] P1 从 Navicat、DBeaver 导入 Oracle 连接
- [x] P1 列出函数、存储过程、触发器、序列、物化视图，查看 DDL
- [x] P1 包：列出、查看 DDL、编辑包头和包体
- [x] P1 触发器的编辑、启用和停用；序列的新建和修改
- [x] P1 同义词；类型的查看和编辑
- [x] P1 对象列表页；用 `DBMS_METADATA.GET_DDL` 查看 DDL
- [x] P1 执行计划，显示为树，标出全表扫描和估计行数
- [x] P1 手动提交；表名、列名补全
- [x] P1 表设计器：字段、主键、唯一和检查约束、外键、索引、注释
- [x] P1 视图的编辑
- [x] P1 函数、存储过程的编辑和执行（参数、`OUT` 参数、返回的游标）
- [x] P1 直接执行包里的过程和函数
- [x] P1 导出、导入、转储为 SQL、运行 SQL 文件（按 `/` 拆分 PL/SQL）
- [x] P1 与 MySQL、PostgreSQL、SQLite 互传；类型映射含 `NUMBER`、`VARCHAR2`、`DATE`、`TIMESTAMP WITH TIME ZONE`、`CLOB`、`BLOB`；写入用数组绑定批量插入
- [x] P1 同类型之间的结构同步、数据同步
- [x] P1 分区表、全局临时表的结构同步和传输。私有临时表只存在于创建它的会话里，数据库不提供列定义，只能在创建它的查询标签里使用
- [x] P1 会话列表（`V$SESSION`），`ALTER SYSTEM KILL SESSION` 结束会话
- [x] P1 参数（`V$PARAMETER`）和状态
- [x] P2 用户、角色和权限
- [x] P2 `DBMS_SCHEDULER` 作业
- [x] P2 CDB 下列出 PDB

## 达梦

在 `dm-rust`（纯 Rust，不用安装客户端）的基础上修改。只支持 DM8。功能已经做完，在 8.1.4.6 上测过，其他版本还没有验证。

- [x] P0 主机、端口（默认 5236）、用户名密码、默认模式；SSL，指定 CA；SSH 隧道、HTTP / SOCKS5 代理
- [x] P0 对象树：模式 → 表、视图、物化视图、函数、存储过程、触发器、序列，按需加载；查看 DDL
- [x] P0 语法高亮，表名、列名补全；SQL 按分号拆分，PL/SQL 块以单独一行的 `/` 结束
- [x] P0 执行、分批读取、取消；`PRINT`、`DBMS_OUTPUT` 与影响行数按顺序显示在消息页；标出出错的行
- [x] P0 自动提交和手动提交；只读连接
- [x] P0 分页、排序、筛选、编辑；自增列新增行时不写，粘贴整行时保留原值
- [x] P0 类型：整数、`DECIMAL`、浮点、`CHAR`、`VARCHAR`、`CLOB`、`BLOB`、二进制、日期时间（含时区）、`INTERVAL`、`BIT`
- [x] P0 UTF-8 和 GB18030 的实例；区分和不区分大小写的实例
- [x] P1 导出、导入、转储为 SQL、运行 SQL 文件
- [x] P1 执行计划
- [x] P1 表设计器：字段、自增列、主键、唯一和检查约束、外键、索引、注释
- [x] P1 与 MySQL、PostgreSQL、SQLite 互传；同类型之间的结构同步、数据同步
- [x] P1 视图、函数、存储过程、包的编辑和执行（参数、OUT 参数）
- [x] P1 触发器的编辑、启用和停用；序列的新建和修改
- [x] P1 会话列表（`V$SESSIONS`），结束会话；参数和状态
- [x] P2 用户、角色和权限
- [x] P2 国密加密（SM4、国密 SSL）

## SQL Server

`mssql-tds`（微软维护的 TDS 驱动）。2012 及以上、Azure SQL Database。功能已经做完，在 Docker 里的 2017、2019、2022 上测过。2012 到 2016、Azure、Windows 域和 Microsoft Entra ID 还没有验证。

- [x] P0 主机、端口（默认 1433）、实例名（SQL Server Browser 的 UDP 1434）；SQL Server 身份验证
- [x] P0 加密：关闭 / 优先 / 必须，信任服务器证书，用系统信任的 CA 校验；SSH 隧道、HTTP / SOCKS5 代理
- [x] P0 对象树：数据库 → 模式 → 表、视图，按需加载；`USE` 后跟随当前库
- [x] P0 语法高亮；按 `GO` 拆分批次（`GO n` 重复 n 次，`GO` 必须单独一行）
- [x] P0 执行、取消（attention 包）、多结果集；出错位置按批次内行号换算成 UTF-16 偏移
- [x] P0 `PRINT`、`RAISERROR` 等消息与影响行数按顺序显示在消息页
- [x] P0 分页（`OFFSET ... FETCH`）、排序、筛选、编辑；有 `IDENTITY` 的表新增行不写自增列
- [x] P0 类型：`datetime2`、`datetimeoffset`、`money`、`decimal(38)`、`uniqueidentifier`、`xml`、`nvarchar(max)`、`varbinary(max)`、`sql_variant`、`hierarchyid`；`geography` / `geometry` 显示为 WKT；`rowversion` 只读
- [x] P1 Windows 身份验证：Windows 用当前用户（SSPI），macOS、Linux 用 Kerberos
- [x] P1 从 Navicat、DBeaver 导入 SQL Server 连接
- [x] P1 列出函数、存储过程、触发器、序列、同义词、用户定义类型，查看 DDL
- [x] P1 触发器的编辑、启用和停用；序列的新建和修改
- [x] P1 对象列表页；由系统视图拼出表的 DDL
- [x] P1 执行计划：`SET SHOWPLAN_XML ON`，显示为树，标出扫描和估计行数
- [x] P1 手动提交；表名、列名补全
- [x] P1 表设计器：字段（`IDENTITY`、计算列、排序规则）、聚集和非聚集索引、包含列、筛选索引、外键、唯一和检查约束；注释用 `MS_Description`
- [x] P1 视图、函数、存储过程编辑和执行（参数、OUTPUT、返回值）
- [x] P1 导出、导入、转储为 SQL、运行 SQL 文件（按 `GO` 拆分）
- [x] P1 与 MySQL、PostgreSQL、SQLite 互传；类型映射含 `NVARCHAR`、`BIT`、`DATETIMEOFFSET`、`UNIQUEIDENTIFIER`、`MONEY`；写入用 TDS 批量插入
- [x] P1 同类型之间的结构同步、数据同步
- [x] P1 进程列表（`sys.dm_exec_sessions`、`sys.dm_exec_requests`），`KILL` 结束会话
- [x] P1 服务器配置（`sys.configurations`）和状态
- [x] P2 Microsoft Entra ID 认证
- [x] P2 SQL Server 代理作业
- [x] P2 登录名、用户、角色和权限

直接用官方的 `mssql-tds` 0.5。它不能指定 CA 文件，校验证书时用系统信任的 CA；上游的 [#635](https://github.com/microsoft/mssql-rs/issues/635) 支持后再加上这一项。官方测试镜像只有 x64。

## ClickHouse

HTTP 接口。功能已经做完，在 26.8 和 26.3 上测过。`UPDATE` / `DELETE` 是异步变更，界面要提示，默认只读，打开编辑后才能改。

- [x] P0 HTTP / HTTPS，用户名密码，SSH 隧道
- [x] P0 对象树：数据库 → 表、视图、物化视图、字典
- [x] P0 流式读取，按 query_id `KILL QUERY` 取消；显示读取行数、字节数、耗时
- [x] P0 表数据浏览、筛选、排序（只读）
- [x] P0 类型：`Array`、`Map`、`Tuple`、`Nullable`、`LowCardinality`、`Decimal256`、`DateTime64`
- [x] P1 表设计：MergeTree 家族、`ORDER BY`、`PARTITION BY`、`TTL`、副本与分布式表
- [x] P1 编辑走 `ALTER TABLE ... UPDATE / DELETE` 或轻量删除，提交前提示异步变更
- [x] P1 导入导出 CSV、TSV、JSON、Parquet；大文件走 HTTP 插入并显示进度
- [x] P1 正在执行的查询、变更进度、分区和磁盘占用
- [x] P1 从 DBeaver 导入 ClickHouse 连接
- [x] P2 集群拓扑（`system.clusters`）

## Elasticsearch / OpenSearch

同一套 HTTP 接口。Elasticsearch 7.0 及以上，OpenSearch 1.0 及以上。约 6 周：两边的全部 P0，加上文档编辑、索引管理和导入导出的 P1。分页用 PIT 加 `search_after`，不用深度 `from`；没有 PIT 的版本（ES 7.10 以下和 OSS 发行版、OpenSearch 2.4 以下）只能翻到结果窗口上限，导出改用 `scroll`。

- [x] P0 HTTP / HTTPS，主机、端口（默认 9200）；用户名密码；SSH 隧道
- [x] P0 Elasticsearch 的 API Key
- [x] P0 按版本和发行版（ES 7.x 的默认发行版和 OSS 版、OpenSearch 1.x / 2.x）识别可用功能：PIT、数据流、SQL、PPL、ES|QL，不可用的隐藏或降级
- [x] P0 查询编辑器一次执行多个请求时，结果并排显示，可以固定、关闭、切换成上下堆叠
- [x] P0 对象树：索引、数据流 → 字段映射；显示文档数、存储大小
- [x] P0 文档视图：表格（展开顶层字段）、JSON；筛选、排序、`_source` 投影
- [x] P0 类型：`text`、`keyword`、`date`、数值、`boolean`、`object`、`nested`、`geo_point`
- [x] P0 查询编辑器执行 Query DSL；取消走任务接口
- [x] P1 按 `_id` 新增、更新、删除文档
- [x] P1 新建、删除索引，查看和修改映射、设置；别名；打开、关闭、刷新、flush、合并、清缓存、清空索引
- [x] P1 Elasticsearch 的 SQL（默认发行版）和 ES|QL（8.11 及以上）的控制台模式，结果用表格显示
- [x] P1 OpenSearch 的 SQL、PPL 的控制台模式
- [x] P1 服务器监控标签里显示集群健康、节点、分片、任务和集群设置；未分配分片的原因
- [x] P1 导出 NDJSON、JSON、CSV、Excel，导入 NDJSON、JSON、CSV、Excel（`_bulk`），显示进度
- [x] P1 控制台补全字段名；`_search` 结果切换成表格、`_cat` 显示为表格、聚合结果显示为树
- [x] P1 Amazon OpenSearch Service 的 SigV4 签名
- [ ] P2 索引模板；Elasticsearch 的 ILM，OpenSearch 的 ISM
- [ ] P2 用户和角色
- [ ] P2 快照：仓库和快照的查看、创建、删除和恢复
- [ ] P2 修改集群设置（持久、临时），现在只读显示
- [ ] P2 索引之间复制（`_reindex`，支持远程集群）
- [ ] P2 与 SQL 数据库互传（表 ↔ 索引，类型映射）
- [ ] P2 用 Elastic Cloud ID 连接
- [ ] P2 导出 JSON、NDJSON 时保留文档字段原来的顺序（现在按字母排序）
- [ ] P2 性能测试：百万文档导出、导入的耗时和内存峰值

## MongoDB

官方 `mongodb` crate，独立界面。约 5 周，放在最后：全部 P0，加上索引管理和导入导出的 P1。不嵌入 JS 引擎，只解析常用命令和参数（JSON 加 `ObjectId()`、`ISODate()` 等），不支持变量和循环，界面里写明。

- [ ] P0 标准连接串和 `mongodb+srv://`；用户名密码（SCRAM）、认证库
- [ ] P0 TLS；SSH 隧道只支持直连单节点，副本集给出提示
- [ ] P0 对象树：数据库 → 集合、视图 → 索引；显示文档数、大小
- [ ] P0 文档视图：表格（展开顶层字段）、JSON、树；分页
- [ ] P0 筛选、排序、投影（JSON 条件）
- [ ] P0 新增、编辑、删除文档；保留 `ObjectId`、`Date`、`Decimal128`、`Long`、`Binary`，用 Extended JSON 显示
- [ ] P0 shell 语法：`find`、`findOne`、`aggregate`、`countDocuments`、`insertOne/Many`、`updateOne/Many`、`deleteOne/Many`、`distinct`
- [ ] P0 执行、`killOp` 取消、结果分页
- [ ] P1 副本集、读偏好
- [ ] P1 按筛选条件 `updateMany` / `deleteMany`，执行前显示影响数量并确认
- [ ] P1 新建、删除、重命名集合；集合统计
- [ ] P1 聚合管道按阶段编辑，每个阶段预览输出
- [ ] P1 `explain`，标出全集合扫描
- [ ] P1 采样文档做字段名补全
- [ ] P1 索引：单字段、复合、唯一、TTL、文本、2dsphere；删除；使用统计
- [ ] P1 采样统计字段、类型分布、缺失率
- [ ] P1 JSON Schema 校验规则的查看与编辑
- [ ] P1 导出 JSON（Extended JSON）、CSV（选择字段，嵌套字段展开）
- [ ] P1 导入 JSON、CSV，字段类型映射
- [ ] P2 X.509、LDAP、Kerberos
- [ ] P2 生成 Node.js / Python / Java 代码
- [ ] P2 `currentOp`、服务器状态、用户和角色
- [ ] P2 与关系型数据库互传

## 实时语法检查

已支持查询编辑器里 SELECT、WITH 和增删改语句的结构检查、语法检查、版本规则和表列引用检查（含带库名或模式名前缀的其他库的表），代码在 `src-tauri/src/core/sql/lint/`。

- [ ] P1 DDL：CREATE、ALTER、DROP 的语法检查和对象是否存在
- [ ] P2 视图、函数、存储过程编辑器里的实时检查

## 测试

每种数据库建一张覆盖常用类型的表，检查读取、显示、编辑、导出、导入往返不丢精度、不乱码。

| 数据库 | 环境 |
| :--- | :--- |
| Oracle | Docker `gvenzl/oracle-free`（23ai） |
| 达梦 | 达梦官网下载的 DM8 Docker 镜像（UTF-8 和 GB18030 各一个实例） |
| SQL Server | Docker `mcr.microsoft.com/mssql/server`（2017、2019、2022） |
| ClickHouse | Docker `clickhouse/clickhouse-server` |
| Elasticsearch | Docker `elasticsearch`（8、7.17，开启安全认证）、`elasticsearch-oss`（7.10.2） |
| OpenSearch | Docker `opensearchproject/opensearch`（1、2，开启安全认证） |
| MongoDB | Docker `mongo`（单节点 + 三节点副本集） |

- [x] Oracle：`/` 拆分、`DBMS_OUTPUT` 的顺序、`NUMBER` 精度和 `TIMESTAMP WITH TIME ZONE` 往返，以及与 MySQL、PostgreSQL、SQLite 两两互传
- [x] 达梦：`/` 拆分、消息的顺序、`DECIMAL` 精度和带时区的时间往返、取消（DBA 和普通用户）、GB18030 实例 — 2026-12-29，8.1.4.6。生僻字和表情符号还没有单独测
- [x] SQL Server：`GO` 拆分、多结果集和消息的顺序、`datetimeoffset` 和 `uniqueidentifier` 往返，以及与 MySQL、PostgreSQL、SQLite 互传 — 2026-12-29，2017 / 2019 / 2022。与 Oracle、达梦互传还没有测
- [x] ClickHouse：嵌套类型、`Decimal256`、`DateTime64` 往返，返回一部分结果后出错，变更完成后逐值比较 — 2026-12-29，26.8 / 26.3
- [x] Elasticsearch、OpenSearch：`keyword` 与 `text`、`date`、`nested`、`geo_point` 往返，`search_after` 分页；Elasticsearch 7.10.2 OSS 和 OpenSearch 1.x 再测没有 PIT 时的翻页上限；OpenSearch 再测 SQL、PPL
- [x] Elasticsearch、OpenSearch：导出（没有 PIT 时用 `scroll`）和 `_bulk` 导入的往返
- [ ] MongoDB：`ObjectId`、`Long`、`Decimal128`、`Date`、`Binary`、嵌套文档和数组往返

## 0.2 结束后仍未做

功能代码已经写完，下面这些没有做完，不再为 0.2 改代码。

没有环境，确认有了再测：

- [ ] Oracle 12c、19c；macOS 和 Linux 桌面上的 Instant Client
- [ ] 达梦 8.1.4.6 以外的版本
- [ ] SQL Server 2012 到 2016、Azure SQL Database、Windows 域账户、Microsoft Entra ID
- [ ] ClickHouse Cloud，以及 26.3 以前的版本
- [ ] Windows ARM64、macOS、Linux 安装包

还没有测的：

- [ ] 推送后 CI 的 `check`
- [ ] 达梦驱动客户端证书 live（`DM_TEST_TLCP`）
- [ ] 语句美化后能执行，再美化一次不变（MySQL 的 `DELIMITER`、PostgreSQL 的 `$$` 和 `BEGIN ATOMIC`、SQLite 触发器，以及四种新数据库）
- [ ] 批量执行：出错时继续、合并发送、关闭自动提交；出错语句在一批的开头、中间和结尾；SQL Server 带 `GO`，Oracle 和达梦带 `/`
- [ ] 四种新数据库的边界值、空行、五种格式导出再导入、复制成 INSERT
- [ ] 导入 JSON、Excel、GBK 和带 BOM 的 UTF-8；中途停止和坏行回滚
- [ ] 只读连接上每个写入入口，以及藏在注释、大小写和多条语句里的写入
- [ ] SQL Server 和 ClickHouse 的低权限账户
- [ ] SQL Server 与 Oracle、达梦互传；自增列、分区表和临时表传到其他数据库；外键互相引用、表名超长、目标表已存在
- [ ] 数据同步：键只差大小写、空格或重音；比较之后源或目标被改过；停止或断开后重跑
- [ ] 达梦、SQL Server、ClickHouse 的百万行性能；十万行五十列的滚动；几千张表的对象树
- [ ] 断开网络、并发标签、长时间放置、睡眠唤醒、反复开关连接
- [ ] 用真实的 Navicat `.ncx` 和 DBeaver `data-sources.json` 导入四种新数据库的连接
- [ ] 应用内更新页显示这个版本的说明
- [ ] 系统缩放 150%
- [ ] ClickHouse 两个分片、每个分片两个副本的小集群

已知现象，这次不改：

- [ ] 关闭连接只有标签正在执行或有未提交修改时才确认。上次没有弹出确认框，标题没有核对到
- [ ] 停止执行默认没有快捷键
- [ ] SQL Server 同库数据同步结果相同时，「下一步」仍可点，没有复现步骤
- [ ] 更新日志还没有写：ClickHouse 导入向导新建表的列可以为空；达梦国密私钥密码会保存。已经保存过的达梦连接要重新填一次私钥密码
- [ ] 达梦不同字符集的实例之间，含非 ASCII 字符的 `CHAR` 主键在数据同步时对不上
- [ ] 达梦和 Oracle 互传时，`INTERVAL` 存成文本
- [ ] 达梦非安全版本不能登录 SYSSSO
