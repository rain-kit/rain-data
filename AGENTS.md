# AGENTS.md

Rain Data：基于 Tauri 2 的数据库客户端，功能参考 Navicat（连接管理、对象树、SQL 查询、表数据浏览与编辑、数据传输与同步）。显示名是 Rain Data，仓库是 `rain-kit/rain-data`，包名、可执行文件和数据目录都是 `rain-data`，identifier 是 `com.rain-data.desktop`。后端 Rust 在 `src-tauri`，前端 React + TypeScript 在 `src`。待接入的数据库见 [docs/todolist.md](./docs/todolist.md)。

## 分层

- `commands/`：前端 `invoke` 调用的接口，只做参数转换，返回数据和国际化 key（`Msg`、`ApiError`），不返回文案。
- `service/`：业务逻辑和状态（连接配置、会话池、查询执行）。
- `core/`：数据库驱动（`core/db`）、Redis（`core/redis`）、搜索引擎（`core/search`）和 SQL 处理（`core/sql`），不依赖 Tauri，方便单独测试。
- 自己建立 TCP 连接时用 `core/net` 的 `connect`，不要直接用 `TcpStream::connect`：后者逐个地址等待，`localhost` 先解析成没有响应的 `::1` 时会一直等到超时。由驱动库自己建立连接的（MySQL、PostgreSQL）用 `choices` 取出全部地址，再用 `race` 错开尝试，每次把一个地址交给驱动；不要先开一个 TCP 连接探测，MySQL 会把中断的握手计入 `max_connect_errors`。
- 普通请求用 `invoke`；查询结果这类连续数据用 `tauri::ipc::Channel`，前端每处理完一批调用 `query_ack`，后端未确认的批次过多时暂停读取；列表和状态变化用 `emit` 事件通知前端刷新。
- 新增 SQL 数据库时实现 `core/db` 的 `Session` 并在 `Capabilities` 里声明能力（有没有模式、切换数据库是否要重连、哪些是系统库等）。键值数据库实现 `core/redis` 的 `KvSession`，数据模型标成 `KeyValue`。前端按能力显示，不按数据库类型写分支。
- Elasticsearch / OpenSearch（数据模型 `Search`，不实现 `Session`）：`core/search` 是共用的 HTTP 客户端（reqwest，认证、TLS、路径前缀，SSH 隧道和代理经 `Forwarder` 转发、用 `resolve` 保住证书主机名）、Amazon OpenSearch Service 的 IAM 认证（`aws.rs`：每个请求按 SigV4 签名，区域从终端节点地址识别，凭证在连接里填写，会话令牌按 `aws.sessionToken` 存在 `secrets.json`；`service/conn` 的 `search_auth` 把连接配置转成 `Auth`）、版本识别（`version.rs` 按 `GET /`、`_xpack`、插件算出 `Features`，其他代码只看 features，不比较版本号）、`_cat` 解析、映射展开、条件转 Query DSL 和分页请求体、控制台请求拆分（UTF-16 偏移）和只读判断，以及导入导出的文档转换、`_bulk` 分批和响应解析（`bulk.rs`）。`service/search` 的 `SearchPool` 由 `DbPool` 持有，每个打开的连接一个客户端，缓存映射，按文档标签管理 PIT（没有 PIT 时 from + size，到 `max_result_window` 为止），执行控制台请求并按 `X-Opaque-Id` 取消任务，只读连接拒绝写请求；文档的导出（PIT + `search_after`，没有 PIT 时用 scroll）和 `_bulk` 导入在子模块 `service/search/transfer.rs`，作为后台任务经 `Tasks` 停止，文件读写复用 `core/export` 和 `core/import`。前端的索引列表和映射缓存在 `lib/search.ts` 的 `searchStore`，写操作后用 `notifySearchChanged` 通知对象树和各标签刷新；标签是 `searchindices`、`searchdocs`、`searchconsole`，集群信息放在服务器监控标签里（`components/SearchServer.tsx`）。
- Oracle（`core/db/oracle`）：`client.rs` 是在 `odpic-sys`（ODPI-C）上自己写的薄封装，驱动调用只放在这一个文件；`mod.rs` 是会话，`meta.rs` 读数据字典和 DDL，`partition.rs` 拼出分区定义，`net.rs` 拼写和解析连接描述（含 `tnsnames.ora`、经隧道和代理时改写地址），`wallet.rs` 准备钱包，`users.rs`、`jobs.rs` 读用户和作业，`bind.rs` 把上层生成的字面量换成绑定变量：多行 `VALUES` 用数组绑定一次发送，超过 4000 字节的文本和二进制值也靠它写入。调用都是阻塞的，在 `spawn_blocking` 里执行。取消先用 `dpiConn_breakExecution`，2 秒没有停下时另开会话执行 `ALTER SYSTEM CANCEL SQL`（18c 及以上，要有权限），仍然没有停下就放弃等待、丢弃会话，由还在执行的线程结束时回滚。
  - 客户端库（Instant Client）不随安装包附带，启动时也不加载：第一次连接或检测时按连接里的目录加载，成功后整个进程一直用它，换目录要重启。Linux 上只指定目录不够，还要用 `ldconfig` 把目录加进库搜索路径，否则找不到同目录的 `libnnz.so`。
  - 模式当作数据库这一层（`databases` 和 `databases_are_schemas` 都打开、`schemas` 关闭）：名称放在 `database`，`schema` 为空，打开和关闭、分组、保存的查询都用现有的逻辑，界面按能力改称“模式”。
  - 没有自动提交，由会话模拟：每条语句成功后提交；执行 `SET TRANSACTION READ WRITE` 之后停止，直到 COMMIT、ROLLBACK 或 DDL。DDL 会隐式提交，语句拆分结果里的 `commits` 标出这类语句，手动提交时前端先确认。
  - 空字符串就是 NULL，编辑、比较和同步都按相等处理。只读连接靠语句分类拦截，PL/SQL 块和 `CALL` 一律拒绝，23ai 起再打开会话的 `READ_ONLY`。
  - 和其他数据库不同的功能入口看能力：`table_design`、`transfer`、`routine_edit`（能不能编辑例程）、`packages`、`types`、`synonyms`、`trigger_edit`、`sequence_edit`、`monitor`（有没有服务器监控）、`jobs`（定时作业）、`containers`（列出可插拔数据库）。新增 SQL 数据库时一并声明。
