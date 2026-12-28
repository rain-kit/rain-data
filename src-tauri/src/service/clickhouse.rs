//! ClickHouse 特有的功能：变更进度、分区和磁盘占用、集群拓扑，以及由服务器转换格式的导入。

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::io::AsyncReadExt;
use tracing::info;

use super::pool::DbPool;
use super::task::Tasks;
use crate::core::db::{ByteStream, DbKind, Grid, ServerFormat, query_grid};
use crate::core::sql::clickhouse::lit;
use crate::error::{self, ApiResult};

/// 每次从文件读取这么多字节。
const READ_BYTES: usize = 256 << 10;
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// 一处变更（ALTER TABLE ... UPDATE / DELETE）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mutation {
    pub database: String,
    pub table: String,
    pub id: String,
    pub command: String,
    pub created: String,
    /// 还有多少个数据片段没有改完。
    pub parts_to_do: u64,
    pub done: bool,
    /// 上一次失败的原因，服务器会一直重试。
    pub error: String,
}

async fn grid(pool: &DbPool, conn_id: &str, sql: String) -> ApiResult<Grid> {
    if !pool.conn(conn_id)?.kind.caps().mutations {
        return Err(error::OBJECT_UNSUPPORTED.err());
    }
    pool.with_meta(conn_id, "", move |s| {
        let sql = sql.clone();
        Box::pin(async move { query_grid(s, &sql).await })
    })
    .await
}

/// 没有完成的变更和最近完成的变更，没有完成的排在前面。table 不为空时只看这张表。
pub async fn mutations(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    table: &str,
) -> ApiResult<Vec<Mutation>> {
    let filter = if table.is_empty() {
        String::new()
    } else {
        format!(
            " WHERE database = {} AND table = {}",
            lit(database),
            lit(table)
        )
    };
    let sql = format!(
        "SELECT database, table, mutation_id, command, toString(create_time), parts_to_do, is_done, latest_fail_reason \
         FROM system.mutations{filter} ORDER BY is_done, create_time DESC LIMIT 500"
    );
    let g = grid(pool, conn_id, sql).await?;
    Ok(g.rows
        .into_iter()
        .map(|r| {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            let mut next = || it.next().unwrap_or_default();
            Mutation {
                database: next(),
                table: next(),
                id: next(),
                command: next(),
                created: next(),
                parts_to_do: next().parse().unwrap_or(0),
                done: next() == "1",
                error: next(),
            }
        })
        .collect())
}

/// 取消一处变更：已经改完的数据片段不会恢复。
pub async fn kill_mutation(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    table: &str,
    id: &str,
) -> ApiResult<()> {
    if pool.conn(conn_id)?.read_only {
        return Err(error::READ_ONLY.err());
    }
    let sql = format!(
        "KILL MUTATION WHERE database = {} AND table = {} AND mutation_id = {}",
        lit(database),
        lit(table),
        lit(id)
    );
    grid(pool, conn_id, sql).await?;
    info!(table, id, "变更已取消");
    Ok(())
}

/// 分区和磁盘的占用。
#[derive(Debug, Clone, Serialize)]
pub struct Storage {
    pub disks: Grid,
    pub partitions: Grid,
}

pub async fn storage(pool: &DbPool, conn_id: &str) -> ApiResult<Storage> {
    let disks = "SELECT name, type, path, formatReadableSize(free_space) AS free, \
         formatReadableSize(total_space) AS total, \
         concat(toString(round(100 * (1 - free_space / nullIf(total_space, 0)), 1)), '%') AS used \
         FROM system.disks ORDER BY name";
    let partitions = "SELECT concat(database, '.', table) AS table, partition, count() AS parts, sum(rows) AS rows, \
         formatReadableSize(sum(bytes_on_disk)) AS size, \
         formatReadableSize(sum(data_uncompressed_bytes)) AS uncompressed, \
         round(sum(data_uncompressed_bytes) / nullIf(sum(data_compressed_bytes), 0), 2) AS ratio, \
         any(disk_name) AS disk, toString(max(modification_time)) AS modified \
         FROM system.parts WHERE active GROUP BY database, table, partition \
         ORDER BY sum(bytes_on_disk) DESC LIMIT 5000";
    Ok(Storage {
        disks: grid(pool, conn_id, disks.into()).await?,
        partitions: grid(pool, conn_id, partitions.into()).await?,
    })
}

/// 一个副本。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterNode {
    pub cluster: String,
    pub shard: u32,
    pub weight: u32,
    pub replica: u32,
    pub host: String,
    pub address: String,
    pub port: u16,
    /// 就是当前连接的服务器。
    pub local: bool,
    /// 这台服务器最近连接它失败的次数。
    pub errors: u64,
    /// 失败次数清零还要多少秒。
    pub recovery: u64,
    /// 只有 Replicated 数据库的集群知道副本是否在线。
    pub active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cluster {
    pub nodes: Vec<ClusterNode>,
    /// 当前服务器上各复制表的状态。
    pub replicas: Grid,
}

