![Rain Data](../public/logo.svg)

# Rain Data

以 Tauri 打造的輕量資料庫用戶端，支援 MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle、達夢 DM8、SQL Server、ClickHouse、Redis、Elasticsearch 和 OpenSearch。

Languages: [English](../README.md) · [简体中文](./README_zh-CN.md) · 繁體中文

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-data?style=flat-square)](https://github.com/rain-kit/rain-data/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

## 介面

![查詢和結果](./images/query-zh-TW.png)

![資料表資料](./images/table-zh-TW.png)

![快捷鍵](./images/shortcuts-zh-TW.png)

## 安裝

前往 [Release 頁面](https://github.com/rain-kit/rain-data/releases) 下載對應平台的安裝檔。

> [!NOTE]
> 安裝檔目前尚未簽署。
>
> - **Windows**：SmartScreen 攔截時點選「其他資訊」，再點「仍要執行」。
> - **macOS**：提示「已損毀，無法打開」時，在終端機執行一次：
>
>   ```shell
>   xattr -cr "/Applications/Rain Data.app"
>   ```

## 功能

- **連線管理**：MySQL（含 MariaDB）、PostgreSQL、SQLite、Oracle（12c 以上）、達夢 DM8、SQL Server（2012 以上）和 Azure SQL Database、ClickHouse、Redis、Elasticsearch（7.0 以上）、OpenSearch（1.0 以上），群組（可以新增空群組，拖曳調整連線和群組的順序）、顏色標記、備註、複製連線，儲存前測試連線；SSH 通道（含多層跳板）在「設定 → SSH」裡統一儲存，編輯連線時從清單選擇，多個連線可以共用一個；私鑰在同一頁的「金鑰」裡匯入，加密儲存在程式裡，SSH 設定直接選擇；SSL、HTTP / SOCKS5 代理（每個連線可以不用代理、使用設定裡的預設代理或另外填寫）；正式環境和唯讀標記；匯入匯出連線，可以從其他用戶端匯入（Navicat 匯出的 `.ncx` 檔案、DBeaver 工作區的 `data-sources.json`、Another Redis Desktop Manager 匯出的 `.ano` 檔案）。
- **物件樹**：連線 → 資料庫 → 結構描述 → 物件，資料表、檢視、函式、預存程序、觸發程序、事件、序列（Oracle 和達夢還有套件、類型和同義詞，SQL Server 還有類型和同義詞，ClickHouse 還有字典），以及每個資料庫下列出已儲存 SQL 的「查詢」；MySQL、PostgreSQL、Oracle、達夢、SQL Server、ClickHouse 連線下的資料庫（Oracle 和達夢為結構描述）可以單獨開啟和關閉，關閉時一併關掉它的所有分頁；還可以新增資料庫群組，用右鍵選單或拖曳把資料庫放進群組，群組可以重新命名、刪除和拖曳排序；檢視 DDL，重新命名、複製、清空、刪除；點選資料表或資料庫時，中間的物件清單顯示整個資料庫的資料表及列數、大小等資訊；右側資訊面板顯示所選連線的狀態、位址、SSH 通道和代理等連線資訊，所選資料庫的字元集、大小和物件數量，或所選資料表的列數、大小、引擎和 DDL。底部列顯示目前連線的狀態和延遲（每 5 秒重新整理），以及目前分頁最近執行的 SQL 和執行狀態，最右側的按鈕可以顯示或隱藏連線清單和資訊面板。
- **SQL 查詢**
  - 語法醒目提示，關鍵字、資料庫名稱（結構描述名稱）、資料表名稱、欄位名稱自動完成（含同一連線下其他資料庫的資料表），格式化，查詢記錄；查詢可以命名儲存到所在資料庫下（`Ctrl+S`，不儲存為檔案），在物件樹的「查詢」裡開啟、重新命名和刪除。
  - 即時語法檢查：輸入時在本機檢查，中斷連線也能用；標出語法錯誤、未閉合的引號和括號、目前伺服器版本不支援的寫法，以及不存在的資料庫、資料表和欄位（同一連線下其他資料庫的資料表也會檢查）、未定義的別名和有歧義的欄位。
  - `Ctrl+Enter` 執行游標所在陳述式或選取的部分，`Ctrl+Shift+Enter` 執行全部，執行中隨時停止；多個陳述式的結果分別顯示，出錯時在編輯器裡標出位置。
  - 執行計畫、手動交易，危險陳述式執行前確認。
  - 執行的 INSERT、UPDATE、DELETE 超過 1000 條時先選擇執行方式：出錯時繼續、每次執行多條陳述式、關閉自動提交（在一個交易裡執行、執行完再提交），只顯示進度和出錯的陳述式。
- **結果表格**：虛擬捲動，十萬列結果也流暢；凍結和隱藏欄位、多選、複製為 INSERT / CSV / JSON / Markdown；來自單一資料表的結果可以直接修改。
- **資料表資料**：分頁，篩選與多欄排序面板（依欄位組合條件、加上括號或手寫 WHERE 條件，多欄遞增或遞減排序）；直接編輯儲存格、新增刪除列，提交前預覽 SQL，失敗時整批復原；外部索引鍵跳轉和選擇參考值。
- **設計和編輯**：資料表設計工具（欄位、索引、外部索引鍵、條件約束、資料表選項），檢視、函式、預存程序、MySQL 事件編輯。
- **匯入匯出**：匯出為 CSV、JSON、Excel、SQL、Markdown，匯入精靈，傾印和執行 SQL 檔案（GB 級檔案邊讀邊執行）。
- **傳輸和同步**：不同資料庫之間的資料傳輸，結構同步（可依資料表內的欄位、主索引鍵、索引、外部索引鍵、條件約束和資料表屬性分別勾選同步）和資料同步（百萬列的資料表也只佔很少記憶體）；儲存的設定檔可以在頁面上按右鍵新增群組，拖曳設定檔放進群組。
- **伺服器監控**：處理程序清單、伺服器變數和狀態。
- **使用者與權限**（MySQL、PostgreSQL、Oracle、達夢、SQL Server）：新增、修改和刪除使用者和角色，設定密碼、驗證外掛、密碼有效期、帳戶鎖定和 MySQL 的資源限制（PostgreSQL 為角色屬性），授予伺服器、資料庫、結構描述、資料表、欄位、序列和常式的權限，授予角色、設定預設角色和管理角色成員（PostgreSQL 16 起可以設定 INHERIT 和 SET 選項）；設定 PostgreSQL 日後新建物件的預設權限；刪除 PostgreSQL 角色時可以先在每個資料庫裡轉移它擁有的物件。Oracle 可以設定資料表空間、配額和設定檔，授予系統權限、物件權限和欄位權限（每項單獨設定能不能轉授），在根容器裡管理公用使用者和授權範圍，刪除使用者前列出它擁有的物件。儲存和刪除前預覽要執行的陳述式，可以把使用者匯出成 SQL。
- **Oracle**：依服務名稱、SID 或連線描述連線（可以從 `tnsnames.ora` 檔案選擇別名），支援 SYSDBA、SYSOPER 角色、TCPS、錢包、SSH 通道和代理。需要另外安裝 Oracle 的 [Instant Client](https://www.oracle.com/database/technologies/instant-client/downloads.html)（Basic 或 Basic Light），在連線編輯視窗裡選擇目錄並檢測；Linux 上還要把這個目錄寫進 `/etc/ld.so.conf.d` 下的 `.conf` 檔案，執行 `sudo ldconfig`。連線下面直接列出結構描述。PL/SQL 區塊和用 `/` 分隔的指令碼可以直接執行，`DBMS_OUTPUT` 的輸出和執行結果依順序顯示。資料表資料、資料表設計工具、執行計畫、匯入匯出、資料傳輸、資料同步和結構同步都可以用，分割資料表和臨時資料表保留原來的定義。函式、預存程序、套件、類型和觸發程序可以編輯（新程式碼編譯出錯時還原成原來的定義），函式、預存程序和套件裡的子程式可以填寫參數執行，顯示回傳值、`OUT` 參數和游標；序列可以新增和修改，同義詞可以新增。伺服器監控列出工作階段，可以取消正在執行的陳述式或結束工作階段。`DBMS_SCHEDULER` 作業可以新增、編輯、啟用、停用、立即執行、停止和刪除，檢視執行記錄。連到 CDB 的根容器時，可以列出並開啟各個可插拔資料庫。Windows ARM 沒有對應的 Instant Client。
- **達夢 DM8**：不用安裝用戶端。支援 SSL、國密 SSL（TLCP，SM2、SM3、SM4）和 SM4 通訊加密，以及 SSH 通道和代理；連線的伺服器版本後面顯示實際使用的加密方式。UTF-8 和 GB18030 的執行個體、區分和不區分大小寫的執行個體都能用。連線下面直接列出結構描述。PL/SQL 區塊和用 `/` 分隔的指令碼可以直接執行，`PRINT` 和 `DBMS_OUTPUT` 的輸出和執行結果依順序顯示。資料表資料、資料表設計工具（含自動遞增欄位）、執行計畫、匯入匯出、資料傳輸、資料同步和結構同步都可以用。函式、預存程序、套件、類型和觸發程序可以編輯（新程式碼編譯出錯時還原成原來的定義），函式、預存程序和套件裡的子程式可以填寫參數執行。伺服器監控列出工作階段，可以取消正在執行的陳述式或結束工作階段。可以管理使用者、角色、配額和權限，管理員、稽核員和安全員各自只顯示能修改的帳戶。
- **SQL Server**：不用安裝用戶端。可以用 SQL Server 登入、Windows 驗證（Windows 上是目前使用者，macOS、Linux 用 Kerberos）或 Microsoft Entra ID（瀏覽器登入或服務主體）登入；依連接埠或執行個體名稱連線，加密可以選優先、必須或嚴格（TDS 8.0），驗證憑證時使用系統信任的根憑證，支援 SSH 通道和代理。指令碼依 `GO`（含 `GO n`）分成批次執行，同一批次裡的陳述式可以共用變數；多個結果集、`PRINT` 和 `RAISERROR` 的訊息依順序顯示。資料表資料、資料表設計工具（自動遞增欄位、計算欄位，叢集索引、篩選索引和內含欄位）、執行計畫、匯入匯出、資料傳輸、資料同步和結構同步都可以用。檢視、函式、預存程序和觸發程序可以編輯，函式和預存程序可以填寫參數執行，顯示 `OUTPUT` 參數和傳回值。伺服器監控顯示工作階段和封鎖它的工作階段。可以新增、修改和執行 SQL Server 代理程式作業，包括步驟、排程和執行記錄。可以管理登入、資料庫使用者、角色和權限，包括 `DENY` 和欄位權限。
- **ClickHouse**：使用 HTTP 或 HTTPS 介面，可以加路徑前綴，支援 SSH 通道和代理，不用安裝用戶端。查詢執行時顯示讀取的列數和位元組數，可以隨時停止；`SET` 和暫存資料表在整個分頁裡有效，自己寫了 `FORMAT` 的陳述式依原文顯示傳回的內容。資料表資料預設唯讀，開啟編輯後才能改：修改和刪除由伺服器在背景進行，提交前列出每處修改影響幾列，提交後顯示進度和失敗原因。資料表設計工具可以設定引擎、排序鍵、分割區鍵、TTL、壓縮方式、跳數索引和投影，既有的資料表上不能改的項目會停用。CSV、TSV、JSON、Parquet 檔案可以由伺服器轉換格式來匯入匯出。伺服器監控顯示正在執行的查詢、背景變更、磁碟和分割區用量，以及叢集的分片和複本。不參與資料傳輸、結構同步、資料同步和使用者管理。
- **Redis**：依前置詞瀏覽鍵，依名稱搜尋鍵（預設模糊比對，可以勾選精確搜尋），檢視和編輯各類型的值，命令列、Lua、發佈訂閱、大鍵分析和伺服器監控；支援 ACL（可以新增、編輯和刪除 ACL 使用者）、Sentinel、Cluster 和 TLS。不參與資料傳輸、結構同步和資料同步。
- **Elasticsearch / OpenSearch**：HTTP 或 HTTPS，可以加路徑前綴；不驗證、使用者名稱和密碼、API Key（Elasticsearch）、Bearer Token 或 AWS IAM（Amazon OpenSearch Service 的 SigV4 簽章，填寫存取金鑰）；SSH 通道和代理。連線時辨識版本和發行版，伺服器沒有的功能不顯示。物件樹列出索引（健康狀態、文件數和大小）、別名和資料流，選取後右側資訊面板顯示它的欄位對應和詳細資料。索引概覽顯示叢集健康狀態，索引可以用清單或卡片檢視。文件分頁用時間點快照翻頁，文件再多也能翻到底（不支援的版本最多翻到結果視窗上限），篩選和排序面板和表格資料的一樣（依欄位或在所有欄位裡快速搜尋，用 AND、OR 和括號組合，或手寫 Query DSL），可以依多個欄位排序、選擇取回的 `_source` 欄位，網格、表單或 JSON 檢視，右側顯示詳細資料；可以新增、編輯（直接改欄位只更新改過的欄位，也可以整份修改；期間被別人改過時儲存會失敗）和刪除文件。主控台執行「方法 路徑」加 JSON 請求內容寫成的請求，帶自動完成（包括路徑裡索引的欄位名稱），多個請求的結果並排顯示（可以固定、最大化或上下堆疊），可以用 JSON、表格（`_cat` 和搜尋結果）或彙總樹檢視，可以複製為 curl，大型回應可以儲存到檔案；伺服器支援時還有 SQL、ES|QL 和 PPL 模式。可以新增、刪除、開啟、關閉、重新整理、flush、強制合併、清除快取和清空索引，修改索引設定和對應，新增和刪除別名。可以把文件（全部或符合目前條件的）匯出為 NDJSON、JSON、CSV 或 Excel，也可以從這些格式用 `_bulk` 匯入，顯示進度、可以停止並列出失敗的項目。伺服器監控顯示叢集概覽、節點、分片（可以查看未分配的原因）、工作（可以取消）和叢集設定。唯讀連線拒絕寫入請求，刪除或清空索引要輸入索引名稱確認。
- **工具**：右上角的扳手按鈕開啟工具視窗，有 JSON 格式化、Base64 / Hex / URL / Unicode 編解碼、JWT 解析、QR 碼產生和辨識、文字處理（大小寫、分割、取代、列、空白，以及轉成 JSON 陣列或 SQL 字串清單）、文字比對、AES 加密和解密（CBC、ECB、CTR、GCM）、RSA 加密、解密、簽章和驗章（OAEP、PSS、PKCS#1 v1.5）、雜湊計算（文字和檔案）、UUID、隨機密碼、時間戳轉換、進位轉換、HTTP 請求（方法、位址、查詢參數、驗證、請求標頭和請求內容，顯示狀態、耗時和大小，可以在回應內容、請求標頭和回應標頭之間切換，可以停止，可以複製為 cURL 或 PowerShell），以及 WebSocket（連線 `ws` 或 `wss` 位址，可設定驗證、請求標頭、子協定和逾時；第一頁是訊息，連線後傳送文字或十六進位二進位訊息；下方依分頁顯示收發記錄、握手請求標頭或回應標頭，點一則訊息可以查看內容；「定時傳送」單獨一頁，預設關閉，開啟後預設每 10 秒傳送一次 Ping，也可以改成按間隔傳送文字或二進位訊息）。除 HTTP 和 WebSocket 請求外都在本機計算。
- **快捷鍵**：設定頁可以檢視和修改全部快捷鍵，`Ctrl+P` 快速開啟資料表、檢視和 SQL 檔案。
- **安全**：密碼加密後儲存在本機，與連線設定分開；也可以選擇不儲存密碼。

之後要接入的資料庫見 [待辦](./todolist.md)（簡體中文），各版本的變化見 [更新日誌](../ChangeLog.md)（簡體中文）。

## 開發

需要 Node.js 22+ 和 Rust（stable）。

```shell
npm ci
npm run tauri dev
```

檢查：

```shell
npx tsc --noEmit
cd src-tauri && cargo test
```

整合測試會用 Docker 啟動 MySQL、PostgreSQL 和 Redis（含 Redis 5、TLS、Cluster 和 Sentinel），以及 Elasticsearch 8、7.17、7.10.2 OSS 和 OpenSearch 2、1；沒有 Docker 時只測試 SQLite，設定 `RAIN_DATA_SKIP_DOCKER=1` 可以略過。Oracle 的測試還需要 Instant Client，用 `RAIN_DATA_ORACLE_CLIENT` 指定目錄，找不到時略過；資料庫用 Docker 啟動 Oracle 23ai Free，設定 `RAIN_DATA_ORACLE=主機:連接埠/服務名稱` 和 `RAIN_DATA_ORACLE_PASSWORD`（`system` 的密碼）時用既有的資料庫。達夢的測試需要 DM8 的 Docker 映像檔，它不能從儲存庫拉取，要從[達夢官網](https://download.dameng.com/eco/dm8/dm8_20241022_x86_rh6_64_single.tar)下載後用 `docker load -i` 匯入，沒有時略過；設定 `RAIN_DATA_DAMENG=主機:連接埠[,主機:連接埠]` 和 `RAIN_DATA_DAMENG_PASSWORD`（`SYSDBA` 的密碼）時用既有的執行個體。SQL Server 的測試用 Docker 啟動 2022、2019 和 2017，不是 x64 的機器上略過；設定 `RAIN_DATA_MSSQL=主機:連接埠[,主機:連接埠]` 和 `RAIN_DATA_MSSQL_PASSWORD`（`sa` 的密碼）時用既有的伺服器。ClickHouse 的測試用 Docker 啟動 26.8 和 26.3；設定 `RAIN_DATA_CLICKHOUSE=主機:連接埠[,主機:連接埠]`（HTTP 連接埠）、`RAIN_DATA_CLICKHOUSE_USER` 和 `RAIN_DATA_CLICKHOUSE_PASSWORD` 時用既有的伺服器。

產生一個包含各種物件和型別的 SQLite 範例資料庫，並加入連線清單（`--rows` 是大型資料表的列數，`--tables` 額外產生幾張空資料表）。本機已經有 Redis 時，加上 `--redis 主機:連接埠` 會寫入範例鍵並加入連線：

```shell
cd src-tauri && cargo run --example dev_db -- --rows 100000
cd src-tauri && cargo run --example dev_db -- --redis 127.0.0.1:6379 --redis-password redispw
```

效能測試預設略過，設定 `RAIN_DATA_PERF=1` 執行（`RAIN_DATA_PERF_ROWS`、`RAIN_DATA_PERF_TABLES`、`RAIN_DATA_PERF_SQL_MB` 調整關聯式負載的規模，`RAIN_DATA_PERF_STMTS` 調整批次執行測試的 INSERT 條數，`RAIN_DATA_PERF_MEMBERS` 調整 Redis 大型 hash 和大型 zset 的成員數）：

```shell
cd src-tauri && cargo test --release --test perf -- --nocapture
```

## 授權

[MIT](../LICENSE)