- 达梦（只支持 DM8）：驱动是独立仓库 `dm-rs`（包名 `dm-rs`，库名 `dm`），含协议、SM4 通信加密和国密 SSL；本仓库用 crates.io 上的版本引用。`core/db/dameng` 是会话，`meta.rs` 读数据字典，`users.rs` 读用户、会话和参数。层级、PL/SQL 的拆分和隐式事务和 Oracle 共用，按 `DbKind::plsql()` 判断，前端对应 `lib/format.ts` 的 `upperNames`；分页用 `LIMIT ... OFFSET`。
  - 用普通 SSL 还是国密 SSL 由服务器决定，握手后才知道，两种设置都要先准备好；加密失败直接报错，不退回明文。`server_version` 后面带上实际使用的加密方式。
  - 取消靠另开一个会话调用 `SP_CANCEL_SESSION_OPERATION`，没有权限，或 5 秒后还没有停下（它打断不了 `DBMS_LOCK.SLEEP`）时断开连接。正在执行的请求和放弃等待在 `core/db/running.rs`，和 Oracle 共用。
  - 大小写、字符集、空字符串是否等于 NULL 随实例变化，连接后读出来再用，不要写死。写入自增列要先打开 `IDENTITY_INSERT`。
- SQL Server（2012 及以上、Azure SQL Database）：驱动是 crates.io 上微软的 `mssql-tds`，不改它的源码；校验证书时只能用系统信任的 CA，并且一定核对主机名，所以没有指定 CA 文件和“校验 CA”。类型只在 `core/db/mssql` 里使用。`mod.rs` 是会话，`value.rs` 转换值，`meta.rs` 读系统视图和拼 DDL，`plan.rs` 解析执行计划，`users.rs`、`jobs.rs` 读账户和代理作业。
 - 以 `GO` 分隔的批次为单位执行，不按分号拆开，规则在 `core/sql/tsql.rs`；一个批次里有多条语句，分类时逐条判断、取最严的结果。服务器给的错误位置是批次内的行号，由后端换算成 UTF-16 偏移。
 - 没有会话级的只读，只读连接全靠语句分类拦截，`EXEC` 和识别不了的语句一律拒绝。
 - 有些能力要连接后才知道（Azure SQL Database 和 Express 没有代理），在 `Session::adjust_caps` 里关掉，不要在前端判断版本。
