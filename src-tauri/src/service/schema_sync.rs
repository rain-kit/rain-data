//! 结构同步：读取源和目标的结构并比较，按选中的差异生成部署脚本，在目标上逐条执行。
//! 源可以是连接上的数据库（模式），也可以是保存的结构快照文件。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tracing::info;

use super::data_transfer::Endpoint;
use super::pool::DbPool;
use super::sqlfile::{Discard, snippet};
use super::task::{TaskCtl, Throttle};
use crate::core::db::{DbKind, ObjRef, ObjectKind};
use crate::core::sql::split::split;
use crate::core::sync::diff::{
    self, CompareOptions, ObjectDiff, ObjectSelection, PlanOut, Side, Step,
};
use crate::core::sync::schema::{
    SNAPSHOT_FORMAT, SNAPSHOT_VERSION, SchemaDef, Snapshot, read_schema,
};
use crate::error::{self, ApiError, ApiResult};
use crate::util::write_file_atomic;

struct StoredSchema {
    kind: DbKind,
    options: CompareOptions,
    kinds: Vec<ObjectKind>,
    source: SchemaDef,
    sdb: String,
    sschema: String,
    target: SchemaDef,
    tdb: String,
    tschema: String,
}

/// 保存的结构比较快照，用于在勾选表内细项时实时生成同步脚本；关闭向导时释放。
#[derive(Default)]
pub struct SchemaSyncs {
    map: Mutex<HashMap<String, Arc<StoredSchema>>>,
}

impl SchemaSyncs {
    fn put(&self, id: String, data: StoredSchema) {
        self.map.lock().unwrap().insert(id, Arc::new(data));
    }

    fn get(&self, id: &str) -> ApiResult<Arc<StoredSchema>> {
        self.map
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| error::DATA_SYNC_EXPIRED.err())
    }

    pub fn close(&self, id: &str) {
        let gone = self.map.lock().unwrap().remove(id);
        drop(gone);
    }
}

/// 比较的源：连接上的数据库（模式），conn_id 为空时是快照文件。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SourceSpec {
    pub conn_id: String,
    pub database: String,
    pub schema: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompareReq {
    pub source: SourceSpec,
    pub target: Endpoint,
    #[serde(default)]
    pub options: CompareOptions,
    pub kinds: Vec<ObjectKind>,
}

