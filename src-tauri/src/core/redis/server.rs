//! 服务器监控：`INFO`、`CLIENT LIST` / `CLIENT KILL`、`CONFIG GET` / `CONFIG SET`、`SLOWLOG`、`CLUSTER NODES`、`ACL LIST`，
//! 以及发布消息和列出活跃频道。

use serde::{Deserialize, Serialize};

use super::{Bytes, KvSession, bytes, cmd, int, items, named, split, text};
use crate::core::db::{DbResult, Grid, Variable};
use crate::i18n::Msg;

/// 慢查询日志的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowEntry {
    pub id: i64,
    /// Unix 时间（秒）。
    pub at: i64,
    pub duration_us: i64,
    /// 命令和参数，按 redis-cli 的写法加引号。参数很多或很长时服务器已经截断。
    pub command: String,
    pub client: String,
    pub client_name: String,
}

/// `ACL LIST` 的一个用户，规则按用途分开。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AclUser {
    pub name: String,
    pub enabled: bool,
    /// 不需要密码（`nopass`）。
    pub nopass: bool,
    /// 设置的密码个数（列表里只有哈希）。
    pub passwords: usize,
    /// 密码的 SHA-256 摘要（`#` 后面的部分），编辑时原样保留。
    pub hashes: Vec<String>,
    /// 键的模式：`~pat`、`%R~pat`、`%W~pat`、`allkeys`。
    pub keys: Vec<String>,
    /// 频道的模式：`&pat`、`allchannels`。
    pub channels: Vec<String>,
    /// 命令规则：`+@all`、`-flushdb`、`allcommands` 等，按顺序生效。
    pub commands: Vec<String>,
    /// Redis 7 的选择器，每个是括号里的一组规则。
    pub selectors: Vec<String>,
    /// 其他标志，如 `sanitize-payload`。
    pub flags: Vec<String>,
    /// 完整的规则（`ACL LIST` 里用户名后面的部分）。
    pub rules: String,
}

/// 编辑后的 ACL 用户。保存时按这个状态整个重建，不在原来的规则上增减。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AclEdit {
    pub name: String,
    pub enabled: bool,
    pub nopass: bool,
    /// 保留的已有密码（SHA-256 摘要）。
    pub hashes: Vec<String>,
    /// 新加的密码（明文）。
    pub passwords: Vec<String>,
    pub keys: Vec<String>,
    pub channels: Vec<String>,
    pub commands: Vec<String>,
    /// 每个选择器括号里的规则，用空格隔开。
    pub selectors: Vec<String>,
    pub flags: Vec<String>,
}

/// 服务器支持的 ACL 规则：6.2 起有频道，7.0 起有选择器。
#[derive(Debug, Clone, Copy)]
pub struct AclLevel {
    pub channels: bool,
    pub selectors: bool,
}

impl AclLevel {
    /// major 是兼容的 Redis 主版本号，version 是显示用的版本（如 `Redis 6.2.14`），6.x 时从里面取次版本号。
    pub fn of(major: u32, version: &str) -> Self {
        let minor = version
            .rsplit(' ')
            .next()
            .and_then(|v| v.split('.').nth(1))
            .and_then(|m| m.parse::<u32>().ok())
            .unwrap_or(0);
        AclLevel {
            channels: major > 6 || (major == 6 && minor >= 2),
            selectors: major >= 7,
        }
    }
}

fn acl_invalid(rule: &str) -> Msg {
    msg!("err.kv.aclRule", "ACL 规则无效：{rule}", rule)
}

/// 一类规则：每项不能有空白，要以 prefixes 里的某个开头，或者就是 words 里的某个词。
fn acl_rules(
    out: &mut Vec<String>,
    list: &[String],
    prefixes: &[&str],
    words: &[&str],
) -> Result<(), Msg> {
    for r in list.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
        let lower = r.to_ascii_lowercase();
        if r.contains(char::is_whitespace)
            || !(prefixes.iter().any(|p| r.starts_with(p)) || words.contains(&lower.as_str()))
        {
            return Err(acl_invalid(r));
        }
        out.push(r.to_string());
    }
    Ok(())
}

