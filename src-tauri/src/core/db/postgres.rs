//! PostgreSQL：执行用简单查询协议，拿到服务器格式化好的文本；返回行的语句先 prepare 一次取列类型。

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_util::{StreamExt, pin_mut};
use postgres_native_tls::MakeTlsConnector;
use tokio_postgres::config::SslMode as PgSslMode;
use tokio_postgres::error::ErrorPosition;
use tokio_postgres::{CancelToken, Client, SimpleQueryMessage};

use super::{
    BATCH_ROWS, Canceller, Cell, Collect, Column, ColumnInfo, ColumnSource, ConnectOptions,
    DatabaseInfo, DbError, DbKind, DbObject, DbResult, Grid, LintInfo, MAX_LINT_RELATIONS,
    MAX_RELATIONS, ObjRef, ObjectKind, Relation, ResultSink, Session, SslConfig, SslMode,
    TableStat, ValueKind, Variable, query_grid, query_variables, read_pem, terminate,
};
use crate::core::forward::Forwarder;
use crate::core::net;
use crate::core::schema::{
    Charset, CheckDef, Collation, ColumnDef, DatabaseOptions, DefaultGrant, DefaultInfo,
    DefaultObject, DesignInfo, FK_RULES, ForeignKeyDef, Grant, GrantLevel, IndexDef, IndexPart,
    LevelInfo, RoleGrant, RoutineDef, RoutineParam, TableDef, TypeSize, UserDef, UserInfo,
    UserItem, ViewDef, strip_parens,
};
use crate::core::sql::lint::token::scan;
use crate::core::sql::{classify, user as user_sql};

pub struct PgSession {
    client: Client,
    closed: Arc<AtomicBool>,
    canceller: Arc<PgCanceller>,
}

struct PgCanceller {
    token: CancelToken,
    tls: MakeTlsConnector,
    /// 经转发端口连接时，会话和取消都要用到它。
    _forward: Option<Arc<Forwarder>>,
}

#[async_trait]
impl Canceller for PgCanceller {
    async fn cancel(&self) -> DbResult<()> {
        self.token
            .cancel_query(self.tls.clone())
            .await
            .map_err(convert)
    }
}

/// 服务器返回的错误带上详情和提示，位置换成从 0 开始的字符偏移。
fn convert(e: tokio_postgres::Error) -> DbError {
    if let Some(db) = e.as_db_error() {
        let mut message = format!("{}: {}", db.severity(), db.message());
        if let Some(d) = db.detail() {
            message.push_str(&format!("\nDETAIL: {d}"));
        }
        if let Some(h) = db.hint() {
            message.push_str(&format!("\nHINT: {h}"));
        }
        let position = match db.position() {
            Some(ErrorPosition::Original(p)) => Some((*p as usize).saturating_sub(1)),
            _ => None,
        };
        return DbError {
            message,
            position,
            ..DbError::new("")
        };
    }
    if e.is_closed() {
        return DbError::lost(e.to_string());
    }
    // 连接、认证阶段的错误原文在 source 里。
    let mut message = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        message = format!("{message}: {s}");
        src = s.source();
    }
    DbError::new(message)
}

fn tls(s: &SslConfig) -> DbResult<MakeTlsConnector> {
    Ok(MakeTlsConnector::new(tls_connector(s)?))
}

/// 按 SSL 设置建立 native-tls 连接器：校验方式、CA 证书、客户端证书（PKCS#12 或 PEM 证书加私钥）。
pub(crate) fn tls_connector(s: &SslConfig) -> DbResult<native_tls::TlsConnector> {
    let tls_err = |e: native_tls::Error| DbError::new(e.to_string());
    let mut b = native_tls::TlsConnector::builder();
    b.danger_accept_invalid_certs(!s.mode.verify())
        .danger_accept_invalid_hostnames(s.mode != SslMode::VerifyFull);
    if s.mode != SslMode::Disable {
        if !s.ca_file.is_empty() {
            let ca = native_tls::Certificate::from_pem(&read_pem(&s.ca_file)?).map_err(tls_err)?;
            b.add_root_certificate(ca).disable_built_in_roots(true);
        }
        if !s.cert_file.is_empty() {
            let cert = read_pem(&s.cert_file)?;
            let id = if s.pkcs12() {
                native_tls::Identity::from_pkcs12(&cert, &s.password)
            } else {
                native_tls::Identity::from_pkcs8(&cert, &pkcs8_pem(&read_pem(&s.key_file)?)?)
            };
            b.identity(id.map_err(tls_err)?);
        }
    }
    b.build().map_err(tls_err)
}

/// native-tls 只接受 PKCS#8 私钥：PKCS#1 的 RSA 私钥包一层 PrivateKeyInfo。
fn pkcs8_pem(pem: &[u8]) -> DbResult<Vec<u8>> {
    use base64::Engine;
    let text = String::from_utf8_lossy(pem);
    const RSA_BEGIN: &str = "-----BEGIN RSA PRIVATE KEY-----";
    const RSA_END: &str = "-----END RSA PRIVATE KEY-----";
    if text.contains("-----BEGIN PRIVATE KEY-----") {
        return Ok(pem.to_vec());
    }
    let (Some(start), Some(end)) = (text.find(RSA_BEGIN), text.find(RSA_END)) else {
        return Err(DbError::new(
            "client key must be an unencrypted PKCS#8 or PKCS#1 RSA PEM file \
             (convert with: openssl pkcs8 -topk8 -nocrypt)",
        ));
    };
    let body: String = text[start + RSA_BEGIN.len()..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let b64 = base64::engine::general_purpose::STANDARD;
    let pkcs1 = b64
        .decode(body)
        .map_err(|e| DbError::new(format!("client key: {e}")))?;
    // version 0 + AlgorithmIdentifier { rsaEncryption, NULL } + OCTET STRING(pkcs1)
    let mut info = vec![
        0x02, 0x01, 0x00, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01,
        0x01, 0x05, 0x00, 0x04,
    ];
    der_len(&mut info, pkcs1.len());
    info.extend_from_slice(&pkcs1);
    let mut der = vec![0x30];
    der_len(&mut der, info.len());
    der.extend_from_slice(&info);
    let encoded = b64.encode(der);
    let mut out = String::from("-----BEGIN PRIVATE KEY-----\n");
    for line in encoded.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str("-----END PRIVATE KEY-----\n");
    Ok(out.into_bytes())
}

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
        return;
    }
    let bytes: Vec<u8> = len
        .to_be_bytes()
        .into_iter()
        .skip_while(|b| *b == 0)
        .collect();
    out.push(0x80 | bytes.len() as u8);
    out.extend_from_slice(&bytes);
}

const NUMERIC_TYPES: [&str; 8] = [
    "int2", "int4", "int8", "float4", "float8", "numeric", "oid", "money",
];