- ClickHouse（`core/db/clickhouse`）：走 HTTP 接口，不用现成的驱动。`http.rs` 发请求、读响应和错误，`tsv.rs` 解析 `TabSeparatedWithNamesAndTypes`，`mod.rs` 是会话，`meta.rs` 读系统表；引号、转义、`FORMAT` 子句等语法规则在 `core/sql/clickhouse.rs`。
 - 返回一部分结果后出错时状态码仍是 200，要靠响应末尾的 `__exception__` 标记识别，不能把收到的部分当成完整结果。
 - 每个会话有自己的 `session_id`，保住 `SET`、`USE` 和临时表；同一个 `session_id` 同时只能执行一条语句，取消和查询进度用不带它的请求。
 - 和其他数据库不同的地方看能力：`transactions`（关闭时不显示手动提交，导入和批量执行也不开事务）、`mutations`（修改和删除在后台进行，主键不保证唯一）、`server_formats`（导入导出由服务器转换格式）。
 - `mutations` 打开时表数据默认只读，提交走 `service/edit` 的 `apply_mutations`：没有事务，按顺序执行，中途出错返回 `editPartial` 和已完成的数量；提交前用 `impact` 数出每处修改影响几行。排序键和分区键的列在 `TableMeta.locked` 里，不能修改。
 - 只读连接用服务器的 `readonly = 2`，前面仍有语句分类拦截；`SET 名称 = 值` 只影响自己的会话，可以执行，`readonly`、`allow_ddl`、`profile` 除外。变更、磁盘和分区、集群、服务器格式的导入在 `service/clickhouse.rs`，界面是 `components/ClickhouseServer.tsx` 和 `components/MutationBar.tsx`。