/// `ACL SETUSER` 的参数（不含 `ACL SETUSER`）：先清掉密码、键、频道、命令和选择器，再按编辑后的状态写回，
/// 一条命令完成，中途不会留下只改了一半的用户。mask 时新密码显示成 `>******`。
pub fn acl_setuser_args(e: &AclEdit, level: AclLevel, mask: bool) -> Result<Vec<String>, Msg> {
    let name = e.name.trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(msg!("err.kv.aclName", "用户名不能为空，也不能有空格"));
    }
    let mut a: Vec<String> = vec![
        name.into(),
        if e.enabled { "on" } else { "off" }.into(),
        "resetpass".into(),
    ];
    if e.nopass {
        a.push("nopass".into());
    } else {
        for h in &e.hashes {
            if h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(acl_invalid(&format!("#{h}")));
            }
            a.push(format!("#{}", h.to_ascii_lowercase()));
        }
        for p in e.passwords.iter().filter(|p| !p.is_empty()) {
            a.push(if mask {
                ">******".into()
            } else {
                format!(">{p}")
            });
        }
    }
    a.push("resetkeys".into());
    acl_rules(&mut a, &e.keys, &["~", "%"], &["allkeys", "resetkeys"])?;
    if level.channels {
        a.push("resetchannels".into());
        acl_rules(
            &mut a,
            &e.channels,
            &["&"],
            &["allchannels", "resetchannels"],
        )?;
    } else if e
        .channels
        .iter()
        .any(|c| !c.trim().is_empty() && c.trim() != "resetchannels")
    {
        return Err(msg!("err.kv.aclChannels", "Redis 6.2 起才能限制频道"));
    }
    a.push("-@all".into());
    acl_rules(
        &mut a,
        &e.commands,
        &["+", "-"],
        &["allcommands", "nocommands"],
    )?;
    let selectors: Vec<&str> = e
        .selectors
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if level.selectors {
        a.push("clearselectors".into());
        for s in selectors {
            if s.contains(['(', ')']) {
                return Err(acl_invalid(s));
            }
            a.push(format!("({s})"));
        }
    } else if !selectors.is_empty() {
        return Err(msg!("err.kv.aclSelectors", "Redis 7.0 起才有选择器"));
    }
    acl_rules(
        &mut a,
        &e.flags,
        &[],
        &["sanitize-payload", "skip-sanitize-payload"],
    )?;
    Ok(a)
}

/// 按空格拆开规则，括号里的选择器整体作为一项。
fn acl_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' => depth = depth.saturating_sub(1),
            ' ' if depth == 0 => {
                if let Some(b) = start.take() {
                    out.push(&s[b..i]);
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(b) = start {
        out.push(&s[b..]);
    }
    out
}

/// `ACL LIST` 的一行：`user <名称> <规则…>`。
pub fn parse_acl_user(line: &str) -> Option<AclUser> {
    let rest = line.trim().strip_prefix("user ")?;
    let (name, rules) = rest.split_once(' ').unwrap_or((rest, ""));
    let mut u = AclUser {
        name: name.to_string(),
        rules: rules.to_string(),
        ..Default::default()
    };
    for t in acl_tokens(rules) {
        let s = t.to_string();
        match t {
            "on" => u.enabled = true,
            "off" => u.enabled = false,
            "nopass" => u.nopass = true,
            "resetpass" => {}
            "allkeys" | "resetkeys" => u.keys.push(s),
            "allchannels" | "resetchannels" => u.channels.push(s),
            "allcommands" | "nocommands" => u.commands.push(s),
            _ if t.starts_with('#') => {
                u.passwords += 1;
                u.hashes.push(t[1..].to_string());
            }
            _ if t.starts_with('>') => u.passwords += 1,
            _ if t.starts_with('~') || t.starts_with('%') => u.keys.push(s),
            _ if t.starts_with('&') => u.channels.push(s),
            _ if t.starts_with('+') || t.starts_with('-') => u.commands.push(s),
            _ if t.starts_with('(') => u
                .selectors
                .push(t.trim_start_matches('(').trim_end_matches(')').to_string()),
            _ => u.flags.push(s),
        }
    }
    Some(u)
}

/// 监控面板的一次采样，来自 `INFO`；Cluster 下是各主节点的合计。累计值由前端相减得到速率。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    /// 运行的秒数（Cluster 下取最小的），变小说明重启过。
    pub uptime: u64,
    pub used_memory: u64,
    pub used_memory_rss: u64,
    /// 0 表示不限制。
    pub maxmemory: u64,
    pub clients: u64,
    pub blocked_clients: u64,
    pub ops_per_sec: u64,
    /// 以下是累计值。
    pub commands: u64,
    pub hits: u64,
    pub misses: u64,
    pub net_in: u64,
    pub net_out: u64,
    pub expired: u64,
    pub evicted: u64,
    /// 用掉的 CPU 秒数（sys + user）。
    pub cpu: f64,
    /// 各数据库的键数，按编号排序。
    pub keys: Vec<(u32, u64)>,
}

