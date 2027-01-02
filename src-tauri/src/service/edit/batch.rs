//! 提交删除和修改时，把多条 DELETE、UPDATE 合并成一次请求，不用每行等一次网络往返。
//! 新增要取回新行的键，不合并，由 [`super::apply`] 排在后面逐条执行。
//!
//! - MySQL、PostgreSQL 一次请求发送多条语句，每条各自回报影响的行数；
//! - SQL Server、Oracle、达梦放进一个批次或语句块，由服务器检查每条是否正好影响一行（[`dml::checked_block`]）；
//! - SQLite 没有网络往返，逐条执行。
//!
//! 一批失败又不知道是哪一条时，撤销这一批再逐条执行，错误里的序号和逐条执行时一样。

use async_trait::async_trait;
use tracing::warn;

use super::{edit_failed, exec, row_changed};
use crate::core::db::{Batch, Cell, Column, DbError, DbKind, ResultSink, Session};
use crate::core::sql::dml::{self, Change};
use crate::error::{ApiError, ApiResult};

/// 一次请求最多合并的语句数。
const BATCH_STMTS: usize = 500;
/// 放进一个批次或语句块时最多合并的语句数，太多时服务器编译很慢。
const BLOCK_STMTS: usize = 200;
/// 一次请求最多合并的字节数，低于 MySQL 较早版本默认的 max_allowed_packet（1 MB）。
const BATCH_BYTES: usize = 512 * 1024;
/// 语句块里的字符串字面量最长 4000 字节，更长的语句单独执行，由驱动改成绑定变量。
const BLOCK_STMT_BYTES: usize = 4000;
const SAVEPOINT: &str = "rain_edit_batch";

/// 按执行顺序（[`dml::ordered`]）开头有几处可以合并：全部的删除和修改，只有一处时不用合并，为 0。
pub(super) fn mergeable(changes: &[Change]) -> usize {
    let n = changes
        .iter()
        .filter(|c| !matches!(c, Change::Insert { .. }))
        .count();
    if n > 1 { n } else { 0 }
}

/// 从第 i 条开始最多取 max 条，总共不超过 bytes 字节，返回结尾（不含），至少取一条。
pub(super) fn chunk_end(sizes: &[usize], i: usize, max: usize, bytes: usize) -> usize {
    let mut total = sizes[i];
    let mut j = i + 1;
    while j < sizes.len() && j - i < max {
        total += sizes[j];
        if total > bytes {
            break;
        }
        j += 1;
    }
    j
}

/// 按顺序每条语句影响的行数。
#[derive(Default)]
struct Counts(Vec<u64>);

#[async_trait]
impl ResultSink for Counts {
    fn wants_column_types(&self) -> bool {
        false
    }

    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, _rows: Vec<Vec<Cell>>) -> bool {
        true
    }

    async fn done(&mut self, affected: Option<u64>) {
        self.0.push(affected.unwrap_or(0));
    }
}

/// 从第 i 条开始，可以合并成一次请求的语句的结尾（不含）。
pub(super) fn end(kind: DbKind, stmts: &[String], i: usize) -> usize {
    let max = if kind.caps().batch != Batch::None {
        BATCH_STMTS
    } else if dml::has_checked_block(kind) {
        BLOCK_STMTS
    } else {
        1
    };
    let fits = |s: &String| !kind.plsql() || s.len() <= BLOCK_STMT_BYTES;
    let n = stmts[i..].iter().take(max).take_while(|s| fits(s)).count();
    let sizes: Vec<usize> = stmts[i..].iter().take(n.max(1)).map(String::len).collect();
    i + chunk_end(&sizes, 0, max, BATCH_BYTES)
}