impl PgSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host(o.tls_host());
        if !o.tls_host.is_empty()
            && let Ok(ip) = o.host.parse()
        {
            cfg.hostaddr(ip);
        }
        cfg.port(o.port)
            .user(&o.user)
            .password(&o.password)
            .dbname(if o.database.is_empty() {
                "postgres"
            } else {
                &o.database
            })
            .application_name("Rain Data")
            .connect_timeout(o.connect_timeout)
            .ssl_mode(match o.ssl.mode {
                SslMode::Disable => PgSslMode::Disable,
                SslMode::Prefer => PgSslMode::Prefer,
                _ => PgSslMode::Require,
            });
        if o.read_only {
            cfg.options("-c default_transaction_read_only=on");
        }
        let tls = tls(&o.ssl)?;
        // 取消语句时用的也是连上的这个地址。
        let connected = match net::choices(&o.host, o.port).await {
            Some((addrs, wait)) => {
                let attempt = |a: SocketAddr| {
                    let (mut cfg, tls) = (cfg.clone(), tls.clone());
                    async move { cfg.hostaddr(a.ip()).connect(tls).await }
                };
                let fatal = |e: &tokio_postgres::Error| e.as_db_error().is_some();
                net::race(addrs, wait, attempt, fatal).await
            }
            None => None,
        };
        let (client, connection) = match connected {
            Some(r) => r,
            None => cfg.connect(tls.clone()).await,
        }
        .map_err(convert)?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        tokio::spawn(async move {
            let _ = connection.await;
            flag.store(true, Ordering::SeqCst);
        });
        let canceller = Arc::new(PgCanceller {
            token: client.cancel_token(),
            tls,
            _forward: o.forward.clone(),
        });
        Ok(PgSession {
            client,
            closed,
            canceller,
        })
    }

    async fn strings(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> DbResult<Vec<tokio_postgres::Row>> {
        self.client.query(sql, params).await.map_err(convert)
    }

    /// `server_version_num`，如 170002。
    async fn version_num(&self) -> DbResult<i32> {
        Ok(self
            .strings("SELECT current_setting('server_version_num')::int4", &[])
            .await?
            .first()
            .map(|r| r.get(0))
            .unwrap_or(0))
    }

    /// 模式下表和视图的统计信息，指定 table 时只查这一张。
    async fn stats(&self, schema: &str, table: Option<&str>) -> DbResult<Vec<TableStat>> {
        let rows = self
            .strings(
                "SELECT c.relname::text, c.relkind::text, \
                 CASE WHEN c.relkind IN ('r', 'm') AND c.reltuples >= 0 THEN c.reltuples::int8 END, \
                 CASE WHEN c.relkind IN ('r', 'm', 'p') THEN pg_table_size(c.oid) END, \
                 CASE WHEN c.relkind IN ('r', 'm', 'p') THEN pg_indexes_size(c.oid) END, \
                 pg_get_userbyid(c.relowner)::text, \
                 COALESCE(obj_description(c.oid, 'pg_class'), '') \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                 AND ($2::text IS NULL OR c.relname = $2) \
                 ORDER BY c.relname",
                &[&schema, &table],
            )
            .await?;
        let size = |v: Option<i64>| v.and_then(|n| u64::try_from(n).ok());
        Ok(rows
            .iter()
            .map(|r| TableStat {
                name: r.get(0),
                kind: Some(match r.get::<_, String>(1).as_str() {
                    "v" => ObjectKind::View,
                    "m" => ObjectKind::MaterializedView,
                    _ => ObjectKind::Table,
                }),
                rows: size(r.get(2)),
                data_size: size(r.get(3)),
                index_size: size(r.get(4)),
                owner: r.get(5),
                comment: r.get(6),
                ..Default::default()
            })
            .collect())
    }

    /// 结果列来自的表和列：prepare 给出表的 oid 和列号，再查系统表换成名称。查询出错时都当作没有来源。
    async fn sources(&self, cols: &[tokio_postgres::Column]) -> Vec<Option<ColumnSource>> {
        let mut oids: Vec<u32> = cols.iter().filter_map(|c| c.table_oid()).collect();
        oids.sort_unstable();
        oids.dedup();
        if oids.is_empty() {
            return vec![None; cols.len()];
        }
        let rows = self
            .strings(
                "SELECT a.attrelid, a.attnum, n.nspname::text, c.relname::text, a.attname::text \
                 FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE a.attrelid = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped",
                &[&oids],
            )
            .await
            .unwrap_or_default();
        let names: HashMap<(u32, i16), (String, String, String)> = rows
            .iter()
            .map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3), r.get(4))))
            .collect();
        cols.iter()
            .map(|c| {
                let (schema, table, column) = names.get(&(c.table_oid()?, c.column_id()?))?.clone();
                Some(ColumnSource {
                    database: String::new(),
                    schema,
                    table,
                    column,
                })
            })
            .collect()
    }

    /// 模式下的表、视图、序列的 oid 和 relkind。
    async fn relation(&self, schema: &str, name: &str) -> DbResult<Option<(u32, String)>> {
        let rows = self
            .strings(
                "SELECT c.oid, c.relkind::text FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2",
                &[&schema, &name],
            )
            .await?;
        Ok(rows.first().map(|r| (r.get(0), r.get(1))))
    }

    /// 表自己定义的外键（不含继承来的），引用同一模式的表时 ref_schema 为空。
    async fn foreign_keys_of(&self, oid: u32, schema: &str) -> DbResult<Vec<ForeignKeyDef>> {
        Ok(self
            .foreign_keys_in(&[oid], schema)
            .await?
            .remove(&oid)
            .unwrap_or_default())
    }

    /// 几张表的外键，按表的 oid 分组，每张表的按名称排序。
    async fn foreign_keys_in(
        &self,
        oids: &[u32],
        schema: &str,
    ) -> DbResult<HashMap<u32, Vec<ForeignKeyDef>>> {
        let rule = |c: &str| {
            match c {
                "a" => "NO ACTION",
                "r" => "RESTRICT",
                "c" => "CASCADE",
                "n" => "SET NULL",
                "d" => "SET DEFAULT",
                _ => "",
            }
            .to_string()
        };
        let sql = format!(
            "SELECT c.conname::text, {}, {}, c.confupdtype::text, c.confdeltype::text, \
             rn.nspname::text, rc.relname::text, c.conrelid \
             FROM pg_constraint c JOIN pg_class rc ON rc.oid = c.confrelid \
             JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
             WHERE c.conrelid = ANY($1) AND c.contype = 'f' AND c.conislocal \
             ORDER BY c.conrelid, c.conname",
            constraint_columns("conkey", "conrelid"),
            constraint_columns("confkey", "confrelid"),
        );
        let mut out: HashMap<u32, Vec<ForeignKeyDef>> = HashMap::new();
        for r in &self.strings(&sql, &[&oids]).await? {
            let ref_schema: String = r.get(5);
            out.entry(r.get(7)).or_default().push(ForeignKeyDef {
                name: r.get(0),
                columns: r.get(1),
                ref_schema: if ref_schema == schema {
                    String::new()
                } else {
                    ref_schema
                },
                ref_table: r.get(6),
                ref_columns: r.get(2),
                on_update: rule(&r.get::<_, String>(3)),
                on_delete: rule(&r.get::<_, String>(4)),
            });
        }
        Ok(out)
    }

    /// 表的 CREATE TABLE：列、约束、分区、继承，再加上索引和注释。
    async fn table_ddl(&self, oid: u32, qname: &str) -> DbResult<String> {
        let info = self
            .strings(
                "SELECT c.relkind::text, c.relispartition, COALESCE(pg_get_partkeydef(c.oid), ''), \
                 COALESCE(pg_get_expr(c.relpartbound, c.oid), ''), \
                 COALESCE((SELECT string_agg(i.inhparent::regclass::text, ', ' ORDER BY i.inhseqno) \
                           FROM pg_inherits i WHERE i.inhrelid = c.oid), ''), \
                 COALESCE((SELECT quote_ident(s.srvname) FROM pg_foreign_table f \
                           JOIN pg_foreign_server s ON s.oid = f.ftserver WHERE f.ftrelid = c.oid), ''), \
                 COALESCE(obj_description(c.oid, 'pg_class'), '') \
                 FROM pg_class c WHERE c.oid = $1",
                &[&oid],
            )
            .await?;
        let Some(info) = info.first() else {
            return Ok(String::new());
        };
        let relkind: String = info.get(0);
        let partition: bool = info.get(1);
        let partkey: String = info.get(2);
        let bound: String = info.get(3);
        let parents: String = info.get(4);
        let server: String = info.get(5);
        let comment: String = info.get(6);

        let cols = self
            .strings(
                "SELECT quote_ident(a.attname), format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                 COALESCE(pg_get_expr(d.adbin, d.adrelid), ''), a.attidentity::text, \
                 a.attgenerated::text, \
                 COALESCE((SELECT quote_ident(co.collname) FROM pg_collation co \
                           WHERE co.oid = a.attcollation AND a.attcollation <> t.typcollation), ''), \
                 a.attislocal, COALESCE(col_description(a.attrelid, a.attnum), '') \
                 FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[&oid],
            )
            .await?;
        let mut lines = Vec::new();
        let mut comments = Vec::new();
        for r in &cols {
            let name: String = r.get(0);
            let col_comment: String = r.get(8);
            if !col_comment.is_empty() {
                comments.push(format!(
                    "COMMENT ON COLUMN {qname}.{name} IS {};",
                    literal(&col_comment)
                ));
            }
            // 分区和继承来的列由父表定义。
            if partition || !r.get::<_, bool>(7) {
                continue;
            }
            let mut line = format!("  {name} {}", r.get::<_, String>(1));
            let collation: String = r.get(6);
            if !collation.is_empty() {
                line.push_str(&format!(" COLLATE {collation}"));
            }
            let default: String = r.get(3);
            match (
                r.get::<_, String>(4).as_str(),
                r.get::<_, String>(5).as_str(),
            ) {
                ("a", _) => line.push_str(" GENERATED ALWAYS AS IDENTITY"),
                ("d", _) => line.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
                (_, "s") => line.push_str(&format!(" GENERATED ALWAYS AS ({default}) STORED")),
                (_, "v") => line.push_str(&format!(" GENERATED ALWAYS AS ({default}) VIRTUAL")),
                _ if !default.is_empty() => line.push_str(&format!(" DEFAULT {default}")),
                _ => {}
            }
            if r.get::<_, bool>(2) {
                line.push_str(" NOT NULL");
            }
            lines.push(line);
        }
        if !partition {
            let cons = self
                .strings(
                    "SELECT quote_ident(conname), pg_get_constraintdef(oid, true) FROM pg_constraint \
                     WHERE conrelid = $1 AND contype IN ('p', 'u', 'c', 'f', 'x') AND conislocal \
                     ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'c' THEN 2 \
                     WHEN 'x' THEN 3 ELSE 4 END, conname",
                    &[&oid],
                )
                .await?;
            for r in &cons {
                lines.push(format!(
                    "  CONSTRAINT {} {}",
                    r.get::<_, String>(0),
                    r.get::<_, String>(1)
                ));
            }
        }

        let mut sql = if relkind == "f" {
            format!("CREATE FOREIGN TABLE {qname} (\n{}\n)", lines.join(",\n"))
        } else if partition {
            format!("CREATE TABLE {qname} PARTITION OF {parents}\n{bound}")
        } else {
            format!("CREATE TABLE {qname} (\n{}\n)", lines.join(",\n"))
        };
        if !partition && !parents.is_empty() {
            sql.push_str(&format!("\nINHERITS ({parents})"));
        }
        if !partkey.is_empty() {
            sql.push_str(&format!("\nPARTITION BY {partkey}"));
        }
        if !server.is_empty() {
            sql.push_str(&format!("\nSERVER {server}"));
        }
        sql.push(';');
        for idx in self.indexes(oid).await? {
            sql.push_str(&format!("\n{idx}"));
        }
        if !comment.is_empty() {
            sql.push_str(&format!(
                "\nCOMMENT ON TABLE {qname} IS {};",
                literal(&comment)
            ));
        }
        for c in comments {
            sql.push_str(&format!("\n{c}"));
        }
        Ok(sql)
    }

    /// 约束以外的索引（约束自带的索引已经写在 CREATE TABLE 里）。
    async fn indexes(&self, oid: u32) -> DbResult<Vec<String>> {
        let rows = self
            .strings(
                "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i \
                 WHERE i.indrelid = $1 AND NOT EXISTS (SELECT 1 FROM pg_constraint c \
                   WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid \
                   AND c.contype IN ('p', 'u', 'x')) \
                 ORDER BY i.indexrelid::regclass::text",
                &[&oid],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| terminate(&r.get::<_, String>(0)))
            .collect())
    }

    async fn view_ddl(&self, oid: u32, qname: &str, materialized: bool) -> DbResult<String> {
        let rows = self
            .strings(
                "SELECT pg_get_viewdef($1::oid, true), \
                 COALESCE(obj_description($1::oid, 'pg_class'), '')",
                &[&oid],
            )
            .await?;
        let Some(r) = rows.first() else {
            return Ok(String::new());
        };
        let indexes = if materialized {
            self.indexes(oid).await?
        } else {
            Vec::new()
        };
        Ok(view_sql(
            qname,
            &r.get::<_, String>(0),
            &r.get::<_, String>(1),
            materialized,
            &indexes,
        ))
    }

    async fn sequence_ddl(&self, oid: u32, qname: &str) -> DbResult<String> {
        let rows = self
            .strings(
                &format!("SELECT {SEQUENCE_COLUMNS} FROM pg_sequence s WHERE s.seqrelid = $1"),
                &[&oid],
            )
            .await?;
        Ok(rows
            .first()
            .map(|r| sequence_sql(qname, r, 0))
            .unwrap_or_default())
    }
}

