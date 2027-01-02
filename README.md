![Rain Data](./public/logo.svg)

# Rain Data

A lightweight database client built with Tauri, supporting MySQL (including MariaDB), PostgreSQL, SQLite, Oracle, Dameng DM8, SQL Server, ClickHouse, Redis, Elasticsearch and OpenSearch.

基于 Tauri 的轻量数据库客户端，支持 MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle、达梦 DM8、SQL Server、ClickHouse、Redis、Elasticsearch 和 OpenSearch。

Languages: English · [简体中文](./docs/README_zh-CN.md) · [繁體中文](./docs/README_zh-TW.md)

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-data?style=flat-square)](https://github.com/rain-kit/rain-data/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

## Screenshots

![Query and results](./docs/images/query-en.png)

![Table data](./docs/images/table-en.png)

![Shortcuts](./docs/images/shortcuts-en.png)

## Install

Go to the [Release page](https://github.com/rain-kit/rain-data/releases) to download the installer for your platform.

> [!NOTE]
> The installers are not code-signed yet.
>
> - **Windows**: if SmartScreen blocks the installer, click "More info", then "Run anyway".
> - **macOS**: if macOS says the app "is damaged and can't be opened", run this once in Terminal:
>
>   ```shell
>   xattr -cr "/Applications/Rain Data.app"
>   ```

## Features

- **Connection management**: MySQL (including MariaDB), PostgreSQL, SQLite, Oracle (12c+), Dameng DM8, SQL Server (2012+) and Azure SQL Database, ClickHouse, Redis, Elasticsearch (7.0+) and OpenSearch (1.0+). Groups (create empty groups, drag to reorder connections and groups), color labels, notes, duplicate, and test a connection before saving. SSH tunnels (including multi-hop jump hosts) are saved under Settings → SSH and picked from a list in the connection editor, so several connections can share one. Private keys are imported under Keys on the same page, stored encrypted in the app and picked by SSH configs. SSL, and HTTP / SOCKS5 proxies (each connection uses no proxy, the default proxy from settings, or its own). Production and read-only flags. Import and export connections, including import from other clients (`.ncx` files exported by Navicat, `data-sources.json` from a DBeaver workspace, and `.ano` files exported by Another Redis Desktop Manager).
- **Object tree**: connection → database → schema → objects, covering tables, views, functions, stored procedures, triggers, events and sequences (plus packages, types and synonyms on Oracle and Dameng, types and synonyms on SQL Server, and dictionaries on ClickHouse), and a Queries node under each database listing the SQL saved there. On MySQL, PostgreSQL, Oracle, Dameng, SQL Server and ClickHouse connections each database (each schema on Oracle and Dameng) can be opened and closed on its own, and closing one also closes all of its tabs. These connections can also have database groups: put databases into a group from the context menu or by dragging, and rename, delete or drag groups to reorder them. View DDL; rename, copy, empty and drop. Clicking a table or database lists every table in that database in the middle object list, with row counts, sizes and more. The info panel on the right shows the selected connection's status, address, SSH tunnel and proxy; the selected database's charset, size and object counts; or the selected table's row count, size, engine and DDL. The bottom bar shows the current connection's status and latency (refreshed every 5 seconds) and the current tab's last SQL and whether it is running, failed or cancelled; the buttons at its right end show or hide the connection list and the info panel.
- **SQL queries**
  - Syntax highlighting; completion for keywords, database names (schema names), tables and columns, including tables in other databases on the same connection; formatting; query history; save a query under its database with a name (`Ctrl+S`, never to a file) and open, rename or delete it from Queries in the object tree.
  - Live syntax checking runs locally as you type and works while disconnected. It marks syntax errors, unclosed quotes and brackets, syntax the current server version does not support, missing databases, tables and columns (tables in other databases on the same connection are checked too), undefined aliases, and ambiguous columns.
  - `Ctrl+Enter` runs the statement at the cursor or the selection, and `Ctrl+Shift+Enter` runs everything; stop at any time. Results of multiple statements are shown separately, and errors are marked in the editor.
  - Execution plans, manual transactions, and confirmation before dangerous statements.
  - Running more than 1,000 INSERT / UPDATE / DELETE statements asks how to run them first: continue on error, send several statements per request, and turn off auto-commit (run in one transaction and commit at the end). Only progress and failed statements are shown.
- **Result grid**: virtual scrolling keeps 100,000-row results smooth. Freeze and hide columns, multi-select, and copy as INSERT / CSV / JSON / Markdown. Results from a single table can be edited in place.
- **Table data**: pagination, and a filter and multi-column sort panel (combine conditions per column, add parentheses or write a WHERE clause by hand, and sort ascending or descending by several columns). Edit cells and add or delete rows directly, preview the SQL before committing, and roll back everything if anything fails. Follow foreign keys and pick referenced values.
- **Design and editing**: table designer (columns, indexes, foreign keys, constraints, table options), and editors for views, functions, stored procedures and MySQL events.
- **Import and export**: export to CSV, JSON, Excel, SQL and Markdown; an import wizard; dump and run SQL files (GB-sized files are executed as they are read).
- **Transfer and sync**: data transfer between different databases; schema sync (choose columns, primary keys, indexes, foreign keys, constraints and table options per table) and data sync (even million-row tables use little memory). Saved profiles can be sorted into groups by right-clicking the page and dragging profiles into a group.
- **Server monitoring**: process list, server variables and status.
- **Users and privileges** (MySQL, PostgreSQL, Oracle, Dameng, SQL Server): create, edit and delete users and roles; set passwords, authentication plugins, password expiry, account locking and MySQL resource limits (role attributes on PostgreSQL); grant privileges on the server, databases, schemas, tables, columns, sequences and routines; grant roles, set default roles and manage role members (with INHERIT and SET options on PostgreSQL 16+); set PostgreSQL default privileges for objects created later; when deleting a PostgreSQL role, reassign the objects it owns in every database first. On Oracle: tablespaces, quotas and profiles, system, object and column privileges (each with its own grant option), and common users and grants in the root container; dropping a user lists the objects it owns first. Statements are previewed before saving or deleting, and a user can be exported as SQL.
- **Oracle**: connect by service name, SID or connect descriptor (aliases can be picked from a `tnsnames.ora` file), with the SYSDBA and SYSOPER roles, TCPS, wallets, SSH tunnels and proxies. Oracle's [Instant Client](https://www.oracle.com/database/technologies/instant-client/downloads.html) (Basic or Basic Light) must be installed separately; choose its directory in the connection editor, which can also check it. On Linux, also add that directory to a `.conf` file in `/etc/ld.so.conf.d` and run `sudo ldconfig`. Schemas are listed directly under the connection. PL/SQL blocks and scripts separated by `/` run as they are, and `DBMS_OUTPUT` appears in order with the results. Table data, the table designer, execution plans, import and export, data transfer, data sync and schema sync all work, and partitioned and temporary tables keep their definitions. Functions, procedures, packages, types and triggers can be edited (if the new code does not compile, the previous definition is restored), and functions, procedures and package members can be run with parameters, showing return values, `OUT` parameters and cursors. Sequences can be created and altered, and synonyms created. Server monitoring lists sessions and can cancel their statement or end them. `DBMS_SCHEDULER` jobs can be created, edited, enabled, disabled, run, stopped and dropped, with their run history. When connected to the root of a CDB, its pluggable databases are listed and can be opened. There is no Instant Client for Windows on ARM.
- **Dameng DM8**: no client library to install. Connect with SSL, GM SSL (TLCP with SM2, SM3 and SM4) or SM4 communication encryption, over SSH tunnels and proxies; the server version shown for the connection includes the encryption actually in use. UTF-8 and GB18030 instances, case-sensitive or not, are supported. Schemas are listed directly under the connection. PL/SQL blocks and scripts separated by `/` run as they are, and `PRINT` and `DBMS_OUTPUT` appear in order with the results. Table data, the table designer (including identity columns), execution plans, import and export, data transfer, data sync and schema sync all work. Functions, procedures, packages, types and triggers can be edited (if the new code does not compile, the previous definition is restored), and functions, procedures and package members can be run with parameters. Server monitoring lists sessions and can cancel their statement or end them. Users, roles, quotas and privileges can be managed; administrators, auditors and security officers each see only the accounts they can change.
- **SQL Server**: no client library to install. Sign in with a SQL Server login, Windows authentication (the current user on Windows, Kerberos on macOS and Linux) or Microsoft Entra ID (browser sign-in or a service principal); connect by port or instance name, with optional, required or strict (TDS 8.0) encryption (certificates are verified against the system's trusted roots), over SSH tunnels and proxies. Scripts run in batches separated by `GO` (including `GO n`), so variables work across the statements of a batch; multiple result sets, `PRINT` and `RAISERROR` messages appear in order. Table data, the table designer (identity and computed columns, clustered, filtered and covering indexes), execution plans, import and export, data transfer, data sync and schema sync all work. Views, functions, procedures and triggers can be edited, and routines can be run with parameters, showing `OUTPUT` values and the return value. Server monitoring shows sessions and who is blocking them. SQL Server Agent jobs can be created, edited and run, with their steps, schedules and history. Logins, database users, roles and privileges can be managed, including `DENY` and column privileges.
- **ClickHouse**: connects over the HTTP or HTTPS interface with an optional path prefix, SSH tunnels and proxies; no client library to install. Queries show rows and bytes read while they run and can be stopped; `SET` and temporary tables last for the whole tab, and a statement with its own `FORMAT` shows the returned text as is. Table data is read-only until you turn on editing: updates and deletes run in the background on the server, so before committing you see how many rows each change affects, and afterwards the progress and any failure reason. The table designer covers engines, sorting and partition keys, TTL, codecs, skipping indexes and projections, and disables what cannot change on an existing table. CSV, TSV, JSON and Parquet files can be imported and exported with the server doing the conversion. Server monitoring shows running queries, mutations, disk and partition usage, and cluster shards and replicas. Not included in data transfer, schema sync, data sync or user management.
- **Redis**: browse keys by prefix, search keys by name (fuzzy by default, with an exact match option), view and edit values of every type, a command console, Lua, pub/sub, big key analysis and server monitoring. Supports ACL (including creating, editing and deleting ACL users), Sentinel, Cluster and TLS. Redis is not part of data transfer, schema sync or data sync.
- **Elasticsearch / OpenSearch**: HTTP or HTTPS with an optional path prefix; no authentication, username and password, API key (Elasticsearch), bearer token or AWS IAM (SigV4 signing for Amazon OpenSearch Service, with access keys); SSH tunnels and proxies. The version and distribution are detected on connect, and features the server lacks are hidden. The object tree lists indices (with health, document count and size), aliases and data streams; the info panel on the right shows the selected one's field mappings and details. The index overview shows cluster health and every index as a list or cards. The documents tab pages through any number of documents with point-in-time snapshots (falling back to the result window limit on versions without them), with the same filter and sort panel as table data (conditions per field or a quick search across all fields, combined with AND, OR and brackets, or hand-written Query DSL), multi-field sorting, `_source` field selection, grid, form or JSON views and a detail panel; documents can be added, edited in place field by field or as a whole (saving fails if someone changed the document meanwhile) and deleted. The console runs requests written as `METHOD /path` followed by a JSON body, with completion (including field names of the index in the path), shows the results of several requests side by side (pin, maximize, or stack them) as JSON, a table (`_cat` and search hits) or an aggregation tree, copies a request as curl, and saves large responses to a file; it also has SQL, ES|QL and PPL modes when the server supports them. Create, delete, open, close, refresh, flush, force-merge, clear the cache of and empty indices, edit index settings and mappings, and add or delete aliases. Export documents to NDJSON, JSON, CSV or Excel (all or those matching the current conditions) and import them from the same formats with `_bulk`, with progress, cancel and a list of failed items. Server Monitor shows cluster overview, nodes, shards (with the reason a shard is unassigned), tasks (cancellable) and cluster settings. Read-only connections reject write requests, and deleting or emptying an index requires typing its name.
- **Tools**: the wrench button at the top right opens a tools window with a JSON formatter, Base64 / Hex / URL / Unicode encoding, a JWT decoder, QR code generation and scanning, text transform (case, split, replace, lines, whitespace, and converting to a JSON array or SQL string list), text compare, AES encryption and decryption (CBC, ECB, CTR and GCM), RSA encryption, decryption, signing and verification (OAEP, PSS and PKCS#1 v1.5), hashes (text and files), UUIDs, random passwords, timestamp conversion, number base conversion, an HTTP request tool (method, URL, query parameters, auth, headers and body; shows status, timing, size, and can switch among the body, request headers and response headers; requests can be stopped; the request can be copied as cURL or PowerShell), and a WebSocket tool (connect to a `ws` or `wss` URL with auth, headers, subprotocol and timeout; the first page is Message, where you send text or hex binary messages; the area below switches among the message list, handshake request headers and response headers, and clicking a message shows its content; a separate Repeat send page, off by default, can send a Ping every 10 seconds after connecting or repeat a text or binary message on an interval). Everything except HTTP and WebSocket requests runs locally.
- **Shortcuts**: view and change every shortcut in settings; `Ctrl+P` quickly opens tables, views and SQL files.
- **Security**: passwords are stored encrypted on your device, separate from connection configs; you can also choose not to save them.

Databases planned next are listed in the [to-do list](./docs/todolist.md) (in Chinese), and changes in each version are in the [changelog](./ChangeLog.md) (in Chinese).

## Development

Requires Node.js 22+ and Rust (stable).

```shell
npm ci
npm run tauri dev
```

Checks:

```shell
npx tsc --noEmit
cd src-tauri && cargo test
```

Integration tests start MySQL, PostgreSQL and Redis (including Redis 5, TLS, Cluster and Sentinel), plus Elasticsearch 8, 7.17 and 7.10.2 OSS and OpenSearch 2 and 1, in Docker. Without Docker only SQLite is tested; set `RAIN_DATA_SKIP_DOCKER=1` to skip Docker. Oracle tests also need Instant Client: set `RAIN_DATA_ORACLE_CLIENT` to its directory, or they are skipped when it cannot be found. They start Oracle 23ai Free in Docker, or use an existing database when `RAIN_DATA_ORACLE=host:port/service` and `RAIN_DATA_ORACLE_PASSWORD` (the password of `system`) are set. Dameng tests need the DM8 Docker image, which can't be pulled from a registry: download it from [dameng.com](https://download.dameng.com/eco/dm8/dm8_20241022_x86_rh6_64_single.tar) and import it with `docker load -i`; without it they are skipped. Set `RAIN_DATA_DAMENG=host:port[,host:port]` and `RAIN_DATA_DAMENG_PASSWORD` (the password of `SYSDBA`) to use existing instances. SQL Server tests start 2022, 2019 and 2017 in Docker and are skipped on machines that are not x64; set `RAIN_DATA_MSSQL=host:port[,host:port]` and `RAIN_DATA_MSSQL_PASSWORD` (the password of `sa`) to use existing servers. ClickHouse tests start 26.8 and 26.3 in Docker; set `RAIN_DATA_CLICKHOUSE=host:port[,host:port]` (HTTP ports), `RAIN_DATA_CLICKHOUSE_USER` and `RAIN_DATA_CLICKHOUSE_PASSWORD` to use existing servers.

Generate a SQLite sample database containing all kinds of objects and types, and add it to the connection list (`--rows` is the row count of the large table, `--tables` adds that many extra empty tables). If Redis is already running locally, add `--redis host:port` to write sample keys and add a connection:

```shell
cd src-tauri && cargo run --example dev_db -- --rows 100000
cd src-tauri && cargo run --example dev_db -- --redis 127.0.0.1:6379 --redis-password redispw
```

Performance tests are skipped by default; set `RAIN_DATA_PERF=1` to run them (`RAIN_DATA_PERF_ROWS`, `RAIN_DATA_PERF_TABLES` and `RAIN_DATA_PERF_SQL_MB` adjust the size of the relational workload, `RAIN_DATA_PERF_STMTS` sets how many INSERT statements the batch-execution test runs, and `RAIN_DATA_PERF_MEMBERS` sets the member count of the large Redis hash and zset):

```shell
cd src-tauri && cargo test --release --test perf -- --nocapture
```

## License

[MIT](./LICENSE)