/// 读取结构的进度。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadProgress {
    /// source 或 target。
    pub side: &'static str,
    pub done: usize,
    pub total: usize,
    pub object: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompareResult {
    pub id: String,
    pub kind: DbKind,
    pub diffs: Vec<ObjectDiff>,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

fn kind_mismatch() -> ApiError {
    error::SYNC_KIND_MISMATCH.err()
}

/// 读取一侧的结构。wanted 决定读哪些类型的对象；PostgreSQL 先把模式放到 search_path 最前面，
/// 这样定义里引用本模式的名称不带模式名，两侧可以直接比较。
/// failed 由同时读取的两侧共用：一侧出错后，另一侧不再读后面的内容。
#[allow(clippy::too_many_arguments)]
async fn read_side(
    pool: &DbPool,
    ctl: &TaskCtl,
    failed: &AtomicBool,
    kind: DbKind,
    end: &Endpoint,
    wanted: &(dyn Fn(ObjectKind) -> bool + Sync),
    side: &'static str,
    channel: &Channel<ReadProgress>,
) -> ApiResult<(SchemaDef, String)> {
    let mut s = pool
        .temp_session(&end.conn_id, &end.database)
        .await
        .inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
    let guard = ctl.add_canceller(s.canceller());
    let r: ApiResult<(SchemaDef, String)> = async {
        if kind == DbKind::Postgres && !end.schema.is_empty() {
            let sql = format!(
                "SET search_path TO {}, public",
                kind.quote_ident(&end.schema)
            );
            s.execute(&sql, &mut Discard).await?;
        }
        let version = s.server_version().await.unwrap_or_default();
        let list: Vec<ObjRef> = s
            .objects(&end.database, &end.schema)
            .await?
            .into_iter()
            .filter(|o| wanted(o.kind))
            .map(|o| ObjRef {
                kind: o.kind,
                name: o.name,
                table: o.table,
                args: o.args,
            })
            .collect();
        if list.is_empty() {
            return Ok((SchemaDef::default(), version));
        }
        let mut throttle = Throttle::default();
        let mut progress = |done: usize, total: usize, object: &str| {
            if done == 0 || done == total || throttle.ready() {
                let _ = channel.send(ReadProgress {
                    side,
                    done,
                    total,
                    object: object.to_string(),
                });
            }
        };
        let def = read_schema(
            &mut *s,
            &end.database,
            &end.schema,
            &list,
            &|| ctl.stopped() || failed.load(Ordering::Relaxed),
            &mut progress,
        )
        .await?;
        Ok((def, version))
    }
    .await;
    if r.is_err() {
        failed.store(true, Ordering::Relaxed);
    }
    drop(guard);
    s.close().await;
    r
}

pub async fn compare(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &CompareReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<CompareResult> {
    compare_inner(None, String::new(), pool, ctl, req, channel).await
}

pub async fn compare_stored(
    store: &SchemaSyncs,
    id: &str,
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &CompareReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<CompareResult> {
    compare_inner(Some(store), id.to_string(), pool, ctl, req, channel).await
}

async fn compare_inner(
    store: Option<&SchemaSyncs>,
    id: String,
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &CompareReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<CompareResult> {
    let started = Instant::now();
    let kind = pool.conn(&req.target.conn_id)?.kind;
    let kinds = &req.kinds;
    let has = |k: ObjectKind| kinds.contains(&k);
    let tables = has(ObjectKind::Table);

    // 目标还要读：SQLite 重建表时要恢复的触发器，PostgreSQL 修改表时要重建的依赖视图。
    let target_wanted = |k: ObjectKind| {
        has(k)
            || (tables && kind == DbKind::Sqlite && k == ObjectKind::Trigger)
            || (kind == DbKind::Postgres
                && (tables || has(ObjectKind::View) || has(ObjectKind::MaterializedView))
                && matches!(k, ObjectKind::View | ObjectKind::MaterializedView))
    };
    let failed = AtomicBool::new(false);
    let read_target = read_side(
        pool,
        ctl,
        &failed,
        kind,
        &req.target,
        &target_wanted,
        "target",
        &channel,
    );
    let (source, sdb, sschema, target) = if req.source.conn_id.is_empty() {
        let snap = load_snapshot(Path::new(&req.source.snapshot))?;
        if snap.kind != kind {
            return Err(kind_mismatch());
        }
        let (target, _) = read_target.await?;
        (snap.def, snap.database, snap.schema, target)
    } else {
        if pool.conn(&req.source.conn_id)?.kind != kind {
            return Err(kind_mismatch());
        }
        let end = Endpoint {
            conn_id: req.source.conn_id.clone(),
            database: req.source.database.clone(),
            schema: req.source.schema.clone(),
        };
        // 两侧各用一个会话，同时读取。
        let (source, target) = tokio::join!(
            read_side(pool, ctl, &failed, kind, &end, &has, "source", &channel),
            read_target
        );
        (source?.0, end.database, end.schema, target?.0)
    };
    let cancelled = ctl.stopped();
    let diffs = if cancelled {
        Vec::new()
    } else {
        let s = Side {
            def: &source,
            database: &sdb,
            schema: &sschema,
        };
        let t = Side {
            def: &target,
            database: &req.target.database,
            schema: &req.target.schema,
        };
        let out = diff::compare(kind, &s, &t, &req.options, kinds);
        if let Some(st) = store.filter(|_| !id.is_empty()) {
            st.put(
                id.clone(),
                StoredSchema {
                    kind,
                    options: req.options,
                    kinds: req.kinds.clone(),
                    source,
                    sdb,
                    sschema,
                    target,
                    tdb: req.target.database.clone(),
                    tschema: req.target.schema.clone(),
                },
            );
        }
        out
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(objects = diffs.len(), elapsed_ms, cancelled, "结构比较结束");
    Ok(CompareResult {
        id,
        kind,
        diffs,
        elapsed_ms,
        cancelled,
    })
}

/// 按勾选的对象和表内细项生成同步计划与脚本。
pub fn plan(store: &SchemaSyncs, id: &str, selections: &[ObjectSelection]) -> ApiResult<PlanOut> {
    let st = store.get(id)?;
    let s = Side {
        def: &st.source,
        database: &st.sdb,
        schema: &st.sschema,
    };
    let t = Side {
        def: &st.target,
        database: &st.tdb,
        schema: &st.tschema,
    };
    Ok(diff::plan(
        st.kind,
        &s,
        &t,
        &st.options,
        &st.kinds,
        selections,
    ))
}

/// 把选中对象的部署语句拼成脚本。
pub fn script(pool: &DbPool, target: &Endpoint, steps: &[Step]) -> ApiResult<String> {
    let kind = pool.conn(&target.conn_id)?.kind;
    Ok(diff::script(kind, &target.database, &target.schema, steps))
}

// ---------------- 结构快照 ---------------- //

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotReq {
    #[serde(flatten)]
    pub source: Endpoint,
    pub path: String,
}

/// 快照文件的概况，不含结构本身。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub path: String,
    pub kind: DbKind,
    pub database: String,
    pub schema: String,
    pub server_version: String,
    pub created_at: i64,
    pub tables: usize,
    pub objects: usize,
}

impl SnapshotInfo {
    fn of(path: &str, s: &Snapshot) -> Self {
        SnapshotInfo {
            path: path.to_string(),
            kind: s.kind,
            database: s.database.clone(),
            schema: s.schema.clone(),
            server_version: s.server_version.clone(),
            created_at: s.created_at,
            tables: s.def.tables.len(),
            objects: s.def.objects.len(),
        }
    }
}

fn load_snapshot(path: &Path) -> ApiResult<Snapshot> {
    let text = std::fs::read_to_string(path).map_err(|e| error::FILE_IO.cause(e))?;
    let snap: Snapshot =
        serde_json::from_str(&text).map_err(|e| error::SNAPSHOT_INVALID.cause(e))?;
    if snap.format != SNAPSHOT_FORMAT || snap.version > SNAPSHOT_VERSION {
        return Err(error::SNAPSHOT_INVALID.err());
    }
    Ok(snap)
}

pub fn snapshot_info(path: &str) -> ApiResult<SnapshotInfo> {
    Ok(SnapshotInfo::of(path, &load_snapshot(Path::new(path))?))
}

/// 读取全部对象的结构，保存为快照文件。
pub async fn snapshot_save(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &SnapshotReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<Option<SnapshotInfo>> {
    let kind = pool.conn(&req.source.conn_id)?.kind;
    let (def, server_version) = read_side(
        pool,
        ctl,
        &AtomicBool::new(false),
        kind,
        &req.source,
        &|_| true,
        "source",
        &channel,
    )
    .await?;
    if ctl.stopped() {
        return Ok(None);
    }
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let snap = Snapshot {
        format: SNAPSHOT_FORMAT.to_string(),
        version: SNAPSHOT_VERSION,
        kind,
        database: req.source.database.clone(),
        schema: req.source.schema.clone(),
        server_version,
        created_at,
        def,
    };
    let json = serde_json::to_vec_pretty(&snap).map_err(|e| error::FILE_IO.cause(e))?;
    write_file_atomic(Path::new(&req.path), &json).map_err(|e| error::FILE_IO.cause(e))?;
    info!(path = %req.path, tables = snap.def.tables.len(), objects = snap.def.objects.len(), "结构快照已保存");
    Ok(Some(SnapshotInfo::of(&req.path, &snap)))
}

// ---------------- 执行部署脚本 ---------------- //

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReq {
    #[serde(flatten)]
    pub target: Endpoint,
    pub script: String,
    #[serde(default)]
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RunEvent {
    #[serde(rename_all = "camelCase")]
    Plan { total: usize },
    #[serde(rename_all = "camelCase")]
    Stmt {
        index: usize,
        /// 语句开始的行号，从 1 开始。
        line: u64,
        sql: String,
        error: Option<ApiError>,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub statements: usize,
    pub errors: usize,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

/// 在目标的临时会话上逐条执行脚本，每条语句的结果经 channel 推送。
pub async fn run(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &RunReq,
    channel: Channel<RunEvent>,
) -> ApiResult<RunResult> {
    let started = Instant::now();
    let conn = pool.conn(&req.target.conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let script = &req.script;
    let stmts = split(script, conn.kind);
    let _ = channel.send(RunEvent::Plan { total: stmts.len() });
    let mut s = pool
        .temp_session(&req.target.conn_id, &req.target.database)
        .await?;
    ctl.set_canceller(s.canceller());
    let (mut done, mut errors, mut line, mut cursor) = (0, 0, 1u64, 0);
    for (index, st) in stmts.iter().enumerate() {
        if ctl.stopped() {
            break;
        }
        line += script[cursor..st.start]
            .bytes()
            .filter(|&b| b == b'\n')
            .count() as u64;
        cursor = st.start;
        let sql = st.text(script);
        let t = Instant::now();
        let r = s.execute(sql, &mut Discard).await;
        done += 1;
        let lost = r.as_ref().err().is_some_and(|e| e.connection_lost);
        let error = r.err().map(|e| ApiError {
            position: None,
            ..ApiError::from(e)
        });
        let failed = error.is_some();
        let _ = channel.send(RunEvent::Stmt {
            index,
            line,
            sql: snippet(sql),
            error,
            elapsed_ms: t.elapsed().as_millis() as u64,
        });
        if failed {
            errors += 1;
            if lost || !req.continue_on_error || ctl.stopped() {
                break;
            }
        }
    }
    s.close().await;
    let cancelled = ctl.stopped();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, statements = done, errors, elapsed_ms, cancelled, "结构同步脚本执行结束");
    Ok(RunResult {
        statements: done,
        errors,
        elapsed_ms,
        cancelled,
    })
}
