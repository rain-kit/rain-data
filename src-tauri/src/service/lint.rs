//! 实时语法检查：按「连接 + 数据库」缓存服务器信息，检查本身不访问数据库，断开后也能用。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Deserialize;

use crate::core::db::DbKind;
use crate::core::sql::lint::{
    self, Diagnostic, LintContext, LintIndex, LintInfo, LintMode, SyntaxCache,
};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LintReq {
    pub kind: DbKind,
    pub sql: String,
    /// 没有连接时只做结构和语法检查。
    #[serde(default)]
    pub conn_id: Option<String>,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub mode: LintMode,
    /// 已加载的列：表名 → 列名，表都在 columns_schema 里。
    #[serde(default)]
    pub columns: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub columns_schema: String,
    /// 其他库或模式里已加载的列：（库或模式，表名，列名）。
    #[serde(default)]
    pub other_columns: Vec<(String, String, Vec<String>)>,
    /// 标签里执行过改变表查找范围的语句，不检查不带前缀的表是否存在。
    #[serde(default)]
    pub loose: bool,
}

#[derive(Default)]
pub struct LintService {
    indexes: Mutex<HashMap<(String, String), Arc<LintIndex>>>,
    syntax: Mutex<SyntaxCache>,
}

impl LintService {
    pub fn set(&self, conn_id: &str, database: &str, kind: DbKind, info: &LintInfo) {
        let index = Arc::new(LintIndex::new(kind, info));
        self.indexes
            .lock()
            .unwrap()
            .insert((conn_id.to_string(), database.to_string()), index);
    }

    /// 连接关闭或配置修改后丢掉缓存。
    pub fn forget(&self, conn_id: &str) {
        self.indexes
            .lock()
            .unwrap()
            .retain(|(c, _), _| c != conn_id);
    }

    pub fn lint(&self, req: &LintReq) -> Vec<Diagnostic> {
        let index = req.conn_id.as_ref().and_then(|c| {
            self.indexes
                .lock()
                .unwrap()
                .get(&(c.clone(), req.database.clone()))
                .cloned()
        });
        let columns = lint::columns_map(
            req.kind,
            index.as_deref(),
            &req.columns,
            &req.columns_schema,
            &req.other_columns,
        );
        let ctx = LintContext::new(
            req.kind,
            req.mode,
            index.as_deref(),
            &columns,
            &req.columns_schema,
            req.loose,
        );
        let mut cache = self.syntax.lock().unwrap();
        lint::lint(&req.sql, req.kind, &ctx, &mut cache)
    }
}