impl Metrics {
    fn merge(&mut self, o: Metrics) {
        self.uptime = if self.uptime == 0 {
            o.uptime
        } else {
            self.uptime.min(o.uptime)
        };
        self.used_memory += o.used_memory;
        self.used_memory_rss += o.used_memory_rss;
        self.maxmemory += o.maxmemory;
        self.clients += o.clients;
        self.blocked_clients += o.blocked_clients;
        self.ops_per_sec += o.ops_per_sec;
        self.commands += o.commands;
        self.hits += o.hits;
        self.misses += o.misses;
        self.net_in += o.net_in;
        self.net_out += o.net_out;
        self.expired += o.expired;
        self.evicted += o.evicted;
        self.cpu += o.cpu;
        for (db, n) in o.keys {
            match self.keys.iter_mut().find(|(d, _)| *d == db) {
                Some((_, k)) => *k += n,
                None => self.keys.push((db, n)),
            }
        }
        self.keys.sort();
    }
}

pub fn parse_metrics(s: &str) -> Metrics {
    let mut m = Metrics::default();
    for (k, v) in super::parse_info(s) {
        let n = || v.parse::<u64>().unwrap_or(0);
        match k.as_str() {
            "uptime_in_seconds" => m.uptime = n(),
            "used_memory" => m.used_memory = n(),
            "used_memory_rss" => m.used_memory_rss = n(),
            "maxmemory" => m.maxmemory = n(),
            "connected_clients" => m.clients = n(),
            "blocked_clients" => m.blocked_clients = n(),
            "instantaneous_ops_per_sec" => m.ops_per_sec = n(),
            "total_commands_processed" => m.commands = n(),
            "keyspace_hits" => m.hits = n(),
            "keyspace_misses" => m.misses = n(),
            "total_net_input_bytes" => m.net_in = n(),
            "total_net_output_bytes" => m.net_out = n(),
            "expired_keys" => m.expired = n(),
            "evicted_keys" => m.evicted = n(),
            "used_cpu_sys" | "used_cpu_user" => m.cpu += v.parse::<f64>().unwrap_or(0.0),
            _ => {
                if let Some(db) = k.strip_prefix("db").and_then(|d| d.parse::<u32>().ok())
                    && let Some(keys) = v
                        .split(',')
                        .find_map(|p| p.strip_prefix("keys="))
                        .and_then(|n| n.parse().ok())
                {
                    m.keys.push((db, keys));
                }
            }
        }
    }
    m.keys.sort();
    m
}