/// 各版本的列不一样，按列名取。
fn cluster_nodes(g: &Grid) -> Vec<ClusterNode> {
    let at = |name: &str| g.columns.iter().position(|c| c == name);
    let cols = [
        "cluster",
        "shard_num",
        "shard_weight",
        "replica_num",
        "host_name",
        "host_address",
        "port",
        "is_local",
        "errors_count",
        "estimated_recovery_time",
        "is_active",
    ]
    .map(at);
    g.rows
        .iter()
        .map(|r| {
            let raw = |i: usize| cols[i].and_then(|c| r.get(c)?.as_deref());
            let text = |i: usize| raw(i).unwrap_or_default().to_string();
            let num = |i: usize| raw(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            ClusterNode {
                cluster: text(0),
                shard: num(1) as u32,
                weight: num(2) as u32,
                replica: num(3) as u32,
                host: text(4),
                address: text(5),
                port: num(6) as u16,
                local: num(7) == 1,
                errors: num(8),
                recovery: num(9),
                active: raw(10).map(|v| v == "1"),
            }
        })
        .collect()
}

pub async fn cluster(pool: &DbPool, conn_id: &str) -> ApiResult<Cluster> {
    let nodes = "SELECT * FROM system.clusters ORDER BY cluster, shard_num, replica_num";
    let replicas = "SELECT concat(database, '.', table) AS table, replica_name, is_leader, is_readonly, \
         queue_size, absolute_delay, active_replicas, total_replicas, zookeeper_path \
         FROM system.replicas ORDER BY database, table";
    let g = grid(pool, conn_id, nodes.into()).await?;
    Ok(Cluster {
        nodes: cluster_nodes(&g),
        replicas: grid(pool, conn_id, replicas.into()).await?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileFormat {
    Csv,
    Tsv,
    Json,
    Parquet,
}

/// 服务器格式的选项，导入和导出共用。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatOptions {
    pub format: FileFormat,
    /// CSV、TSV 的第一行是列名。
    #[serde(default)]
    pub header: bool,
    #[serde(default)]
    pub delimiter: String,
    /// 导出 JSON 时写成一个数组，否则每行一个对象。导入时两种都认识。
    #[serde(default)]
    pub array: bool,
}

impl FormatOptions {
    pub fn server(&self) -> ServerFormat {
        let names = if self.header { "WithNames" } else { "" };
        let mut settings = Vec::new();
        let name = match self.format {
            FileFormat::Csv => {
                if !self.delimiter.is_empty() {
                    settings.push(("format_csv_delimiter".into(), self.delimiter.clone()));
                }
                format!("CSV{names}")
            }
            FileFormat::Tsv => format!("TabSeparated{names}"),
            FileFormat::Json => {
                if self.array {
                    settings.push(("output_format_json_array_of_rows".into(), "1".into()));
                }
                "JSONEachRow".into()
            }
            FileFormat::Parquet => "Parquet".into(),
        };
        ServerFormat { name, settings }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReq {
    pub conn_id: String,
    pub database: String,
    pub table: String,
    pub path: String,
    #[serde(flatten)]
    pub options: FormatOptions,
    /// 文本文件的编码，为空时是 UTF-8。
    #[serde(default)]
    pub encoding: String,
    /// 忽略表里没有的列，否则报错。
    #[serde(default)]
    pub skip_unknown: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ImportProgress {
    pub bytes: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub rows: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

/// 边读文件边交出内容，decoder 不为空时转换成 UTF-8。读取的字节数记在 sent 里。
/// 停止时以错误结束：正常结束会让服务器以为内容已经完整。
fn file_stream(
    file: tokio::fs::File,
    decoder: Option<encoding_rs::Decoder>,
    sent: Arc<AtomicU64>,
    stopped: impl Fn() -> bool + Send + 'static,
) -> ByteStream {
    let state = (file, decoder, sent, stopped, false);
    Box::pin(futures_util::stream::try_unfold(
        state,
        |(mut file, mut decoder, sent, stopped, end)| async move {
            if end {
                return Ok(None);
            }
            if stopped() {
                return Err(io::Error::other("cancelled"));
            }
            let mut buf = vec![0; READ_BYTES];
            let n = file.read(&mut buf).await?;
            buf.truncate(n);
            sent.fetch_add(n as u64, Ordering::Relaxed);
            let last = n == 0;
            if let Some(d) = &mut decoder {
                let need = d.max_utf8_buffer_length(n).unwrap_or(n * 3 + 16);
                let mut text = String::with_capacity(need);
                let (_, _, bad) = d.decode_to_string(&buf, &mut text, last);
                if bad {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid character in the selected encoding",
                    ));
                }
                buf = text.into_bytes();
            } else if last {
                return Ok(None);
            }
            Ok(Some((buf, (file, decoder, sent, stopped, last))))
        },
    ))
}

/// 把文件内容按格式写进表，由服务器解析。写入按块生效，中途出错或停止时前面的块可能已经写入。
pub async fn import(
    pool: &DbPool,
    tasks: &Tasks,
    task: &str,
    req: &ImportReq,
    progress: Channel<ImportProgress>,
) -> ApiResult<ImportResult> {
    let conn = pool.conn(&req.conn_id)?;
    if !conn.kind.caps().server_formats {
        return Err(error::OBJECT_UNSUPPORTED.err());
    }
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let encoding = Encoding::for_label(req.encoding.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let text = req.options.format != FileFormat::Parquet;
    let decoder = (text && encoding != encoding_rs::UTF_8).then(|| encoding.new_decoder());
    let path = PathBuf::from(&req.path);
    let open = async {
        let file = tokio::fs::File::open(&path).await?;
        let total = file.metadata().await?.len();
        io::Result::Ok((file, total))
    };
    let (file, total) = open.await.map_err(|e| {
        error::FILE_IO.msg(
            msg!(
                "err.edit.fileRead",
                "读取文件 {path} 失败",
                path = &req.path
            )
            .with_cause(e),
        )
    })?;
    let guard = tasks.start(task)?;
    let started = Instant::now();
    let mut s = pool.temp_session(&req.conn_id, &req.database).await?;
    guard.ctl.set_canceller(s.canceller());

    let sent = Arc::new(AtomicU64::new(0));
    let ctl = guard.ctl.clone();
    let body = file_stream(file, decoder, sent.clone(), move || ctl.stopped());
    let mut format = req.options.server();
    let skip = if req.skip_unknown { "1" } else { "0" };
    for (k, v) in [
        ("input_format_skip_unknown_fields", skip),
        // 认识 `2026-01-02T03:04:05Z` 这类写法。
        ("date_time_input_format", "best_effort"),
    ] {
        format.settings.push((k.into(), v.into()));
    }
    let sql = format!(
        "INSERT INTO {} FORMAT {}",
        DbKind::Clickhouse.qualified(&req.database, "", &req.table),
        format.name
    );
    let r = {
        let work = s.import_as(&sql, &format, body);
        tokio::pin!(work);
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        loop {
            tokio::select! {
                r = &mut work => break r,
                _ = tick.tick() => {
                    let bytes = sent.load(Ordering::Relaxed);
                    let _ = progress.send(ImportProgress { bytes, total });
                }
            }
        }
    };
    s.close().await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let cancelled = r.is_err() && guard.ctl.stopped();
    let rows = if cancelled { 0 } else { r? };
    info!(table = %req.table, rows, elapsed_ms, cancelled, format = %format.name, "导入结束");
    Ok(ImportResult {
        rows,
        elapsed_ms,
        cancelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let f = |v: serde_json::Value| serde_json::from_value::<FormatOptions>(v).unwrap().server();
        let csv = f(serde_json::json!({ "format": "csv", "header": true, "delimiter": ";" }));
        assert_eq!(csv.name, "CSVWithNames");
        assert_eq!(
            csv.settings,
            [("format_csv_delimiter".to_string(), ";".to_string())]
        );
        assert_eq!(
            f(serde_json::json!({ "format": "tsv" })).name,
            "TabSeparated"
        );
        assert_eq!(
            f(serde_json::json!({ "format": "parquet" })).name,
            "Parquet"
        );
    }

    #[test]
    fn nodes_by_column_name() {
        let g = Grid {
            columns: ["host_name", "cluster", "shard_num", "is_local", "is_active"]
                .map(String::from)
                .to_vec(),
            rows: vec![vec![
                Some("h1".into()),
                Some("c".into()),
                Some("2".into()),
                Some("1".into()),
                None,
            ]],
        };
        assert_eq!(
            cluster_nodes(&g),
            [ClusterNode {
                cluster: "c".into(),
                shard: 2,
                host: "h1".into(),
                local: true,
                ..Default::default()
            }]
        );
    }

    #[tokio::test]
    async fn stream_decodes_and_stops() {
        use futures_util::TryStreamExt;
        let dir = std::env::temp_dir().join(format!("rd-ch-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.csv");
        let text = "中文,1\n".repeat(60_000);
        std::fs::write(&path, encoding_rs::GBK.encode(&text).0).unwrap();
        let open = || async { tokio::fs::File::open(&path).await.unwrap() };
        let sent = Arc::new(AtomicU64::new(0));
        let decoder = Some(encoding_rs::GBK.new_decoder());
        let parts: Vec<Vec<u8>> = file_stream(open().await, decoder, sent.clone(), || false)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(parts.concat(), text.as_bytes());
        assert_eq!(sent.load(Ordering::Relaxed), 60_000 * 7);
        let r: Result<Vec<Vec<u8>>, _> = file_stream(open().await, None, sent, || true)
            .try_collect()
            .await;
        assert!(r.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
