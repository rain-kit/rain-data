use std::fmt;

use serde::Serialize;

use crate::i18n::Msg;

/// 返回给前端的错误，序列化为 `{ code, i18n, params }`：code 区分错误类型，i18n 和 params 由前端翻译成文案。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ApiError {
    pub code: u32,
    #[serde(flatten)]
    pub msg: Msg,
    /// SQL 出错的位置（UTF-16 偏移，从 0 开始），前端用来定位到编辑器里。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "错误码:{},消息:{},i18n:{}",
            self.code,
            self.msg.text(),
            self.msg.i18n
        )
    }
}

impl std::error::Error for ApiError {}

pub type ApiResult<T> = Result<T, ApiError>;

/// 错误码定义：码值、国际化 key、中文说明（只用于日志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Code(pub u32, pub &'static str, pub &'static str);

impl Code {
    pub fn err(self) -> ApiError {
        ApiError {
            code: self.0,
            msg: Msg::new(self.1, self.2.to_string(), Vec::new()),
            position: None,
        }
    }

    /// 附带底层错误原文，前端显示为“错误码文案: 原文”。
    pub fn cause(self, cause: impl fmt::Display) -> ApiError {
        let mut e = self.err();
        e.msg = e.msg.with_cause(cause);
        e
    }

    /// 用更具体的消息代替错误码本身的文案。
    pub fn msg(self, msg: Msg) -> ApiError {
        ApiError {
            code: self.0,
            msg,
            position: None,
        }
    }

    /// 驱动说清了原因时用它的文案，否则附带数据库返回的原文。
    pub fn db(self, e: crate::core::db::DbError) -> ApiError {
        match e.reason {
            Some(m) => self.msg(*m),
            None => self.cause(e),
        }
    }
}

impl From<Code> for ApiError {
    fn from(c: Code) -> Self {
        c.err()
    }
}

impl From<crate::core::db::DbError> for ApiError {
    fn from(e: crate::core::db::DbError) -> Self {
        let mut err = match e.reason {
            Some(m) => DB_EXEC_FAILED.msg(*m),
            None => DB_EXEC_FAILED.cause(&e.message),
        };
        err.position = e.position;
        err
    }
}

// -------------------- 系统 -------------------- //
pub const SERVICE_ERROR: Code = Code(1, "err.service", "系统异常");
pub const PARAM_INVALID: Code = Code(2, "err.paramInvalid", "请求参数错误");
pub const OPEN_URL_FAILED: Code = Code(4, "err.openUrlFailed", "打开链接失败");
pub const SECRET_STORE_FAILED: Code = Code(5, "err.secretStoreFailed", "保存密码失败");
pub const SECRET_READ_FAILED: Code = Code(6, "err.secretReadFailed", "读取已保存的密码失败");
pub const SETTING_SAVE_FAILED: Code = Code(10, "err.settingSaveFailed", "保存设置失败");
pub const UPDATE_CHECK_FAILED: Code = Code(11, "err.updateCheckFailed", "检查更新失败");
pub const UPDATE_INSTALL_FAILED: Code = Code(12, "err.updateInstallFailed", "更新失败");
pub const FILE_IO: Code = Code(14, "err.fileIo", "读写文件失败");
pub const UPDATE_NOT_AVAILABLE: Code = Code(
    13,
    "err.updateNotAvailable",
    "没有可直接安装的新版本，请前往下载页更新",
);

// -------------------- 连接配置 100000 -------------------- //
pub const CONN_NOT_FOUND: Code = Code(100001, "err.connNotFound", "连接不存在");
pub const CONN_INVALID: Code = Code(100002, "err.connInvalid", "连接配置无效");
pub const CONN_FILE_INVALID: Code =
    Code(100003, "err.connFileInvalid", "connections.json 格式错误");