/// 用一次请求执行 stmts，base 是它前面的语句数。
/// 返回 false 时这一批已经撤销，要逐条执行才知道是哪一条出错。
pub(super) async fn run(
    s: &mut dyn Session,
    kind: DbKind,
    stmts: &[String],
    base: usize,
) -> ApiResult<bool> {
    exec(s, &dml::savepoint(kind, SAVEPOINT)).await?;
    let mode = kind.caps().batch;
    let (body, starts) = if mode == Batch::None {
        dml::checked_block(kind, stmts)
    } else {
        (stmts.join(";\n"), Vec::new())
    };
    let mut counts = Counts::default();
    let error = match s.execute(&body, &mut counts).await {
        Err(e) if e.connection_lost => return Err(ApiError::from(e)),
        r => r.err(),
    };
    let done = counts.0.len();
    // 语句块里的行数已经在服务器上检查过。
    if mode == Batch::None {
        if error.is_none() {
            return Ok(true);
        }
    } else if let Some(n) = counts.0.iter().position(|&c| c != 1) {
        return Err(row_changed(base + n + 1, counts.0[n]));
    } else if error.is_none() && done == stmts.len() {
        return Ok(true);
    }
    // 发送多条语句时按已经回报的结果数确定是哪一条，一条都没有回报时可能是整个请求没有发出去；
    // 语句块按出错的位置确定。
    let at = if mode == Batch::None {
        let position = error.as_ref().and_then(|e| e.position);
        position.and_then(|p| starts.iter().rposition(|&s| s <= p))
    } else {
        (done > 0 && done < stmts.len()).then_some(done)
    };
    let failed = |e: &DbError| edit_failed(at.map(|n| base + n + 1), e);
    // 死锁、SQL Server 的转换错误等会撤销整个事务，不能在自动提交模式下接着执行。
    let gone = s.in_transaction() == Some(false);
    if let Some(e) = &error
        && (gone || (mode == Batch::Sequential && at.is_some()))
    {
        return Err(failed(e));
    }
    if let Err(undo) = exec(s, &dml::rollback_to(kind, SAVEPOINT)).await {
        return Err(match &error {
            Some(e) if !undo.connection_lost => failed(e),
            _ => undo.into(),
        });
    }
    // 结果不会错，只会变慢，不记下来就看不出原因。
    warn!(
        error = error.as_ref().map(|e| e.message.as_str()),
        statements = stmts.len(),
        results = done,
        "合并提交失败，改为逐条执行"
    );
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_are_not_merged() {
        let update = Change::Update {
            key: vec![],
            set: vec![],
        };
        let delete = Change::Delete { key: vec![] };
        let insert = Change::Insert { values: vec![] };
        let count = |list: &[&Change]| {
            let list: Vec<Change> = list.iter().map(|c| (*c).clone()).collect();
            mergeable(&list)
        };
        assert_eq!(count(&[&update, &update]), 2);
        assert_eq!(count(&[&delete, &delete, &delete]), 3);
        assert_eq!(count(&[&insert, &update, &delete, &insert]), 2);
        assert_eq!(count(&[&delete]), 0);
        assert_eq!(count(&[&update, &insert]), 0);
        assert_eq!(count(&[&insert, &insert]), 0);
    }

    #[test]
    fn limits() {
        let list = vec!["x".to_string(); 1200];
        for (kind, n) in [
            (DbKind::Mysql, 500),
            (DbKind::Postgres, 500),
            (DbKind::Mssql, 200),
            (DbKind::Oracle, 200),
            (DbKind::Dameng, 200),
            (DbKind::Sqlite, 1),
        ] {
            assert_eq!(end(kind, &list, 0), n, "{kind:?}");
            assert_eq!(end(kind, &list, 1199), 1200, "{kind:?}");
        }
        // 太大的语句单独执行。
        let big = vec!["x".repeat(BATCH_BYTES / 2); 3];
        assert_eq!(end(DbKind::Mysql, &big, 0), 2);
        assert_eq!(end(DbKind::Oracle, &big, 0), 1);
        let mixed = ["x".to_string(), "x".into(), "x".repeat(5000)];
        assert_eq!(end(DbKind::Oracle, &mixed, 0), 2);
        assert_eq!(end(DbKind::Mssql, &mixed, 0), 3);
    }
}