- 批量执行（查询标签执行的增删改语句超过 1000 条时，由用户在 `components/BulkRunDialog.tsx` 里选择出错时继续、合并发送、关闭自动提交）：`service/query/bulk.rs` 只回报进度、出错的语句和汇总，结果集丢弃。`Capabilities.batch` 声明一次请求能不能发送多条语句：`Sequential` 依次执行到出错为止，按回报的结果数定位出错的语句；`Atomic` 整批在一个隐式事务里，先按出错位置、再按结果数定位，再重新执行这一批里它前面的语句。`error_aborts_tx` 表示事务里出错后只能回滚，事务里要用保存点隔开每次请求，整批撤销后才能重新执行；整批撤销的那条错误等重新执行到它时再报，出错的语句按顺序列出。新增 SQL 数据库时一并声明。
- 表数据和查询结果的提交（`service/edit`）：先删除、再修改、最后新增，在一个事务里执行，修改和删除必须正好影响一行。删除和修改由 `service/edit/batch.rs` 合并成少量几次请求，新增要取回新行的键，逐条执行。`Capabilities.batch` 不是 `None` 的直接发送多条语句，按每条回报的影响行数检查；SQL Server、Oracle、达梦用 `core/sql/dml` 的 `checked_block` 放进一个批次或语句块，由服务器检查；SQLite 逐条执行；ClickHouse 在 `apply_mutations` 里把修改合并成一个变更，把删除合并成一条条件用 OR 连接的语句。每批前建一个保存点，出错又不知道是哪一条时撤销这一批再逐条执行，所以合并失败只会变慢，集成测试靠 `ApplyResult.requests` 确认真的合并了。新增 SQL 数据库时一并确认能不能合并。
- 实时语法检查在 `core/sql/lint`（结构检查、sqlparser 语法检查、版本规则、表列引用检查），只用本地数据，不访问数据库。驱动通过 `Session::lint_info` 提供版本、表名大小写、表的查找范围和同一连接下各库或模式的表（超过 `MAX_LINT_RELATIONS` 时只给查找范围内的），由 `service/lint` 按「连接 + 数据库」缓存；新增 SQL 数据库时一并实现，并在 `core/sql/lint` 里补上方言和版本规则。
- 语句拆分和美化：`core/sql/split` 是唯一的拆分规则，查询执行、运行 SQL 文件、函数编辑器、同步和语法检查都用它；美化在前端 `src/lib/sqlFormat.ts` 的 `formatScript`（sql-formatter），查询标签和视图编辑器都调用它，不要直接调用 `format`。美化后的 SQL 必须还能执行，和原文只差空白和关键字大小写。新增 SQL 数据库时，两处一起检查：
  - 客户端命令和自定义分隔符（如 MySQL 的 `DELIMITER`、SQL Server 的 `GO`、Oracle 单独一行的 `/`）：不是 SQL，拆分时要识别；sql-formatter 不认识，会把它们和语句并成一行，要在 `formatScript` 里先拆开、原样保留，只美化语句，识别规则和 `core/sql/split` 一致。
  - 主体里带分号的语句（存储过程、函数、触发器、事件、匿名块，如 SQLite 触发器的 `BEGIN ... END`、PostgreSQL 的 `BEGIN ATOMIC ... END` 和 `$$`）：拆分时整段算一条，在 `Splitter::has_body` 等处声明；事务的 `BEGIN`、`END` 仍按分号拆开。
  - 特有的引号、字符串前缀、注释、运算符、参数占位符和账号写法（如 `` `user`@`host` ``）：在 `FORMAT_LANG` 里选对方言，确认美化后没有拆开或改掉。
  - 在 `split.rs` 里加单元测试（含流式拆分），在 `tests/db.rs` 里真实执行一条主体带分号的语句；用上面这些写法各美化一次，确认结果能执行、再美化一次不变。