/// `INFO` 的文本按节拆开，`# Server` 这样的行是节名。
pub fn parse_info_sections(s: &str) -> Vec<Variable> {
    let mut group = String::new();
    let mut out = Vec::new();
    for l in s.lines() {
        let l = l.trim();
        if let Some(h) = l.strip_prefix('#') {
            group = h.trim().to_string();
        } else if let Some((k, v)) = l.split_once(':') {
            out.push(Variable {
                name: k.to_string(),
                value: v.to_string(),
                description: String::new(),
                group: group.clone(),
            });
        }
    }
    out
}

/// `CLIENT LIST` 每行是 `k=v` 用空格隔开（值里没有空格）；列按第一次出现的顺序。
pub fn parse_client_list(s: &str) -> Grid {
    let lines: Vec<Vec<(&str, &str)>> = s
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split(' ').filter_map(|f| f.split_once('=')).collect())
        .collect();
    let mut columns: Vec<String> = Vec::new();
    for l in &lines {
        for (k, _) in l {
            if !columns.iter().any(|c| c == k) {
                columns.push(k.to_string());
            }
        }
    }
    let rows = lines
        .iter()
        .map(|l| {
            columns
                .iter()
                .map(|c| l.iter().find(|(k, _)| k == c).map(|(_, v)| v.to_string()))
                .collect()
        })
        .collect();
    Grid { columns, rows }
}

const NODE_COLUMNS: [&str; 9] = [
    "id",
    "address",
    "flags",
    "master",
    "ping-sent",
    "pong-recv",
    "config-epoch",
    "link-state",
    "slots",
];

/// `CLUSTER NODES`：每行是节点 ID、地址、标志、主节点、心跳时间、纪元、连接状态，后面是槽位。
pub fn parse_cluster_nodes(s: &str) -> Grid {
    let rows = s
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let mut row: Vec<Option<String>> =
                f.iter().take(8).map(|x| Some(x.to_string())).collect();
            row.resize(8, None);
            if let Some(Some(m)) = row.get_mut(3)
                && m == "-"
            {
                m.clear();
            }
            row.push(Some(f.get(8..).map(|s| s.join(" ")).unwrap_or_default()));
            row
        })
        .collect();
    Grid {
        columns: NODE_COLUMNS.iter().map(|c| c.to_string()).collect(),
        rows,
    }
}

impl KvSession {
    /// `INFO ALL` 按节拆开。
    pub async fn info_sections(&self) -> DbResult<Vec<Variable>> {
        let v = self.query(cmd("INFO").arg("ALL")).await?;
        Ok(parse_info_sections(&text(v).unwrap_or_default()))
    }

    pub async fn client_list(&self) -> DbResult<Grid> {
        let v = self.query(cmd("CLIENT").arg("LIST")).await?;
        Ok(parse_client_list(&text(v).unwrap_or_default()))
    }

    /// 断开客户端；query_only 时只中断它正在阻塞的命令（`CLIENT UNBLOCK`）。返回是否找到了这个客户端。
    pub async fn client_kill(&self, id: u64, query_only: bool) -> DbResult<bool> {
        let c = if query_only {
            cmd("CLIENT").arg("UNBLOCK").arg(id).clone()
        } else {
            cmd("CLIENT").arg("KILL").arg("ID").arg(id).clone()
        };
        Ok(int(&self.query(&c).await?).unwrap_or(0) > 0)
    }