/// 视图的 CREATE 语句，物化视图带上它的索引，有注释时加上 COMMENT ON。
fn view_sql(
    qname: &str,
    def: &str,
    comment: &str,
    materialized: bool,
    indexes: &[String],
) -> String {
    let body = def.trim().trim_end_matches(';').trim_end();
    let mut sql = if materialized {
        format!("CREATE MATERIALIZED VIEW {qname} AS\n{body}\nWITH DATA;")
    } else {
        format!("CREATE OR REPLACE VIEW {qname} AS\n{body};")
    };
    for idx in indexes {
        sql.push_str(&format!("\n{idx}"));
    }
    if !comment.is_empty() {
        let what = if materialized {
            "MATERIALIZED VIEW"
        } else {
            "VIEW"
        };
        sql.push_str(&format!(
            "\nCOMMENT ON {what} {qname} IS {};",
            literal(comment)
        ));
    }
    sql
}

/// prepare 的错误出在语句本身。在事务里再执行一次只会得到“当前事务已中止”，看不到真正的原因，所以要直接返回；
/// 连接池（如 PgBouncer）不支持预处理语句、一次有几条语句时照常执行，只是没有列类型。
fn statement_error(e: &tokio_postgres::Error) -> bool {
    e.as_db_error().is_some_and(|d| match d.code().code() {
        "26000" | "42P05" | "0A000" => false,
        "42601" => d.position().is_some(),
        _ => true,
    })
}

/// `COPY ... FROM STDIN` 要在语句之后继续发送数据，直接执行会让连接停在等待数据的状态。
fn is_copy_stdin(sql: &str) -> bool {
    if classify::first_keyword(sql, DbKind::Postgres) != "COPY" {
        return false;
    }
    let s = scan(sql, DbKind::Postgres);
    (1..s.toks.len()).any(|i| s.is(i, "STDIN") && s.is(i - 1, "FROM"))
}

/// 读取序列定义的列，[`sequence_sql`] 按这个顺序取值。
const SEQUENCE_COLUMNS: &str = "s.seqtypid::regtype::text, s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcache, s.seqcycle";

/// 序列的 CREATE SEQUENCE，r 从第 first 列开始是 [`SEQUENCE_COLUMNS`]。
fn sequence_sql(qname: &str, r: &tokio_postgres::Row, first: usize) -> String {
    format!(
        "CREATE SEQUENCE {qname}\n  AS {}\n  START WITH {}\n  INCREMENT BY {}\n  MINVALUE {}\n  \
         MAXVALUE {}\n  CACHE {}\n  {};",
        r.get::<_, String>(first),
        r.get::<_, i64>(first + 1),
        r.get::<_, i64>(first + 2),
        r.get::<_, i64>(first + 3),
        r.get::<_, i64>(first + 4),
        r.get::<_, i64>(first + 5),
        if r.get::<_, bool>(first + 6) {
            "CYCLE"
        } else {
            "NO CYCLE"
        }
    )
}

/// 函数或存储过程的定义，有注释时加上 COMMENT ON。
fn routine_sql(kind: ObjectKind, qname: &str, args: &str, def: &str, comment: &str) -> String {
    let mut sql = terminate(def);
    if !comment.is_empty() {
        let what = if kind == ObjectKind::Procedure {
            "PROCEDURE"
        } else {
            "FUNCTION"
        };
        sql.push_str(&format!(
            "\nCOMMENT ON {what} {qname}({args}) IS {};",
            literal(comment)
        ));
    }
    sql
}

/// SQL 字符串字面量，单引号重复一次。
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// pg_constraint 里列号数组对应的列名，按约束里的顺序。
fn constraint_columns(field: &str, rel: &str) -> String {
    format!(
        "ARRAY(SELECT a.attname::text FROM unnest(c.{field}) WITH ORDINALITY k(n, o) \
         JOIN pg_attribute a ON a.attrelid = c.{rel} AND a.attnum = k.n ORDER BY k.o)"
    )
}