pub const CONN_FILE_IO: Code = Code(100004, "err.connFileIo", "读写 connections.json 失败");
pub const CONN_PASSWORD_REQUIRED: Code = Code(
    100005,
    "err.connPasswordRequired",
    "没有保存密码，请输入密码",
);
pub const SSH_NOT_FOUND: Code = Code(100006, "err.sshNotFound", "SSH 配置不存在，可能已被删除");
pub const SSH_INVALID: Code = Code(100007, "err.sshInvalid", "SSH 配置无效");
pub const SSH_FILE_IO: Code = Code(100008, "err.sshFileIo", "读写 ssh.json 失败");
pub const SSH_IN_USE: Code = Code(100009, "err.sshInUse", "还有连接在使用这个 SSH 配置");
pub const KEY_NOT_FOUND: Code = Code(100010, "err.keyNotFound", "密钥不存在，可能已被删除");
pub const KEY_INVALID: Code = Code(100011, "err.keyInvalid", "密钥无效");
pub const KEY_EXISTS: Code = Code(100012, "err.keyExists", "这个密钥已经导入过");
pub const KEY_FILE_IO: Code = Code(100013, "err.keyFileIo", "读写 keys.json 失败");
pub const KEY_IN_USE: Code = Code(100014, "err.keyInUse", "还有 SSH 配置在使用这个密钥");

// -------------------- SSH 隧道、代理 200000 -------------------- //
pub const SSH_FAILED: Code = Code(200001, "err.sshFailed", "SSH 隧道连接失败");
pub const HOST_KEY_EXPIRED: Code = Code(200003, "err.hostKeyExpired", "指纹确认已超时或已取消");
pub const TUNNEL_FAILED: Code = Code(200004, "err.tunnelFailed", "经隧道连接数据库失败");
pub const PROXY_FAILED: Code = Code(200005, "err.proxyFailed", "代理不可用");
pub const UPDATE_PROXY_FAILED: Code =
    Code(200006, "err.updateProxyFailed", "经代理访问 GitHub 失败");

// -------------------- 数据库连接 300000 -------------------- //
pub const DB_CONNECT_FAILED: Code = Code(300001, "err.dbConnectFailed", "连接数据库失败");
pub const SESSION_NOT_FOUND: Code = Code(300002, "err.sessionNotFound", "会话不存在或已关闭");
pub const CONN_INIT_FAILED: Code = Code(300003, "err.connInitFailed", "执行连接初始化语句失败");
pub const ORACLE_CLIENT_MISSING: Code = Code(
    300004,
    "err.oracleClientMissing",
    "没有找到 Oracle Instant Client",
);

// -------------------- 执行 SQL 400000 -------------------- //
pub const DB_EXEC_FAILED: Code = Code(400001, "err.dbExecFailed", "执行失败");
pub const QUERY_NOT_FOUND: Code = Code(400002, "err.queryNotFound", "查询不存在或已结束");
pub const SESSION_BUSY: Code = Code(400003, "err.sessionBusy", "上一条语句还在执行");
pub const TX_OPEN: Code = Code(400004, "err.txOpen", "事务还没有提交或回滚");
pub const PREVIEW_NOT_QUERY: Code = Code(400005, "err.previewNotQuery", "只能预览一条查询语句");
pub const EXPLAIN_ONE: Code = Code(400006, "err.explainOne", "一次只能查看一条语句的执行计划");
pub const SAVED_QUERY_EXISTS: Code = Code(
    400007,
    "err.savedQueryExists",
    "这个数据库下已经有同名的查询",
);
pub const SAVED_QUERY_NOT_FOUND: Code =
    Code(400008, "err.savedQueryNotFound", "查询不存在，可能已被删除");
pub const TX_FAILED: Code = Code(
    400010,
    "err.txFailed",
    "事务已被数据库回滚，没有提交的修改没有保存",
);
pub const SAVED_QUERY_IO: Code = Code(400009, "err.savedQueryIo", "读写保存的查询失败");