- 用户和权限（连接右键菜单打开，`caps.users`）：驱动通过 `Session::user_info`、`users`、`user_def` 读出可授予的权限、账户列表和单个账户（模型在 `core/schema`），语句由 `core/sql/user` 按修改前后生成，预览时密码显示成星号；`service/user` 在临时会话上执行，只读连接不能保存。`UserInfo.levels` 声明有哪些授权范围（库、模式、表、列、序列、例程）和各自可授予的权限，`roles`、`members`、`resource_limits` 等标志决定界面显示角色页、成员和资源限制，`role_options` 打开成员关系的 INHERIT、SET 选项，`default_privileges` 非空时显示默认权限页；删除时按 `DropPlan` 先在每个库里执行、再删除账户。`Session::user_script` 导出账户的创建语句和授权（可选）。Oracle 的语句在 `core/sql/user/oracle.rs`，差别都由 `UserInfo` 的标志声明：`privilege_options`（每项权限单独设置能不能转授）、`fixed_name`（账户不能改名）、`scopes`（连到根容器时分所有容器和当前容器）；`Session::owned_objects` 列出删除用户时会一起删掉的对象，用户就是模式，建或删用户后要刷新对象树。达梦的语句在 `core/sql/user/dameng.rs`，和 Oracle 共用 `Gen`，差别也由标志声明：`unlimited_quotas`（没有配额就是不限制）、`expire_now`（能不能让密码立即过期）、`auto_privileges`、`auto_roles`（新建用户自动得到的权限和角色）。SQL Server 的语句在 `core/sql/user/mssql.rs`：`logins` 表示账户分登录名和各数据库里的用户、角色，这时 `host` 是所在的数据库，登录名为空；`deny` 打开拒绝权限，`account_databases` 是可以选的数据库，`password_policy` 表示有密码策略和默认数据库（Azure SQL Database 没有）。新增 SQL 数据库要支持时实现这三个方法并在能力里打开 `users`。
- 定时作业（连接右键菜单打开，`caps.jobs`，Oracle 的 `DBMS_SCHEDULER` 和 SQL Server 代理）：驱动通过 `Session::job_info`、`jobs`、`job`、`job_runs` 读取，PL/SQL 由 `core/sql/job` 按修改前后生成并给界面预览，`service/job` 在临时会话上执行，只读连接不能保存和操作；界面是 `pages/JobsTab.tsx`。修改作业时要先清掉和新设置冲突的属性，不用的参数值也要重置，否则会盖住程序的默认值。SQL Server 代理的作业由多个步骤和计划组成，`JobInfo.agent` 打开时用 `JobDef.agent`，语句在 `core/sql/job/agent.rs`，界面在 `pages/AgentJob.tsx`。
- 可插拔数据库（`caps.containers`，`Session::containers`）：`components/PdbDialog.tsx` 列出 PDB，打开时由 `ConnService::for_service` 找出服务名、用户和只读、生产标记都相同的连接，没有就复制一个。
- Redis ACL 用户（服务器监控的 ACL 页，Redis 6 以上）：`core/redis/server` 解析 `ACL LIST`，并按编辑后的状态生成一条 `ACL SETUSER`（先清空再重建，版本决定能否用频道和选择器），Cluster 下在每个主节点上执行；`service/kv` 负责只读检查、改名（建新用户后删旧用户）和写入配置（`ACL SAVE` 或 `CONFIG REWRITE`）。
- 打开和关闭数据库（对象树里数据库的右键菜单，`lib/db.tsx` 的 `hasDatabases` 判断哪些连接支持）：打开状态只在前端，记在 `openDbs`，打开数据库或打开它的标签时标记；`closeDatabase` 清掉缓存，由 `Workbench` 先确认、再关掉它的全部标签，后端用 `DbPool::release_database` 释放会话。新增一种属于某个数据库的标签时，把数据库名放在标签的 `database` 里，关闭数据库时就会一起关闭。
- 保存的查询（对象树里每个数据库下的“查询”分类）：`service/saved_query` 把命名的 SQL 按「连接 + 数据库」存在数据目录的 `queries.json`（没有数据库一层的连接记为 `main`），同一个数据库下名称不区分大小写、不能重复，删除连接时一起删除；不访问数据库。前端的列表缓存和改名、删除通知在 `lib/savedQueries.ts`，查询标签按 Ctrl+S 时不保存到文件：关联了查询就按 ID 更新，连接和数据库保持原来的（工具栏换了连接或数据库也不变）；否则另存为查询，保存对话框（`components/SavedQueryDialog.tsx`）默认填工具栏当前的连接和数据库，可以改，数据库为空时要选择。搜索引擎的控制台（`pages/SearchConsole.tsx`）也一样，查询记在连接的 `main` 下，`mode` 记下保存时的模式（rest、sql、esql、ppl），打开时按这个模式恢复；对象树里列在索引、别名、数据流之后，保存对话框只能换到同一类连接。
- SSH 配置（设置的 SSH 页，连接编辑窗口的 SSH 页选择或就地新建）：`service/ssh` 把 `SshProfile`（隧道主机和跳板机）存在数据目录的 `ssh.json`，不含密码；密码存在 `secrets.json` 里 ID 为 `@ssh:<配置 ID>` 的一项。连接只记 `ssh_id`，`ConnService` 在建立连接时取出配置和密码交给 `TunnelSpec::from_conn`；有连接在用时拒绝删除，已经打开的连接重新打开后才用新的配置。导入其他软件的文件时，驱动把 SSH 设置放进只在内存里的 `Connection.ssh`，`SshService::import` 按地址、用户、认证方式、密钥和跳板机合并成已有或新的配置；备份文件带上用到的配置和密钥（全部导出时带上全部）。前端列表在 `lib/store.tsx` 的 `useSshProfiles`，编辑窗口和连接里的选择在 `components/SshEditor.tsx`。
- SSH 密钥（设置 SSH 页切到“密钥”，SSH 编辑窗口里选择或就地导入）：`service/keys` 的 `KeyService` 由 `SshService` 持有，把 `SshKey`（名称、算法、指纹）存在 `ssh.json` 同目录的 `keys.json`，同一个私钥按指纹只存一次；私钥内容和私钥密码存在 `secrets.json` 里 ID 为 `@key:<密钥 ID>` 的一项，不能导出或查看。主机只记 `key_id`，建立连接前 `SshService::load_keys` 把私钥和密码填进只在内存里的 `key_data`、`passphrase`；有 SSH 配置在用时拒绝删除。导入其他软件的文件时，驱动给出的私钥文件路径（`key_file`）在 `SshService::import` 里导入成密钥，读不出来时改为 ssh-agent。前端列表在 `lib/store.tsx` 的 `useKeys`，导入窗口在 `components/KeyImportDialog.tsx`，列表在 `pages/Settings.tsx`。
- 工具窗口（顶栏右上角打开，JSON、编解码、文本处理、AES / RSA、哈希、二维码、HTTP 请求、WebSocket 等）：窗口是 `components/ToolsDialog.tsx`，各个工具在 `pages/tools`，纯函数在 `lib/tools.ts`，不访问数据库。除 AES / RSA 和 HTTP / WebSocket 请求外都在前端计算；AES / RSA 在 `core/crypto`（WebCrypto 没有 ECB、192 位密钥和 RSA PKCS#1 v1.5 加密），命令是 `crypto_aes` 和 `crypto_rsa`，密钥只在内存里，不保存也不写日志；HTTP 由 `service/http` 用 reqwest 发出（只允许 http / https，超时、响应体上限、可停止），命令是 `http_request` 和 `http_cancel`。WebSocket 由 `service/ws` 连接（只允许 ws / wss，TCP 走 `core/net`），命令是 `ws_connect`、`ws_send`、`ws_disconnect`，消息经 `ws:message` 推到前端。保存文件仍用 `bytes_file_save`。