    /// `CONFIG GET *`，按名称排序。
    pub async fn config_all(&self) -> DbResult<Vec<Variable>> {
        let v = self.query(cmd("CONFIG").arg("GET").arg("*")).await?;
        let mut out: Vec<Variable> = named(v)
            .into_iter()
            .map(|(name, v)| Variable {
                name,
                value: text(v).unwrap_or_default(),
                description: String::new(),
                group: String::new(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub async fn config_set(&self, name: &str, value: &str) -> DbResult<()> {
        self.query(cmd("CONFIG").arg("SET").arg(name).arg(value))
            .await?;
        Ok(())
    }

    pub async fn slowlog(&self, count: u32) -> DbResult<Vec<SlowEntry>> {
        let v = self.query(cmd("SLOWLOG").arg("GET").arg(count)).await?;
        Ok(items(v)
            .into_iter()
            .map(|e| {
                let mut f = items(e).into_iter();
                let mut next = || f.next().unwrap_or(redis::Value::Nil);
                let id = int(&next()).unwrap_or(0);
                let at = int(&next()).unwrap_or(0);
                let duration_us = int(&next()).unwrap_or(0);
                let command = items(next())
                    .into_iter()
                    .filter_map(bytes)
                    .map(|a| split::quote(&a))
                    .collect::<Vec<_>>()
                    .join(" ");
                SlowEntry {
                    id,
                    at,
                    duration_us,
                    command,
                    client: text(next()).unwrap_or_default(),
                    client_name: text(next()).unwrap_or_default(),
                }
            })
            .collect())
    }

    pub async fn slowlog_reset(&self) -> DbResult<()> {
        self.query(cmd("SLOWLOG").arg("RESET")).await?;
        Ok(())
    }

    /// 发布消息，返回收到的客户端数（Cluster 下是连接的节点上的）。
    pub async fn publish(&self, channel: &[u8], message: &[u8]) -> DbResult<u64> {
        Ok(
            int(&self.query(cmd("PUBLISH").arg(channel).arg(message)).await?)
                .unwrap_or(0)
                .max(0) as u64,
        )
    }

    /// 有订阅者的频道（`PUBSUB CHANNELS`）和各自的订阅数（`PUBSUB NUMSUB`），按名称排序，最多 limit 个。
    pub async fn channels(&self, pattern: &str, limit: usize) -> DbResult<Vec<(Bytes, u64)>> {
        let v = self
            .query(cmd("PUBSUB").arg("CHANNELS").arg(if pattern.is_empty() {
                "*"
            } else {
                pattern
            }))
            .await?;
        let mut names: Vec<Vec<u8>> = items(v).into_iter().filter_map(bytes).collect();
        names.sort();
        names.truncate(limit);
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut c = cmd("PUBSUB");
        c.arg("NUMSUB");
        for n in &names {
            c.arg(n.as_slice());
        }
        let counts = super::flat(self.query(&c).await?);
        let mut out = Vec::new();
        let mut it = counts.into_iter();
        while let (Some(n), Some(k)) = (it.next(), it.next()) {
            out.push((
                Bytes(bytes(n).unwrap_or_default()),
                int(&k).unwrap_or(0).max(0) as u64,
            ));
        }
        Ok(out)
    }

    pub async fn cluster_nodes(&self) -> DbResult<Grid> {
        let v = self.query(cmd("CLUSTER").arg("NODES")).await?;
        Ok(parse_cluster_nodes(&text(v).unwrap_or_default()))
    }

    /// 监控面板的采样：`INFO`（默认的几节），Cluster 下在每个主节点上读取后合计。
    pub async fn metrics(&self) -> DbResult<Metrics> {
        let mut m = Metrics::default();
        for v in self.on_masters(&cmd("INFO")).await? {
            m.merge(parse_metrics(&text(v).unwrap_or_default()));
        }
        Ok(m)
    }

    /// `ACL LIST` 的用户（按名称排序）和当前登录的用户（`ACL WHOAMI`）。
    pub async fn acl_users(&self) -> DbResult<(Vec<AclUser>, String)> {
        let v = self.query(cmd("ACL").arg("LIST")).await?;
        let mut users: Vec<AclUser> = items(v)
            .into_iter()
            .filter_map(text)
            .filter_map(|l| parse_acl_user(&l))
            .collect();
        users.sort_by(|a, b| a.name.cmp(&b.name));
        let me = text(self.query(cmd("ACL").arg("WHOAMI")).await?).unwrap_or_default();
        Ok((users, me))
    }

    /// `ACL SETUSER`，Cluster 下在每个主节点上执行（ACL 不在节点间同步）。
    pub async fn acl_setuser(&self, args: &[String]) -> DbResult<()> {
        let mut c = cmd("ACL");
        c.arg("SETUSER");
        for a in args {
            c.arg(a.as_str());
        }
        self.on_masters(&c).await?;
        Ok(())
    }

    pub async fn acl_deluser(&self, name: &str) -> DbResult<()> {
        self.on_masters(cmd("ACL").arg("DELUSER").arg(name)).await?;
        Ok(())
    }

    /// 把当前的用户写进配置：设置了 aclfile 时用 `ACL SAVE`，否则用 `CONFIG REWRITE` 写进 redis.conf。
    pub async fn acl_persist(&self) -> DbResult<()> {
        let v = self.query(cmd("CONFIG").arg("GET").arg("aclfile")).await?;
        let aclfile = named(v)
            .into_iter()
            .find(|(k, _)| k == "aclfile")
            .and_then(|(_, v)| text(v))
            .unwrap_or_default();
        let c = if aclfile.is_empty() {
            cmd("CONFIG").arg("REWRITE").clone()
        } else {
            cmd("ACL").arg("SAVE").clone()
        };
        self.on_masters(&c).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_sections() {
        let v = parse_info_sections(
            "# Server\r\nredis_version:7.2.4\r\n\r\n# Keyspace\r\ndb0:keys=1,expires=0\r\n",
        );
        assert_eq!(v.len(), 2);
        assert_eq!(
            (v[0].group.as_str(), v[0].name.as_str(), v[0].value.as_str()),
            ("Server", "redis_version", "7.2.4")
        );
        assert_eq!(
            (v[1].group.as_str(), v[1].value.as_str()),
            ("Keyspace", "keys=1,expires=0")
        );
    }

    #[test]
    fn client_list() {
        let g = parse_client_list(
            "id=3 addr=127.0.0.1:1 name= cmd=client|list\nid=5 addr=127.0.0.1:2 name=app lib-name=x cmd=get\n",
        );
        assert_eq!(g.columns, ["id", "addr", "name", "cmd", "lib-name"]);
        assert_eq!(g.rows[0][4], None);
        assert_eq!(g.rows[0][2].as_deref(), Some(""));
        assert_eq!(g.rows[1][2].as_deref(), Some("app"));
    }

    #[test]
    fn metrics() {
        let s = "# Server\r\nuptime_in_seconds:100\r\n# Clients\r\nconnected_clients:3\r\n# Memory\r\nused_memory:1024\r\nmaxmemory:0\r\n\
                 # Stats\r\ninstantaneous_ops_per_sec:7\r\nkeyspace_hits:9\r\nkeyspace_misses:1\r\n\
                 # CPU\r\nused_cpu_sys:1.5\r\nused_cpu_user:0.25\r\n# Keyspace\r\ndb2:keys=5,expires=0,avg_ttl=0\r\ndb0:keys=10,expires=1\r\n";
        let mut m = parse_metrics(s);
        assert_eq!(
            (
                m.uptime,
                m.clients,
                m.used_memory,
                m.ops_per_sec,
                m.hits,
                m.misses
            ),
            (100, 3, 1024, 7, 9, 1)
        );
        assert!((m.cpu - 1.75).abs() < 1e-9);
        assert_eq!(m.keys, [(0, 10), (2, 5)]);
        m.merge(parse_metrics("uptime_in_seconds:50\r\nconnected_clients:2\r\ndb0:keys=1,expires=0\r\ndb1:keys=4,expires=0\r\n"));
        assert_eq!((m.uptime, m.clients), (50, 5));
        assert_eq!(m.keys, [(0, 11), (1, 4), (2, 5)]);
    }

    #[test]
    fn acl_user() {
        let u = parse_acl_user("user default on nopass sanitize-payload ~* &* +@all").unwrap();
        assert_eq!(u.name, "default");
        assert!(u.enabled && u.nopass);
        assert_eq!(u.keys, ["~*"]);
        assert_eq!(u.channels, ["&*"]);
        assert_eq!(u.commands, ["+@all"]);
        assert_eq!(u.flags, ["sanitize-payload"]);

        let u = parse_acl_user(
            "user app off #5e88 #a1b2 %R~cache:* resetchannels -@all +get (~tmp:* +set)",
        )
        .unwrap();
        assert!(!u.enabled && !u.nopass);
        assert_eq!(u.passwords, 2);
        assert_eq!(u.keys, ["%R~cache:*"]);
        assert_eq!(u.channels, ["resetchannels"]);
        assert_eq!(u.commands, ["-@all", "+get"]);
        assert_eq!(u.selectors, ["~tmp:* +set"]);
        assert_eq!(u.hashes, ["5e88", "a1b2"]);
        assert!(parse_acl_user("bad line").is_none());
    }

    #[test]
    fn acl_setuser() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let hash = "a".repeat(64);
        let e = AclEdit {
            name: "app".into(),
            enabled: true,
            hashes: vec![hash.clone()],
            passwords: s(&["p w", ""]),
            keys: s(&["~app:*", " %R~cache:* "]),
            channels: s(&["&news"]),
            commands: s(&["+@read", "-keys"]),
            selectors: s(&["~tmp:* +set"]),
            flags: s(&["sanitize-payload"]),
            ..AclEdit::default()
        };
        let new = AclLevel::of(7, "Redis 7.2.4");
        assert!(
            AclLevel::of(6, "Redis 6.2.14").channels && !AclLevel::of(6, "Redis 6.2.14").selectors
        );
        assert_eq!(
            acl_setuser_args(&e, new, false).unwrap(),
            s(&[
                "app",
                "on",
                "resetpass",
                &format!("#{hash}"),
                ">p w",
                "resetkeys",
                "~app:*",
                "%R~cache:*",
                "resetchannels",
                "&news",
                "-@all",
                "+@read",
                "-keys",
                "clearselectors",
                "(~tmp:* +set)",
                "sanitize-payload",
            ])
        );
        assert!(
            acl_setuser_args(&e, new, true)
                .unwrap()
                .contains(&">******".to_string())
        );
        let nopass = AclEdit {
            nopass: true,
            enabled: false,
            ..e.clone()
        };
        assert_eq!(
            acl_setuser_args(&nopass, new, false).unwrap()[1..4],
            s(&["off", "resetpass", "nopass"])
        );

        let old = AclLevel::of(6, "Redis 6.0.9");
        assert!(acl_setuser_args(&e, old, false).is_err());
        let plain = AclEdit {
            channels: vec![],
            selectors: vec![],
            ..e.clone()
        };
        let a = acl_setuser_args(&plain, old, false).unwrap();
        assert!(
            !a.iter()
                .any(|x| x == "resetchannels" || x == "clearselectors"),
            "{a:?}"
        );

        for bad in [
            AclEdit {
                keys: s(&["app:*"]),
                ..plain.clone()
            },
            AclEdit {
                commands: s(&["+get >x"]),
                ..plain.clone()
            },
            AclEdit {
                hashes: s(&["zz"]),
                ..plain.clone()
            },
            AclEdit {
                name: "a b".into(),
                ..plain.clone()
            },
            AclEdit {
                selectors: s(&["~a) (+get"]),
                ..e.clone()
            },
        ] {
            assert!(acl_setuser_args(&bad, new, false).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cluster_nodes() {
        let g = parse_cluster_nodes(
            "a1 127.0.0.1:7000@17000 myself,master - 0 0 1 connected 0-5460\n\
             b2 127.0.0.1:7003@17003 slave a1 0 1700000000000 1 connected\n",
        );
        assert_eq!(g.rows[0][3].as_deref(), Some(""));
        assert_eq!(g.rows[0][8].as_deref(), Some("0-5460"));
        assert_eq!(g.rows[1][3].as_deref(), Some("a1"));
        assert_eq!(g.rows[1][8].as_deref(), Some(""));
    }
}