// -------------------- 表数据编辑 500000 -------------------- //
pub const EDIT_NO_KEY: Code = Code(500001, "err.editNoKey", "表没有主键或唯一键，不能编辑");
pub const EDIT_KEY_TRUNCATED: Code = Code(
    500002,
    "err.editKeyTruncated",
    "定位行的二进制值太长，不能编辑",
);
pub const EDIT_ROW_CHANGED: Code = Code(
    500003,
    "err.editRowChanged",
    "要修改的行不存在或已被修改，已回滚",
);
pub const EDIT_FAILED: Code = Code(500004, "err.editFailed", "提交失败，已回滚");
pub const READ_ONLY: Code = Code(500005, "err.readOnly", "只读连接不能修改数据");
pub const EDIT_ROW_NOT_FOUND: Code = Code(
    500006,
    "err.editRowNotFound",
    "这一行不存在或已被修改，请刷新后重试",
);
pub const EDIT_FILE_TOO_LARGE: Code = Code(500007, "err.editFileTooLarge", "文件太大，不能载入");
pub const EDIT_OTHER_DATABASE: Code = Code(
    500009,
    "err.editOtherDatabase",
    "这个结果来自另一个数据库，请切换回去或重新执行查询",
);
pub const EDIT_PARTIAL: Code = Code(
    500009,
    "err.editPartial",
    "提交到一半出错，前面的修改已经生效",
);
pub const EDIT_VALUE_NULL: Code = Code(500008, "err.editValueNull", "值为 NULL，没有内容可以保存");

// -------------------- 结构设计、DDL 600000 -------------------- //
pub const DDL_NOT_FOUND: Code = Code(
    600001,
    "err.ddlNotFound",
    "对象不存在，或没有权限查看它的定义",
);
pub const OBJECT_UNSUPPORTED: Code =
    Code(600002, "err.objectUnsupported", "这种数据库不支持此操作");
pub const OBJECT_NAME_EMPTY: Code = Code(600003, "err.objectNameEmpty", "名称不能为空");
pub const OBJECT_OPTION_INVALID: Code = Code(
    600004,
    "err.objectOptionInvalid",
    "字符集和排序规则只能包含字母、数字和 _-.",
);
pub const OBJECT_FAILED: Code = Code(600005, "err.objectFailed", "执行失败");
pub const DESIGN_NOT_FOUND: Code = Code(600006, "err.designNotFound", "表不存在，可能已被删除");
pub const DESIGN_INVALID: Code = Code(600007, "err.designInvalid", "表结构不完整");
pub const DEF_INVALID: Code = Code(600008, "err.defInvalid", "定义不完整");
pub const USER_NOT_FOUND: Code = Code(600009, "err.userNotFound", "用户不存在，可能已被删除");
pub const JOB_NOT_FOUND: Code = Code(600010, "err.jobNotFound", "作业不存在，可能已被删除");

// -------------------- 导入导出、转储 700000 -------------------- //
pub const EXPORT_NOT_QUERY: Code = Code(700001, "err.exportNotQuery", "只能导出只读查询语句的结果");
pub const EXPORT_NO_RESULT: Code = Code(700002, "err.exportNoResult", "语句没有返回结果集");
pub const EXPORT_TOO_MANY_ROWS: Code = Code(
    700003,
    "err.exportTooManyRows",
    "Excel 最多 1048575 行，请改用 CSV",
);
pub const CONN_FILE_UNKNOWN: Code =
    Code(700004, "err.connFileUnknown", "不是 Rain Data 导出的文件");
pub const EXPORT_PASSWORD_REQUIRED: Code =
    Code(700005, "err.exportPasswordRequired", "请设置导出密码");
pub const CONN_FILE_PASSWORD_WRONG: Code =
    Code(700006, "err.connFilePasswordWrong", "导出密码不正确");