#[async_trait]
impl Session for PgSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.client.is_closed()
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        // 简单查询协议拿不到列类型。批量请求可能在查询后附带保存点语句，prepare 会使事务进入失败状态。
        let mut types: Vec<(String, bool)> = Vec::new();
        let mut sources: Vec<Option<ColumnSource>> = Vec::new();
        if sink.wants_column_types() && classify::returns_rows(sql, DbKind::Postgres) {
            match self.client.prepare(sql).await {
                Ok(stmt) => {
                    types = stmt
                        .columns()
                        .iter()
                        .map(|c| {
                            let name = c.type_().name().to_string();
                            let numeric = NUMERIC_TYPES.contains(&name.as_str());
                            (name, numeric)
                        })
                        .collect();
                    if sink.wants_source() {
                        sources = self.sources(stmt.columns()).await;
                    }
                }
                Err(e) if statement_error(&e) => return Err(convert(e)),
                Err(_) => {}
            }
        }
        if is_copy_stdin(sql) {
            return Err(DbError::new(
                "COPY ... FROM STDIN is not supported here; use INSERT statements (pg_dump --inserts) or import the data from a file",
            ));
        }
        let stream = self.client.simple_query_raw(sql).await.map_err(convert)?;
        pin_mut!(stream);
        let mut batch: Vec<Vec<Cell>> = Vec::new();
        let mut in_set = false;
        while let Some(msg) = stream.next().await {
            match msg.map_err(convert)? {
                SimpleQueryMessage::RowDescription(cols) => {
                    let columns = cols
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let (type_name, numeric) = types.get(i).cloned().unwrap_or_default();
                            Column {
                                name: c.name().to_string(),
                                type_name,
                                numeric,
                                source: sources.get(i).cloned().flatten(),
                            }
                        })
                        .collect();
                    sink.columns(columns).await;
                    in_set = true;
                }
                SimpleQueryMessage::Row(row) => {
                    batch.push(
                        (0..row.len())
                            .map(|i| match row.get(i) {
                                Some(s) => Cell::Text(s.to_string()),
                                None => Cell::Null,
                            })
                            .collect(),
                    );
                    if batch.len() >= BATCH_ROWS && !sink.rows(std::mem::take(&mut batch)).await {
                        // 丢掉剩下的数据：连接任务会读完并丢弃，之后连接照常可用。
                        sink.done(None).await;
                        return Ok(());
                    }
                }
                SimpleQueryMessage::CommandComplete(n) => {
                    if in_set {
                        if !batch.is_empty() {
                            sink.rows(std::mem::take(&mut batch)).await;
                        }
                        sink.done(None).await;
                        in_set = false;
                    } else {
                        sink.done(Some(n)).await;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn use_database(&mut self, _database: &str) -> DbResult<()> {
        Err(DbError::new("PostgreSQL 需要重新连接才能切换数据库"))
    }

    async fn current_database(&mut self) -> DbResult<String> {
        let rows = self.strings("SELECT current_database()::text", &[]).await?;
        Ok(rows.first().map(|r| r.get(0)).unwrap_or_default())
    }

    async fn server_version(&mut self) -> DbResult<String> {
        let rows = self.strings("SHOW server_version", &[]).await?;
        Ok(rows.first().map(|r| r.get(0)).unwrap_or_default())
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        let rows = self
            .strings(
                "SELECT datname::text FROM pg_database WHERE NOT datistemplate AND datallowconn \
                 ORDER BY datname",
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        let rows = self
            .strings(
                "SELECT nspname::text FROM pg_namespace WHERE nspname !~ '^pg_' \
                 AND nspname <> 'information_schema' ORDER BY nspname",
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    async fn objects(&mut self, _database: &str, schema: &str) -> DbResult<Vec<DbObject>> {
        let mut out = Vec::new();
        // 标识列自动建的序列（依赖类型 i）不单独显示。
        let rels = self
            .strings(
                "SELECT c.relname::text, c.relkind::text, \
                 COALESCE(obj_description(c.oid, 'pg_class'), '') \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
                 AND NOT (c.relkind = 'S' AND EXISTS (SELECT 1 FROM pg_depend d \
                   WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'i')) \
                 ORDER BY c.relname",
                &[&schema],
            )
            .await?;
        for r in &rels {
            let kind = match r.get::<_, String>(1).as_str() {
                "v" => ObjectKind::View,
                "m" => ObjectKind::MaterializedView,
                "S" => ObjectKind::Sequence,
                _ => ObjectKind::Table,
            };
            out.push(DbObject::new(r.get(0), kind, r.get(2)));
        }
        // 扩展自带的函数（依赖类型 e）不显示；聚合函数没有可以查看的定义，也不显示。
        let routines = self
            .strings(
                "SELECT p.proname::text, p.prokind::text, \
                 COALESCE(obj_description(p.oid, 'pg_proc'), ''), \
                 pg_get_function_identity_arguments(p.oid) \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1 AND p.prokind IN ('f', 'p', 'w') \
                 AND NOT EXISTS (SELECT 1 FROM pg_depend d \
                   WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
                 ORDER BY p.proname, 4",
                &[&schema],
            )
            .await?;
        for r in &routines {
            let kind = if r.get::<_, String>(1) == "p" {
                ObjectKind::Procedure
            } else {
                ObjectKind::Function
            };
            let mut o = DbObject::new(r.get(0), kind, r.get(2));
            o.args = r.get(3);
            out.push(o);
        }
        let triggers = self
            .strings(
                "SELECT t.tgname::text, c.relname::text, \
                 COALESCE(obj_description(t.oid, 'pg_trigger'), '') \
                 FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND NOT t.tgisinternal ORDER BY t.tgname, c.relname",
                &[&schema],
            )
            .await?;
        for r in &triggers {
            let mut o = DbObject::new(r.get(0), ObjectKind::Trigger, r.get(2));
            o.table = r.get(1);
            out.push(o);
        }
        Ok(out)
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        let sql = format!(
            "SELECT n.nspname::text, c.relname::text, c.relkind::text \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND n.nspname !~ '^pg_' \
             AND n.nspname <> 'information_schema' ORDER BY c.relname, n.nspname LIMIT {MAX_RELATIONS}"
        );
        let rows = self.strings(&sql, &[]).await?;
        Ok(rows
            .iter()
            .map(|r| Relation {
                database: String::new(),
                schema: r.get(0),
                name: r.get(1),
                kind: match r.get::<_, String>(2).as_str() {
                    "v" => ObjectKind::View,
                    "m" => ObjectKind::MaterializedView,
                    _ => ObjectKind::Table,
                },
            })
            .collect())
    }

    async fn table_stats(&mut self, _database: &str, schema: &str) -> DbResult<Vec<TableStat>> {
        self.stats(schema, None).await
    }

    async fn table_stat(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        Ok(self.stats(schema, Some(table)).await?.pop())
    }

    async fn database_info(&mut self, database: &str, schema: &str) -> DbResult<DatabaseInfo> {
        let size = |v: Option<i64>| v.and_then(|n| u64::try_from(n).ok());
        if schema.is_empty() {
            // 没有 CONNECT 权限时 pg_database_size 报错。
            let rows = self
                .strings(
                    "SELECT pg_encoding_to_char(d.encoding)::text, d.datcollate::text, \
                     pg_get_userbyid(d.datdba)::text, \
                     CASE WHEN has_database_privilege(d.oid, 'CONNECT') THEN pg_database_size(d.oid) END, \
                     COALESCE(shobj_description(d.oid, 'pg_database'), '') \
                     FROM pg_database d WHERE d.datname = $1",
                    &[&database],
                )
                .await?;
            return Ok(rows
                .first()
                .map(|r| DatabaseInfo {
                    charset: r.get(0),
                    collation: r.get(1),
                    owner: r.get(2),
                    size: size(r.get(3)),
                    comment: r.get(4),
                    ..Default::default()
                })
                .unwrap_or_default());
        }
        let rows = self
            .strings(
                "SELECT pg_get_userbyid(n.nspowner)::text, \
                 COALESCE(obj_description(n.oid, 'pg_namespace'), ''), \
                 (SELECT SUM(pg_total_relation_size(c.oid))::int8 FROM pg_class c \
                  WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'm')) \
                 FROM pg_namespace n WHERE n.nspname = $1",
                &[&schema],
            )
            .await?;
        Ok(rows
            .first()
            .map(|r| DatabaseInfo {
                owner: r.get(0),
                comment: r.get(1),
                size: size(r.get(2)),
                ..Default::default()
            })
            .unwrap_or_default())
    }

    async fn ddl(
        &mut self,
        database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let qname = DbKind::Postgres.qualified("", schema, &obj.name);
        match obj.kind {
            ObjectKind::Table | ObjectKind::MaterializedView => {
                let Some((oid, relkind)) = self.relation(schema, &obj.name).await? else {
                    return Ok(None);
                };
                let sql = match relkind.as_str() {
                    "r" | "p" | "f" => self.table_ddl(oid, &qname).await?,
                    "v" => self.view_ddl(oid, &qname, false).await?,
                    "m" => self.view_ddl(oid, &qname, true).await?,
                    "S" => self.sequence_ddl(oid, &qname).await?,
                    _ => String::new(),
                };
                Ok(Some(sql).filter(|s| !s.is_empty()))
            }
            ObjectKind::Event | ObjectKind::Package | ObjectKind::Type | ObjectKind::Synonym => {
                Ok(None)
            }
            _ => Ok(self
                .ddls(database, schema, std::slice::from_ref(obj))
                .await?
                .pop()
                .flatten()),
        }
    }

    /// 视图和序列、函数和存储过程、触发器各一条查询；表和物化视图逐个读取。
    async fn ddls(
        &mut self,
        database: &str,
        schema: &str,
        objs: &[ObjRef],
    ) -> DbResult<Vec<Option<String>>> {
        let names = |kinds: &[ObjectKind]| -> Vec<String> {
            let mut v: Vec<String> = objs
                .iter()
                .filter(|o| kinds.contains(&o.kind))
                .map(|o| o.name.clone())
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let qname = |name: &str| DbKind::Postgres.qualified("", schema, name);

        // (relkind, 名称) → 定义
        let mut rels: HashMap<(String, String), String> = HashMap::new();
        let wanted = names(&[ObjectKind::View, ObjectKind::Sequence]);
        if !wanted.is_empty() {
            let sql = format!(
                "SELECT c.relname::text, c.relkind::text, \
                 COALESCE(CASE WHEN c.relkind = 'v' THEN pg_get_viewdef(c.oid, true) END, ''), \
                 COALESCE(obj_description(c.oid, 'pg_class'), ''), {SEQUENCE_COLUMNS} \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_sequence s ON s.seqrelid = c.oid \
                 WHERE n.nspname = $1 AND c.relname::text = ANY($2::text[]) AND c.relkind IN ('v', 'S')"
            );
            for r in &self.strings(&sql, &[&schema, &wanted]).await? {
                let name: String = r.get(0);
                let relkind: String = r.get(1);
                let ddl = if relkind == "v" {
                    view_sql(
                        &qname(&name),
                        &r.get::<_, String>(2),
                        &r.get::<_, String>(3),
                        false,
                        &[],
                    )
                } else {
                    sequence_sql(&qname(&name), r, 4)
                };
                rels.insert((relkind, name), ddl);
            }
        }

        // (名称, 参数) → 定义
        let mut routines: HashMap<(String, String), String> = HashMap::new();
        let wanted = names(&[ObjectKind::Function, ObjectKind::Procedure]);
        if !wanted.is_empty() {
            for r in &self
                .strings(
                    "SELECT p.proname::text, pg_get_function_identity_arguments(p.oid), p.prokind::text, \
                     pg_get_functiondef(p.oid), COALESCE(obj_description(p.oid, 'pg_proc'), '') \
                     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = $1 AND p.proname::text = ANY($2::text[]) AND p.prokind IN ('f', 'p', 'w')",
                    &[&schema, &wanted],
                )
                .await?
            {
                let name: String = r.get(0);
                let args: String = r.get(1);
                let kind = if r.get::<_, String>(2) == "p" { ObjectKind::Procedure } else { ObjectKind::Function };
                let ddl = routine_sql(kind, &qname(&name), &args, &r.get::<_, String>(3), &r.get::<_, String>(4));
                routines.insert((name, args), ddl);
            }
        }

        // (名称, 表) → 定义
        let mut triggers: HashMap<(String, String), String> = HashMap::new();
        let wanted = names(&[ObjectKind::Trigger]);
        if !wanted.is_empty() {
            for r in &self
                .strings(
                    "SELECT t.tgname::text, c.relname::text, pg_get_triggerdef(t.oid, true) FROM pg_trigger t \
                     JOIN pg_class c ON c.oid = t.tgrelid \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND t.tgname::text = ANY($2::text[]) AND NOT t.tgisinternal",
                    &[&schema, &wanted],
                )
                .await?
            {
                triggers.insert((r.get(0), r.get(1)), terminate(&r.get::<_, String>(2)));
            }
        }

        let mut out = Vec::with_capacity(objs.len());
        for o in objs {
            let key = |a: &str| (a.to_string(), o.name.clone());
            out.push(match o.kind {
                ObjectKind::View => rels.get(&key("v")).cloned(),
                ObjectKind::Sequence => rels.get(&key("S")).cloned(),
                ObjectKind::Function | ObjectKind::Procedure => {
                    routines.get(&(o.name.clone(), o.args.clone())).cloned()
                }
                ObjectKind::Trigger => triggers.get(&(o.name.clone(), o.table.clone())).cloned(),
                _ => self.ddl(database, schema, o).await?,
            });
        }
        Ok(out)
    }

    async fn columns(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let rows = self
            .strings(
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                 pg_get_expr(d.adbin, d.adrelid), \
                 EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary \
                         AND a.attnum = ANY(i.indkey)), \
                 COALESCE(col_description(c.oid, a.attnum), ''), a.attidentity::text, \
                 a.attgenerated <> '', \
                 bt.oid = 'boolean'::regtype, \
                 ARRAY(SELECT e.enumlabel::text FROM pg_enum e WHERE e.enumtypid = bt.oid \
                       ORDER BY e.enumsortorder) \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_type t ON t.oid = a.atttypid \
                 JOIN pg_type bt ON bt.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                &[&schema, &table],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let default: Option<String> = r.get(3);
                let identity: String = r.get(6);
                let auto_increment = !identity.is_empty()
                    || default
                        .as_deref()
                        .is_some_and(|d| d.starts_with("nextval("));
                let labels: Vec<String> = r.get(9);
                let (value_kind, options) = if r.get(8) {
                    // 文本协议里布尔值是 t、f。
                    (ValueKind::Bool, vec!["t".into(), "f".into()])
                } else if !labels.is_empty() {
                    (ValueKind::Enum, labels)
                } else {
                    (ValueKind::Plain, Vec::new())
                };
                ColumnInfo {
                    name: r.get(0),
                    type_name: r.get(1),
                    nullable: r.get(2),
                    default,
                    primary_key: r.get(4),
                    auto_increment,
                    generated: r.get(7),
                    comment: r.get(5),
                    value_kind,
                    options,
                }
            })
            .collect())
    }

    async fn unique_keys(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let rows = self
            .strings(
                "SELECT i.indexrelid::regclass::text, a.attname::text \
                 FROM pg_index i \
                 JOIN pg_class c ON c.oid = i.indrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) ON true \
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND i.indisunique AND NOT i.indisprimary \
                 AND i.indpred IS NULL AND i.indexprs IS NULL \
                 ORDER BY 1, k.ord",
                &[&schema, &table],
            )
            .await?;
        Ok(super::group_keys(rows.iter().map(|r| (r.get(0), r.get(1)))))
    }

    async fn foreign_keys(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        match self.relation(schema, table).await? {
            Some((oid, kind)) if kind == "r" || kind == "p" => {
                self.foreign_keys_of(oid, schema).await
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn table_def(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        Ok(self
            .table_defs(database, schema, &[table.to_string()])
            .await?
            .pop())
    }

    /// 先查出各表的 oid，再每类信息一条查询，按 oid 分到各张表。
    async fn table_defs(
        &mut self,
        _database: &str,
        schema: &str,
        tables: &[String],
    ) -> DbResult<Vec<TableDef>> {
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        let mut defs: Vec<TableDef> = Vec::new();
        let mut at: HashMap<u32, usize> = HashMap::new();
        for r in &self
            .strings(
                "SELECT c.oid, c.relname::text, COALESCE(obj_description(c.oid, 'pg_class'), ''), \
                 c.relpersistence = 'u', COALESCE(c.reloptions, '{}'::text[]), \
                 COALESCE((SELECT s.spcname::text FROM pg_tablespace s WHERE s.oid = c.reltablespace), ''), \
                 COALESCE(pg_get_partkeydef(c.oid), ''), c.relispartition, \
                 COALESCE(pg_get_expr(c.relpartbound, c.oid), ''), \
                 ARRAY(SELECT CASE WHEN p.relnamespace = c.relnamespace THEN p.relname::text \
                              ELSE format('%I.%I', pn.nspname, p.relname) END \
                       FROM pg_inherits h JOIN pg_class p ON p.oid = h.inhparent \
                       JOIN pg_namespace pn ON pn.oid = p.relnamespace \
                       WHERE h.inhrelid = c.oid ORDER BY h.inhseqno) \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname::text = ANY($2::text[]) AND c.relkind IN ('r', 'p')",
                &[&schema, &tables],
            )
            .await?
        {
            at.insert(r.get(0), defs.len());
            let partition: bool = r.get(7);
            let mut parents: Vec<String> = r.get(9);
            let partition_of = if partition && !parents.is_empty() { parents.remove(0) } else { String::new() };
            defs.push(TableDef {
                name: r.get(1),
                comment: r.get(2),
                unlogged: r.get(3),
                storage: r.get(4),
                tablespace: r.get(5),
                partition_by: r.get(6),
                partition_bound: if partition { r.get(8) } else { String::new() },
                partition_of,
                inherits: parents,
                ..Default::default()
            });
        }
        if defs.is_empty() {
            return Ok(defs);
        }
        let oids: Vec<u32> = at.keys().copied().collect();
        for r in &self
            .strings(
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                 COALESCE(pg_get_expr(d.adbin, d.adrelid), ''), a.attidentity::text, \
                 a.attgenerated::text, \
                 COALESCE((SELECT co.collname::text FROM pg_collation co \
                           WHERE co.oid = a.attcollation AND a.attcollation <> t.typcollation), ''), \
                 COALESCE(col_description(a.attrelid, a.attnum), ''), a.attrelid, a.attislocal \
                 FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attrelid, a.attnum",
                &[&oids],
            )
            .await?
        {
            let Some(&i) = at.get(&r.get::<_, u32>(8)) else {
                continue;
            };
            let t = &mut defs[i];
            let name: String = r.get(0);
            let expr: String = r.get(3);
            let generated: String = r.get(5);
            let is_generated = !generated.is_empty();
            let identity: String = r.get(4);
            t.columns.push(ColumnDef {
                orig: name.clone(),
                name,
                data_type: r.get(1),
                not_null: r.get(2),
                default: if is_generated { String::new() } else { expr.clone() },
                auto_increment: !identity.is_empty(),
                always: identity == "a",
                generated: if is_generated { expr } else { String::new() },
                stored: generated == "s",
                collation: r.get(6),
                comment: r.get(7),
                inherited: !r.get::<_, bool>(9),
                ..Default::default()
            });
        }

        let sql = format!(
            "SELECT c.conname::text, c.contype::text, {}, \
             CASE c.contype WHEN 'x' THEN pg_get_constraintdef(c.oid, true) \
             ELSE COALESCE(pg_get_expr(c.conbin, c.conrelid), '') END, c.conrelid \
             FROM pg_constraint c \
             WHERE c.conrelid = ANY($1) AND c.contype IN ('p', 'u', 'c', 'x') AND c.conislocal \
             ORDER BY c.conrelid, c.contype, c.conname",
            constraint_columns("conkey", "conrelid"),
        );
        for r in &self.strings(&sql, &[&oids]).await? {
            let Some(&i) = at.get(&r.get::<_, u32>(4)) else {
                continue;
            };
            let t = &mut defs[i];
            let name: String = r.get(0);
            let columns: Vec<String> = r.get(2);
            match r.get::<_, String>(1).as_str() {
                "p" => {
                    t.primary_key = columns;
                    t.primary_key_name = name;
                }
                "u" => t.indexes.push(IndexDef {
                    name,
                    columns: columns
                        .into_iter()
                        .map(|column| IndexPart {
                            column,
                            ..Default::default()
                        })
                        .collect(),
                    unique: true,
                    constraint: true,
                    ..Default::default()
                }),
                "x" => t.exclusions.push(CheckDef {
                    name,
                    expr: r.get(3),
                }),
                _ => t.checks.push(CheckDef {
                    name,
                    expr: strip_parens(&r.get::<_, String>(3)).to_string(),
                }),
            }
        }
        let mut fks = self.foreign_keys_in(&oids, schema).await?;
        for (&oid, &i) in &at {
            defs[i].foreign_keys = fks.remove(&oid).unwrap_or_default();
        }

        for r in &self
            .strings(
                "SELECT ci.relname::text, i.indisunique, am.amname::text, pg_get_indexdef(i.indexrelid), \
                 ARRAY(SELECT COALESCE((SELECT a.attname::text FROM pg_attribute a \
                         WHERE a.attrelid = i.indrelid AND a.attnum = i.indkey[k - 1] AND i.indkey[k - 1] <> 0), '') \
                       FROM generate_series(1, i.indnkeyatts) k ORDER BY k), \
                 ARRAY(SELECT pg_get_indexdef(i.indexrelid, k, true) FROM generate_series(1, i.indnkeyatts) k ORDER BY k), \
                 ARRAY(SELECT (i.indoption[k - 1]::int & 1) = 1 FROM generate_series(1, i.indnkeyatts) k ORDER BY k), \
                 i.indrelid, ci.relkind = 'I' AND i.indisvalid, \
                 COALESCE((SELECT pc.relname::text FROM pg_inherits h JOIN pg_class pc ON pc.oid = h.inhparent \
                           JOIN pg_index pi ON pi.indexrelid = h.inhparent \
                           WHERE h.inhrelid = i.indexrelid AND NOT pi.indisvalid), '') \
                 FROM pg_index i JOIN pg_class ci ON ci.oid = i.indexrelid JOIN pg_am am ON am.oid = ci.relam \
                 WHERE i.indrelid = ANY($1) AND NOT EXISTS (SELECT 1 FROM pg_constraint c \
                   WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid AND c.contype IN ('p', 'u', 'x')) \
                 AND NOT EXISTS (SELECT 1 FROM pg_inherits h JOIN pg_index pi ON pi.indexrelid = h.inhparent \
                   WHERE h.inhrelid = i.indexrelid AND pi.indisvalid) \
                 ORDER BY i.indrelid, ci.relname",
                &[&oids],
            )
            .await?
        {
            let Some(&i) = at.get(&r.get::<_, u32>(7)) else {
                continue;
            };
            let t = &mut defs[i];
            let names: Vec<String> = r.get(4);
            let exprs: Vec<String> = r.get(5);
            let desc: Vec<bool> = r.get(6);
            let columns = names
                .into_iter()
                .zip(exprs)
                .zip(desc)
                .map(|((column, def), desc)| IndexPart {
                    expr: if column.is_empty() { strip_parens(&def).to_string() } else { String::new() },
                    column,
                    length: None,
                    desc,
                })
                .collect();
            // pg_get_indexdef 给分区表的索引总是写 ON ONLY；索引已经挂齐分区时去掉，按普通索引建立，分区跟着建。
            let mut sql: String = r.get(3);
            if r.get::<_, bool>(8) {
                sql = sql.replacen(" ON ONLY ", " ON ", 1);
            }
            t.indexes.push(IndexDef {
                name: r.get(0),
                unique: r.get(1),
                method: r.get(2),
                sql,
                columns,
                attach_to: r.get(9),
                ..Default::default()
            });
        }

        let pos: HashMap<&str, usize> = tables
            .iter()
            .enumerate()
            .map(|(i, t)| (t.as_str(), i))
            .collect();
        defs.sort_by_key(|t| pos.get(t.name.as_str()).copied().unwrap_or(usize::MAX));
        Ok(defs)
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        let list = |rows: Vec<tokio_postgres::Row>| {
            rows.iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<_>>()
        };
        let collations = list(
            self.strings(
                "SELECT collname::text FROM pg_collation WHERE collencoding IN \
                 (-1, (SELECT encoding FROM pg_database WHERE datname = current_database())) \
                 ORDER BY collname",
                &[],
            )
            .await?,
        )
        .into_iter()
        .map(|name| Collation {
            name,
            charset: String::new(),
        })
        .collect();
        let index_methods = list(
            self.strings(
                "SELECT amname::text FROM pg_am WHERE amtype = 'i' ORDER BY amname",
                &[],
            )
            .await?,
        );
        Ok(DesignInfo {
            types: PG_TYPES.iter().map(|s| s.to_string()).collect(),
            collations,
            index_methods,
            fk_rules: FK_RULES.iter().map(|s| s.to_string()).collect(),
            sizes: pg_type_sizes(),
            ..Default::default()
        })
    }

    async fn database_options(&mut self) -> DbResult<DatabaseOptions> {
        let provider = if self.version_num().await? >= 100000 {
            "collprovider = 'c' AND "
        } else {
            ""
        };
        let sql = format!(
            "SELECT DISTINCT collcollate::text, CASE WHEN collencoding = -1 THEN '' ELSE pg_encoding_to_char(collencoding)::text END \
             FROM pg_collation WHERE {provider}collcollate IS NOT NULL ORDER BY 1, 2"
        );
        let collations = self
            .strings(&sql, &[])
            .await?
            .iter()
            .map(|r| Collation {
                name: r.get(0),
                charset: r.get(1),
            })
            .collect();
        let template = self
            .strings(
                "SELECT pg_encoding_to_char(encoding)::text, datcollate::text FROM pg_database WHERE datname = 'template1'",
                &[],
            )
            .await?;
        let (charset, collation) = template
            .first()
            .map(|r| (r.get(0), r.get(1)))
            .unwrap_or_default();
        Ok(DatabaseOptions {
            charsets: PG_ENCODINGS
                .iter()
                .map(|e| Charset {
                    name: e.to_string(),
                    collation: String::new(),
                })
                .collect(),
            collations,
            charset,
            collation,
        })
    }

    async fn view_def(
        &mut self,
        _database: &str,
        schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let Some((oid, kind)) = self.relation(schema, view).await? else {
            return Ok(None);
        };
        if kind != "v" {
            return Ok(None);
        }
        let rows = self
            .strings(
                "SELECT pg_get_viewdef(c.oid, true), COALESCE(array_to_string(c.reloptions, ','), '') \
                 FROM pg_class c WHERE c.oid = $1",
                &[&oid],
            )
            .await?;
        let Some(r) = rows.first() else {
            return Ok(None);
        };
        let definition: String = r.get(0);
        let options: String = r.get(1);
        let (check, other): (Vec<&str>, Vec<&str>) = options
            .split(',')
            .filter(|o| !o.is_empty())
            .partition(|o| o.starts_with("check_option="));
        let check_option = check
            .first()
            .and_then(|o| o.strip_prefix("check_option="))
            .unwrap_or_default()
            .to_ascii_uppercase();
        Ok(Some(ViewDef {
            name: view.to_string(),
            definition: definition
                .trim()
                .trim_end_matches(';')
                .trim_end()
                .to_string(),
            check_option,
            options: other.join(", "),
            ..Default::default()
        }))
    }

    async fn routine_def(
        &mut self,
        database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        if !matches!(obj.kind, ObjectKind::Function | ObjectKind::Procedure) {
            return Ok(None);
        }
        let Some(source) = self.ddl(database, schema, obj).await? else {
            return Ok(None);
        };
        let rows = self
            .strings(
                "SELECT COALESCE(p.proargnames, '{}'::text[]), COALESCE(p.proargmodes::text[], '{}'::text[]), \
                 ARRAY(SELECT format_type(t.typ, NULL) \
                       FROM unnest(COALESCE(p.proallargtypes, p.proargtypes::oid[])) WITH ORDINALITY AS t(typ, n) \
                       ORDER BY t.n), \
                 CASE WHEN p.prokind = 'p' THEN '' ELSE pg_get_function_result(p.oid) END \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1 AND p.proname = $2 \
                 AND pg_get_function_identity_arguments(p.oid) = $3",
                &[&schema, &obj.name, &obj.args],
            )
            .await?;
        let Some(r) = rows.first() else {
            return Ok(None);
        };
        let names: Vec<String> = r.get(0);
        let modes: Vec<String> = r.get(1);
        let types: Vec<String> = r.get(2);
        let params = types
            .into_iter()
            .enumerate()
            .map(|(i, data_type)| RoutineParam {
                name: names.get(i).cloned().unwrap_or_default(),
                mode: match modes.get(i).map(String::as_str) {
                    Some("o") => "OUT",
                    Some("b") => "INOUT",
                    Some("v") => "VARIADIC",
                    Some("t") => "TABLE",
                    _ => "IN",
                }
                .to_string(),
                data_type,
                ..Default::default()
            })
            .collect();
        Ok(Some(RoutineDef {
            source,
            params,
            returns: r.get(3),
            ..Default::default()
        }))
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        query_grid(
            self,
            "SELECT pid, usename, datname, client_addr::text AS client_addr, application_name, \
             backend_type, state, date_trunc('second', now() - query_start)::text AS duration, \
             wait_event, query FROM pg_stat_activity ORDER BY pid",
        )
        .await
    }

    async fn kill(&mut self, id: &str, query_only: bool) -> DbResult<()> {
        let id = super::process_id(id)?;
        let f = if query_only {
            "pg_cancel_backend"
        } else {
            "pg_terminate_backend"
        };
        self.execute(&format!("SELECT {f}({id})"), &mut Collect::default())
            .await
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        if !status {
            return query_variables(
                self,
                "SELECT name, setting || COALESCE(' ' || unit, ''), short_desc \
                 FROM pg_settings ORDER BY name",
            )
            .await;
        }
        // 当前数据库的统计信息，一列一项。
        let g = query_grid(
            self,
            "SELECT * FROM pg_stat_database WHERE datname = current_database()",
        )
        .await?;
        let row = g.rows.into_iter().next().unwrap_or_default();
        Ok(g.columns
            .into_iter()
            .zip(row)
            .map(|(name, v)| Variable {
                name,
                value: v.unwrap_or_default(),
                description: String::new(),
                group: String::new(),
            })
            .collect())
    }

    async fn lint_info(&mut self, _database: &str) -> DbResult<LintInfo> {
        let version = self
            .strings("SELECT version()", &[])
            .await?
            .first()
            .map(|r| r.get::<_, String>(0))
            .unwrap_or_default();
        let search = self
            .strings(
                "SELECT s::text FROM unnest(current_schemas(true)) WITH ORDINALITY AS t(s, i) \
                 WHERE s NOT LIKE 'pg\\_temp%' ORDER BY i",
                &[],
            )
            .await?
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect();
        // 临时模式（pg_temp_N、pg_toast_temp_N）属于各个会话，不检查。
        let all = self
            .strings(
                &format!(
                    "SELECT n.nspname::text, c.relname::text FROM pg_class c \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE c.relkind IN ('r', 'v', 'm', 'f', 'p', 't') \
                     AND n.nspname NOT LIKE 'pg\\_temp%' AND n.nspname NOT LIKE 'pg\\_toast\\_temp%' LIMIT {}",
                    MAX_LINT_RELATIONS + 1
                ),
                &[],
            )
            .await?;
        if all.len() <= MAX_LINT_RELATIONS {
            let scopes = self
                .strings(
                    "SELECT nspname::text FROM pg_namespace \
                     WHERE nspname NOT LIKE 'pg\\_temp%' AND nspname NOT LIKE 'pg\\_toast\\_temp%'",
                    &[],
                )
                .await?
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect();
            let relations = all
                .iter()
                .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
                .collect();
            return Ok(LintInfo {
                version,
                case_sensitive: false,
                search,
                scopes,
                all_scopes: true,
                relations,
            });
        }
        let relations = self
            .strings(
                "SELECT n.nspname::text, c.relname::text FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('r', 'v', 'm', 'f', 'p') AND n.nspname = ANY (current_schemas(true)) \
                 AND n.nspname NOT LIKE 'pg\\_temp%'",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
            .collect();
        Ok(LintInfo {
            version,
            case_sensitive: false,
            search,
            relations,
            ..LintInfo::default()
        })
    }

    async fn user_info(&mut self) -> DbResult<UserInfo> {
        let version = self.version_num().await?;
        let mut table = vec![
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
        ];
        if version >= 170000 {
            table.push("MAINTAIN");
        }
        let default = |object, privileges: &[&str]| DefaultInfo {
            object,
            privileges: privileges.iter().map(|s| s.to_string()).collect(),
        };
        let mut default_privileges = vec![
            default(DefaultObject::Tables, &table),
            default(DefaultObject::Sequences, &["USAGE", "SELECT", "UPDATE"]),
            default(DefaultObject::Functions, &["EXECUTE"]),
            default(DefaultObject::Types, &["USAGE"]),
        ];
        if version >= 100000 {
            default_privileges.push(default(DefaultObject::Schemas, &["USAGE", "CREATE"]));
        }
        Ok(UserInfo {
            role_options: version >= 160000,
            default_privileges,
            role_attrs: true,
            comment: true,
            levels: vec![
                LevelInfo::new(
                    GrantLevel::Database,
                    &["CONNECT", "CREATE", "TEMPORARY"],
                    true,
                ),
                LevelInfo::new(GrantLevel::Schema, &["USAGE", "CREATE"], true),
                LevelInfo::new(GrantLevel::Table, &table, true),
                LevelInfo::new(
                    GrantLevel::Column,
                    &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
                    true,
                ),
                LevelInfo::new(GrantLevel::Sequence, &["USAGE", "SELECT", "UPDATE"], true),
                LevelInfo::new(GrantLevel::Function, &["EXECUTE"], true),
                LevelInfo::new(GrantLevel::Procedure, &["EXECUTE"], true),
                LevelInfo::new(GrantLevel::AllTables, &table, true),
            ],
            per_database: true,
            roles: true,
            members: true,
            ..UserInfo::default()
        })
    }

    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        Ok(self
            .strings(
                "SELECT rolname::text, NOT rolcanlogin, rolname = current_user FROM pg_roles \
                 WHERE rolname !~ '^pg_' ORDER BY rolname",
                &[],
            )
            .await?
            .into_iter()
            .map(|r| UserItem {
                name: r.get(0),
                host: String::new(),
                role: r.get(1),
                current: r.get(2),
                system: false,
            })
            .collect())
    }

    async fn user_def(
        &mut self,
        name: &str,
        _host: &str,
        _database: &str,
    ) -> DbResult<Option<UserDef>> {
        let rows = self
            .strings(
                "SELECT rolcanlogin, rolsuper, rolcreatedb, rolcreaterole, rolinherit, rolreplication, \
                 rolbypassrls, rolconnlimit, COALESCE(rolvaliduntil::text, ''), \
                 COALESCE(shobj_description(oid, 'pg_authid'), '') FROM pg_roles WHERE rolname = $1",
                &[&name],
            )
            .await?;
        let Some(r) = rows.first() else {
            return Ok(None);
        };
        let valid_until: String = r.get(8);
        let mut def = UserDef {
            name: name.to_string(),
            login: r.get(0),
            superuser: r.get(1),
            create_db: r.get(2),
            create_role: r.get(3),
            inherit: r.get(4),
            replication: r.get(5),
            bypass_rls: r.get(6),
            conn_limit: r.get(7),
            valid_until: if valid_until == "infinity" {
                String::new()
            } else {
                valid_until
            },
            comment: r.get(9),
            ..UserDef::default()
        };
        // 所有者的权限是隐含的，不算授权。
        let databases = self
            .strings(
                "SELECT d.datname::text, a.privilege_type::text, a.is_grantable \
                 FROM pg_database d CROSS JOIN LATERAL aclexplode(d.datacl) a \
                 JOIN pg_roles r ON r.oid = a.grantee \
                 WHERE r.rolname = $1 AND a.grantee <> d.datdba ORDER BY 1, 2",
                &[&name],
            )
            .await?;
        const USER_SCHEMA: &str = "n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'";
        let objects = self
            .strings(
                &format!(
                    "SELECT 'schema', n.nspname::text, ''::text, ''::text, ''::text, a.privilege_type::text, a.is_grantable \
                     FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_roles r ON r.oid = a.grantee \
                     WHERE r.rolname = $1 AND a.grantee <> n.nspowner AND {USER_SCHEMA} \
                     UNION ALL \
                     SELECT CASE WHEN c.relkind = 'S' THEN 'sequence' ELSE 'table' END, n.nspname::text, c.relname::text, \
                     '', '', a.privilege_type::text, a.is_grantable \
                     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                     CROSS JOIN LATERAL aclexplode(c.relacl) a JOIN pg_roles r ON r.oid = a.grantee \
                     WHERE r.rolname = $1 AND a.grantee <> c.relowner AND c.relkind IN ('r', 'v', 'm', 'p', 'f', 'S') \
                     AND {USER_SCHEMA} \
                     UNION ALL \
                     SELECT 'column', n.nspname::text, c.relname::text, t.attname::text, '', a.privilege_type::text, a.is_grantable \
                     FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                     CROSS JOIN LATERAL aclexplode(t.attacl) a JOIN pg_roles r ON r.oid = a.grantee \
                     WHERE r.rolname = $1 AND a.grantee <> c.relowner AND t.attnum > 0 AND NOT t.attisdropped \
                     AND {USER_SCHEMA} \
                     UNION ALL \
                     SELECT CASE WHEN p.prokind = 'p' THEN 'procedure' ELSE 'function' END, n.nspname::text, p.proname::text, \
                     '', pg_get_function_identity_arguments(p.oid), a.privilege_type::text, a.is_grantable \
                     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                     CROSS JOIN LATERAL aclexplode(p.proacl) a JOIN pg_roles r ON r.oid = a.grantee \
                     WHERE r.rolname = $1 AND a.grantee <> p.proowner AND {USER_SCHEMA}"
                ),
                &[&name],
            )
            .await?;
        let database: String = self
            .strings("SELECT current_database()::text", &[])
            .await?
            .first()
            .map(|r| r.get(0))
            .unwrap_or_default();
        let mut found: BTreeMap<
            (GrantLevel, String, String, String, String, String),
            (Vec<String>, bool),
        > = BTreeMap::new();
        let mut add = |key, privilege: String, grantable: bool| {
            let e = found.entry(key).or_insert_with(|| (Vec::new(), true));
            e.0.push(privilege);
            e.1 &= grantable;
        };
        for r in &databases {
            add(
                (
                    GrantLevel::Database,
                    r.get(0),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
                r.get(1),
                r.get(2),
            );
        }
        for r in &objects {
            let level = match r.get::<_, &str>(0) {
                "schema" => GrantLevel::Schema,
                "sequence" => GrantLevel::Sequence,
                "column" => GrantLevel::Column,
                "function" => GrantLevel::Function,
                "procedure" => GrantLevel::Procedure,
                _ => GrantLevel::Table,
            };
            add(
                (
                    level,
                    database.clone(),
                    r.get(1),
                    r.get(2),
                    r.get(3),
                    r.get(4),
                ),
                r.get(5),
                r.get(6),
            );
        }
        def.grants = found
            .into_iter()
            .map(
                |(
                    (level, database, schema, name, column, args),
                    (mut privileges, grant_option),
                )| {
                    privileges.sort();
                    privileges.dedup();
                    Grant {
                        level,
                        database,
                        schema,
                        name,
                        column,
                        args,
                        privileges,
                        grant_option,
                        ..Grant::default()
                    }
                },
            )
            .collect();

        // 授予它的角色，以及属于它的成员。16 以前没有 INHERIT、SET 选项，都当作是。
        let options = if self.version_num().await? >= 160000 {
            "bool_or(m.inherit_option), bool_or(m.set_option)"
        } else {
            "true, true"
        };
        for (pick, filter, members) in [("r", "u", false), ("u", "r", true)] {
            let list = self
                .strings(
                    &format!(
                        "SELECT {pick}.rolname::text, bool_or(m.admin_option), {options} FROM pg_auth_members m \
                         JOIN pg_roles r ON r.oid = m.roleid JOIN pg_roles u ON u.oid = m.member \
                         WHERE {filter}.rolname = $1 GROUP BY 1 ORDER BY 1"
                    ),
                    &[&name],
                )
                .await?
                .iter()
                .map(|r| RoleGrant { name: r.get(0), admin: r.get(1), inherit: r.get(2), set: r.get(3), ..RoleGrant::default() })
                .collect();
            if members {
                def.members = list;
            } else {
                def.roles = list;
            }
        }

        // 别的角色以后新建的对象自动授予它的权限；所有者自己的那份是隐含的。
        let mut defaults: BTreeMap<(String, String, DefaultObject), (Vec<String>, bool)> =
            BTreeMap::new();
        for r in self
            .strings(
                "SELECT o.rolname::text, COALESCE(n.nspname::text, ''), d.defaclobjtype::text, \
                 a.privilege_type::text, a.is_grantable \
                 FROM pg_default_acl d JOIN pg_roles o ON o.oid = d.defaclrole \
                 LEFT JOIN pg_namespace n ON n.oid = d.defaclnamespace \
                 CROSS JOIN LATERAL aclexplode(d.defaclacl) a JOIN pg_roles g ON g.oid = a.grantee \
                 WHERE g.rolname = $1 AND a.grantee <> d.defaclrole",
                &[&name],
            )
            .await?
        {
            let object = match r.get::<_, &str>(2) {
                "S" => DefaultObject::Sequences,
                "f" => DefaultObject::Functions,
                "T" => DefaultObject::Types,
                "n" => DefaultObject::Schemas,
                _ => DefaultObject::Tables,
            };
            let e = defaults
                .entry((r.get(0), r.get(1), object))
                .or_insert_with(|| (Vec::new(), true));
            e.0.push(r.get(3));
            e.1 &= r.get::<_, bool>(4);
        }
        def.default_grants = defaults
            .into_iter()
            .map(
                |((owner, schema, object), (mut privileges, grant_option))| {
                    privileges.sort();
                    privileges.dedup();
                    DefaultGrant {
                        owner,
                        schema,
                        object,
                        privileges,
                        grant_option,
                    }
                },
            )
            .collect();
        Ok(Some(def))
    }

    async fn user_script(
        &mut self,
        name: &str,
        host: &str,
        database: &str,
    ) -> DbResult<Option<Vec<String>>> {
        let info = self.user_info().await?;
        let Some(mut def) = self.user_def(name, host, database).await? else {
            return Ok(None);
        };
        // 读得到时带上密码的摘要（要超级用户），CREATE ROLE 可以直接用它设置同样的密码。
        if let Ok(rows) = self
            .strings(
                "SELECT COALESCE(rolpassword, '') FROM pg_authid WHERE rolname = $1",
                &[&name],
            )
            .await
        {
            def.password = rows.first().map(|r| r.get(0)).unwrap_or_default();
        }
        user_sql::user_statements(DbKind::Postgres, &info, None, &def, false)
            .map(Some)
            .map_err(|m| DbError::new(m.text()))
    }

    async fn close(self: Box<Self>) {
        drop(self.client);
    }
}

/// 可以作为数据库编码的服务器端编码（SJIS、BIG5、GBK 等只能用作客户端编码）。
const PG_ENCODINGS: &[&str] = &[
    "UTF8",
    "SQL_ASCII",
    "EUC_CN",
    "EUC_JP",
    "EUC_JIS_2004",
    "EUC_KR",
    "EUC_TW",
    "ISO_8859_5",
    "ISO_8859_6",
    "ISO_8859_7",
    "ISO_8859_8",
    "KOI8R",
    "KOI8U",
    "LATIN1",
    "LATIN2",
    "LATIN3",
    "LATIN4",
    "LATIN5",
    "LATIN6",
    "LATIN7",
    "LATIN8",
    "LATIN9",
    "LATIN10",
    "MULE_INTERNAL",
    "WIN866",
    "WIN874",
    "WIN1250",
    "WIN1251",
    "WIN1252",
    "WIN1253",
    "WIN1254",
    "WIN1255",
    "WIN1256",
    "WIN1257",
    "WIN1258",
];

const PG_TYPES: &[&str] = &[
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "real",
    "double precision",
    "serial",
    "bigserial",
    "boolean",
    "char",
    "varchar",
    "text",
    "bytea",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "interval",
    "uuid",
    "json",
    "jsonb",
    "inet",
    "cidr",
    "macaddr",
    "xml",
    "money",
    "point",
];

/// char 的长度因用途而异，换过去时保留原来的长度。
fn pg_type_sizes() -> Vec<TypeSize> {
    let aliases = [
        "int",
        "int2",
        "int4",
        "int8",
        "float4",
        "float8",
        "bool",
        "smallserial",
        "serial4",
        "serial8",
        "timetz",
    ];
    let plain: Vec<&str> = PG_TYPES
        .iter()
        .copied()
        .filter(|t| *t != "char")
        .chain(aliases)
        .collect();
    TypeSize::list(
        &[
            ("varchar", 255, None),
            ("character varying", 255, None),
            ("numeric", 10, Some(2)),
            ("decimal", 10, Some(2)),
        ],
        &plain,
    )
}