## 文档（必须）

新增或去掉一种数据库客户端，或新增、删除一个功能模块时，同一批改动里更新下面这些说明，不要留着已经没有的数据库或功能：

- [README.md](./README.md)（英文，默认）以及 [docs/README_zh-CN.md](./docs/README_zh-CN.md)、[docs/README_zh-TW.md](./docs/README_zh-TW.md)：开头的支持列表和功能说明，三份内容保持一致，只是语言不同。这种数据库或功能有集成测试、示例数据或性能测试时，开发一节的命令和说明一起改。
- [docs/todolist.md](./docs/todolist.md)：已支持的数据库，以及对应待办的勾选状态。功能写在待办里时，做完或取消也要改这一份。
- [AGENTS.md](./AGENTS.md)：驱动放在哪一层、能力怎么声明、功能落在哪一层。集成测试或性能测试的范围变了，就改下面的检查一节。
- [ChangeLog.md](./ChangeLog.md)：按下一节写用户能看到的变化。

## 国际化（必须）

界面支持简体中文、繁體中文、English 三种语言。

- 界面文案改动要同时更新 `src/locales` 下的 `zh-CN.ts`、`zh-TW.ts`、`en.ts`。
- 后端新增的错误和提示用 `error.rs` 的错误码或 `msg!` 宏定义国际化 key，并在三个语言文件里补上翻译。
- 数据库返回的错误原文作为 `cause` 附在后面，不翻译。
- 日期、文件大小、耗时等格式化放在 `src/lib/format.ts`。
- macOS 的选择文件窗口等系统界面只用应用包声明过的语言显示，声明在 `src-tauri/Info.plist` 的 `CFBundleLocalizations`（开发模式和打包都会合并这个文件），没列出的语言会退回英文。
- 新增一种界面语言时，同一批改动里在 `src-tauri/Info.plist` 的 `CFBundleLocalizations` 加上它的语言代码（如 `ja`）；在 `docs/` 下新建这种语言的 README（如 `README_ja.md`），内容和英文版保持一致；所有 README 开头的 `Languages:` 一行都加上它的链接，上面“文档”一节和这里列出的语言也一起改。