pub const IMPORT_FILE_INVALID: Code = Code(700007, "err.importFileInvalid", "读取导入文件失败");
pub const IMPORT_NO_MAPPING: Code = Code(700008, "err.importNoMapping", "至少要为一个字段选择来源");
pub const IMPORT_NO_KEY: Code = Code(
    700009,
    "err.importNoKey",
    "更新模式需要目标表有主键或唯一键，并且为它们选择了来源字段",
);
pub const CONN_IMPORT_FAILED: Code = Code(700010, "err.connImportFailed", "导入失败");
pub const NAVICAT_FILE_INVALID: Code = Code(
    700011,
    "err.navicatFileInvalid",
    "不是 Navicat 导出的连接文件",
);
pub const DBEAVER_FILE_INVALID: Code = Code(
    700012,
    "err.dbeaverFileInvalid",
    "不是 DBeaver 的连接配置文件",
);
pub const ARDM_FILE_INVALID: Code = Code(
    700013,
    "err.ardmFileInvalid",
    "不是 Another Redis Desktop Manager 导出的连接文件",
);

// -------------------- 数据传输、同步 800000 -------------------- //
pub const TRANSFER_SAME_TARGET: Code =
    Code(800001, "err.transferSameTarget", "源表和目标表是同一张表");
pub const TRANSFER_NO_OBJECTS: Code = Code(800002, "err.transferNoObjects", "没有选择要传输的对象");
pub const PROFILE_IO: Code = Code(800003, "err.profileIo", "读写配置文件失败");
pub const PROFILE_NOT_FOUND: Code = Code(800004, "err.profileNotFound", "配置不存在，可能已被删除");
pub const SYNC_KIND_MISMATCH: Code = Code(
    800005,
    "err.syncKindMismatch",
    "结构同步只支持同类型的数据库",
);
pub const SNAPSHOT_INVALID: Code = Code(800006, "err.snapshotInvalid", "不是有效的结构快照文件");
pub const DATA_SYNC_KIND_MISMATCH: Code = Code(
    800007,
    "err.dataSyncKindMismatch",
    "数据同步只支持同类型的数据库",
);
pub const DATA_SYNC_TABLE_MISSING: Code = Code(800008, "err.dataSyncTableMissing", "表不存在");
pub const DATA_SYNC_NO_KEY: Code = Code(
    800009,
    "err.dataSyncNoKey",
    "表没有主键或唯一键，请指定比较键",
);
pub const DATA_SYNC_KEY_MISSING: Code = Code(
    800010,
    "err.dataSyncKeyMissing",
    "比较键的列在源表或目标表中不存在",
);
pub const DATA_SYNC_DUPLICATE_KEY: Code = Code(
    800011,
    "err.dataSyncDuplicateKey",
    "比较键的值有重复，不能用它定位行",
);
pub const DATA_SYNC_ORDER: Code = Code(
    800012,
    "err.dataSyncOrder",
    "返回的行没有按比较键排序，无法比较",
);
pub const DATA_SYNC_EXPIRED: Code =
    Code(800013, "err.dataSyncExpired", "比较结果已失效，请重新比较");
pub const RUN_LOG_IO: Code = Code(800014, "err.runLogIo", "读写运行记录失败");
pub const RUN_LOG_NOT_FOUND: Code =
    Code(800015, "err.runLogNotFound", "运行记录不存在，可能已被清除");
pub const PROFILE_GROUP_EXISTS: Code = Code(800016, "err.profileGroupExists", "已经有同名的分组");
pub const PROFILE_GROUP_NOT_FOUND: Code = Code(
    800017,
    "err.profileGroupNotFound",
    "分组不存在，可能已被删除",
);

// -------------------- Redis 900000 -------------------- //
pub const KV_KEY_EXISTS: Code = Code(900001, "err.kvKeyExists", "键已存在");
pub const KV_KEY_NOT_FOUND: Code = Code(
    900002,
    "err.kvKeyNotFound",
    "键不存在，可能已被删除或已过期",
);
pub const KV_KEY_CHANGED: Code = Code(
    900003,
    "err.kvKeyChanged",
    "键在打开后被修改过，这次提交已放弃，请刷新后重试",
);
pub const KV_COMMAND_INVALID: Code =
    Code(900004, "err.kvCommandInvalid", "命令格式不正确：引号不配对");