## 位置和偏移

编辑器里的位置统一用 UTF-16 偏移（与 CodeMirror 一致）。后端拆分语句、回报出错位置时负责把字节或字符位置换算成 UTF-16（见 `core/sql`），前端不再换算。

## 更新日志（必须）

每次改动用户能感知到的功能、修复或行为，都要在 [ChangeLog.md](./ChangeLog.md) 记一条，和代码改动一起提交。

- 写进最上面那一节 `## vX.Y.Z`。如果这个版本已经发布（`git tag` 里有 `vX.Y.Z`），就在最上面新建下一个版本的一节，并同步修改版本号（见下文“发布版本”）。
- 每个版本号只能有一节。再次修改尚未发布的版本时，改原来那一节，把新变化合并进去。
- 标题只能是 `## vX.Y.Z`，不要用 `Unreleased` 之类的写法：发布脚本按版本号取内容，找不到当前版本的一节时发布会失败。
- 这一节会原样显示在 Release 说明和应用内的更新页面里，写给用户看：
  - 中文，每条以 `- ` 开头，一句话说清楚变化；
  - 写用户能看到的效果，不写内部实现、文件名和重构细节；
  - 同一个功能在一个版本内多次修改时，更新原来那条，不要重复追加。
- 纯重构、测试、CI、文档等用户无感知的改动不用写。

## 发布版本

1. 三处版本号保持一致：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`（`Cargo.lock` 随编译更新）。
2. `ChangeLog.md` 中有对应的 `## vX.Y.Z` 一节。
3. 推送 `vX.Y.Z` 标签，标签与 `tauri.conf.json` 的版本不一致时发布会失败。

## 依赖管理（必须）

每次增加、删除或升级 npm 依赖，都要同步更新 `package-lock.json`，并和 `package.json` 一起提交。CI 用 `npm ci` 安装依赖，两者不一致时所有平台都会在安装依赖这一步失败。

- 用和 CI 相同版本的 npm 更新锁文件：`npx -y npm@<版本> install --package-lock-only`（目前是 `11.20.0`）。
- 提交前验证锁文件：`npx -y npm@<版本> ci --dry-run --ignore-scripts`，没有报错才算通过。
- 不要手动编辑 `package-lock.json`。

## 改动后的检查

下面的测试（`cargo test`、集成测试、性能测试）都要先问用户，得到同意后才运行；`tsc`、`cargo fmt`、`cargo clippy` 直接运行。

- 前端：`npx tsc --noEmit`
- 后端格式：改过 Rust 代码后，提交前在 `src-tauri` 下运行 `cargo fmt`，用默认配置，不加 `rustfmt.toml`，也不要手动调整成别的排版；`cargo fmt --check` 没有输出才算通过。
- 后端：在 `src-tauri` 下运行 `cargo test`，编译不能有警告。
- CI（`.github/workflows/check.yml`）只检查前端类型和构建，以及后端 `cargo clippy --all-targets`，不跑测试，也不启动数据库。
- 集成测试 `src-tauri/tests/db.rs` 用 Docker 启动 MySQL、PostgreSQL 和 Redis（`tests/docker/compose.yaml`，含 Redis 5、TLS、Cluster 和 Sentinel）；没有 Docker 时只跑 SQLite，设置环境变量 `RAIN_DATA_SKIP_DOCKER=1` 可以跳过 Docker。Elasticsearch 8、7.17、7.10.2 OSS 和 OpenSearch 2、1 在同一个文件的 `search` profile 里，由 `search_servers` 用单独的项目名启动（`cargo test --test db search_servers` 只跑这一部分），覆盖测试连接、版本和功能、认证和证书、SSH 隧道、类型往返、分页、条件、编辑冲突、控制台、导出导入往返、只读和 SQL / PPL / ES|QL。Oracle 的测试在 `tests/oracle/flow.rs`，由 `oracle_server` 用 `oracle` profile 启动 Oracle 23ai Free（`cargo test --test db oracle_server` 只跑这一部分）；要有 Instant Client，目录用 `RAIN_DATA_ORACLE_CLIENT` 指定，没指定又找不到时跳过；设置 `RAIN_DATA_ORACLE=主机:端口/服务名` 和 `RAIN_DATA_ORACLE_PASSWORD`（`system` 的密码）时用已有的数据库，会新建并删除 `RD_A`、`RD_B`、`RD_LIMITED` 三个用户。达梦的测试在 `tests/dameng`，由 `dameng_server` 用 `dameng` profile 启动 UTF-8、GB18030 和打开 SSL 的三个 DM8（`cargo test --test db dameng_server` 只跑这一部分），国密 SSL 的实例在 `dameng-gm` profile，要先编译 GmSSL，编译不了时跳过。镜像不能从仓库拉取，下载后用 `docker load` 导入，没有时跳过并打印下载地址；设置 `RAIN_DATA_DAMENG=主机:端口[,主机:端口]` 和 `RAIN_DATA_DAMENG_PASSWORD`（`SYSDBA` 的密码）时用已有的实例，会新建并删除 `RD_A`、`RD_B`、`RD_LIMITED` 三个用户。驱动自己的测试在 `dm-rs` 仓库里运行。SQL Server 的测试在 `tests/mssql`，由 `mssql_server` 用 `mssql` profile 启动 2022、2019 和 2017（`cargo test --test db mssql_server` 只跑这一部分），镜像只有 x64，其他架构上跳过；设置 `RAIN_DATA_MSSQL=主机:端口[,主机:端口]` 和 `RAIN_DATA_MSSQL_PASSWORD`（`sa` 的密码）时用已有的服务器，会新建并删除 `rd_a`、`rd_b` 两个数据库，以及 `rd_` 开头的登录名、角色和作业。ClickHouse 的测试在 `tests/clickhouse`，由 `clickhouse_server` 用 `clickhouse` profile 启动 26.8 和 26.3（`cargo test --test db clickhouse_server` 只跑这一部分）；设置 `RAIN_DATA_CLICKHOUSE=主机:端口[,主机:端口]`（HTTP 端口）、`RAIN_DATA_CLICKHOUSE_USER` 和 `RAIN_DATA_CLICKHOUSE_PASSWORD` 时用已有的服务器，会新建并删除 `rd_a`、`rd_b` 两个数据库。
- 性能测试 `src-tauri/tests/perf.rs`（百万行表的数据同步，查询标签十万条 INSERT 逐条执行和批量执行的对比，以及 Redis 百万键扫描和 hash、zset 分页；`oracle_workloads` 在 Oracle 上跑这几项，环境变量和集成测试一样，统计耗时和堆内存峰值）默认跳过。改动数据同步、驱动读取或写入、批量执行、Redis 扫描或分页时，设置 `RAIN_DATA_PERF=1` 用 `cargo test --release --test perf -- --nocapture` 运行；`RAIN_DATA_PERF_ROWS` 可以改行数或键数，`RAIN_DATA_PERF_STMTS` 可以改批量执行的语句条数，`RAIN_DATA_PERF_MEMBERS` 可以改成员数。