pub const KV_COMMAND_UNSUPPORTED: Code = Code(
    900005,
    "err.kvCommandUnsupported",
    "命令行里不能执行订阅、MONITOR 等会持续推送消息的命令，请在发布订阅页里使用",
);
pub const KV_CANCELLED: Code = Code(900006, "err.kvCancelled", "已停止");
pub const KV_WATCH_CLOSED: Code = Code(
    900007,
    "err.kvWatchClosed",
    "连接已断开，订阅或 MONITOR 已停止",
);
pub const KV_SCRIPT_UNKILLABLE: Code = Code(
    900008,
    "err.kvScriptUnkillable",
    "脚本已经写入数据，服务器不允许中途停止，只能等它执行完",
);
pub const KV_DECODE_FAILED: Code = Code(900009, "err.kvDecodeFailed", "值解码失败");
pub const KV_ACL_PERSIST_FAILED: Code = Code(
    900010,
    "err.kvAclPersistFailed",
    "用户已经修改，但写入配置文件失败，服务器重启后会丢失",
);
pub const KV_ACL_EXISTS: Code = Code(900011, "err.kvAclExists", "已经有同名的用户");
pub const KV_ACL_RENAME_DENIED: Code = Code(
    900012,
    "err.kvAclRenameDenied",
    "default 用户和当前登录的用户不能改名",
);

// -------------------- 搜索引擎 1000000 -------------------- //
pub const SEARCH_FAILED: Code = Code(1000001, "err.searchFailed", "请求失败");
pub const SEARCH_UNSUPPORTED: Code = Code(
    1000002,
    "err.searchUnsupported",
    "不是 Elasticsearch 或 OpenSearch 服务器",
);
pub const SEARCH_CONFLICT: Code = Code(
    1000003,
    "err.searchConflict",
    "文档在打开后被修改过，这次保存已放弃，请刷新后重试",
);
pub const SEARCH_CANCELLED: Code = Code(1000004, "err.searchCancelled", "已停止");
pub const SEARCH_BODY_INVALID: Code =
    Code(1000005, "err.searchBodyInvalid", "请求体不是有效的 JSON");
pub const SEARCH_WINDOW: Code = Code(
    1000006,
    "err.searchWindow",
    "已经到了 index.max_result_window 的上限，不能继续往后翻页",
);

// -------------------- 工具 1100000 -------------------- //
pub const HTTP_FAILED: Code = Code(1100001, "err.httpFailed", "请求失败");
pub const HTTP_CANCELLED: Code = Code(1100002, "err.httpCancelled", "已停止");
pub const HTTP_URL_INVALID: Code = Code(1100003, "err.httpUrlInvalid", "只支持 http 或 https 地址");
pub const HTTP_METHOD_INVALID: Code = Code(1100004, "err.httpMethodInvalid", "不支持的请求方法");
pub const HTTP_HEADER_INVALID: Code = Code(1100005, "err.httpHeaderInvalid", "请求头无效");
pub const HTTP_TIMEOUT: Code = Code(1100006, "err.httpTimeout", "请求超时");
pub const WS_FAILED: Code = Code(1100007, "err.wsFailed", "连接失败");
pub const WS_URL_INVALID: Code = Code(1100008, "err.wsUrlInvalid", "只支持 ws 或 wss 地址");
pub const WS_HEADER_INVALID: Code = Code(1100009, "err.wsHeaderInvalid", "请求头无效");
pub const WS_TIMEOUT: Code = Code(1100010, "err.wsTimeout", "连接超时");
pub const WS_NOT_CONNECTED: Code = Code(1100011, "err.wsNotConnected", "还没有连接");
pub const WS_PAYLOAD_INVALID: Code = Code(1100012, "err.wsPayloadInvalid", "要发送的内容无效");
pub const WS_CANCELLED: Code = Code(1100013, "err.wsCancelled", "已停止");
pub const CRYPTO_FAILED: Code = Code(1100014, "err.cryptoFailed", "计算失败");
