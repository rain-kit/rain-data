//! 连接描述符：拼写、解析（`tnsnames.ora` 或粘贴的文本），以及经隧道、代理连接时改写地址。

use std::path::Path;

use crate::core::db::{OracleOptions, SslConfig, SslMode};

/// `IFILE` 最多嵌套的层数。
const MAX_INCLUDE: usize = 5;
const DEFAULT_PORT: u16 = 1521;

/// 描述符里的一项：`(名称=文本)` 或 `(名称=(…)(…))`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub value: NodeValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeValue {
    Text(String),
    List(Vec<Node>),
}

/// 描述符里的一个监听地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
    /// TCPS。
    pub tls: bool,
}

/// 经隧道或代理时，一个地址对应的本机转发端口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub host: String,
    pub port: u16,
    pub local: u16,
}

impl Node {
    fn text(name: &str, value: impl Into<String>) -> Node {
        Node {
            name: name.into(),
            value: NodeValue::Text(value.into()),
        }
    }

    fn list(name: &str, items: Vec<Node>) -> Node {
        Node {
            name: name.into(),
            value: NodeValue::List(items),
        }
    }

    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    fn items(&self) -> &[Node] {
        match &self.value {
            NodeValue::List(l) => l,
            NodeValue::Text(_) => &[],
        }
    }

    fn items_mut(&mut self) -> Option<&mut Vec<Node>> {
        match &mut self.value {
            NodeValue::List(l) => Some(l),
            NodeValue::Text(_) => None,
        }
    }

    /// 直接下级里的文本值。
    fn get(&self, name: &str) -> Option<&str> {
        self.items().iter().find_map(|n| match &n.value {
            NodeValue::Text(t) if n.is(name) => Some(t.as_str()),
            _ => None,
        })
    }

    fn remove(&mut self, name: &str) {
        if let Some(l) = self.items_mut() {
            l.retain(|n| !n.is(name));
        }
    }

    fn set(&mut self, name: &str, value: impl Into<String>) {
        self.remove(name);
        if let Some(l) = self.items_mut() {
            l.push(Node::text(name, value));
        }
    }

    /// 自己和所有下级里叫这个名称的项。
    fn find<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        if self.is(name) {
            out.push(self);
        }
        for n in self.items() {
            n.find(name, out);
        }
    }

    fn each_mut(&mut self, name: &str, f: &mut dyn FnMut(&mut Node)) {
        if self.is(name) {
            f(self);
        }
        for n in self.items_mut().into_iter().flatten() {
            n.each_mut(name, f);
        }
    }

    fn write(&self, out: &mut String) {
        out.push('(');
        out.push_str(&self.name);
        out.push('=');
        match &self.value {
            NodeValue::List(l) => l.iter().for_each(|n| n.write(out)),
            NodeValue::Text(t) => {
                let plain = !t.is_empty()
                    && !t
                        .chars()
                        .any(|c| matches!(c, '(' | ')' | '=' | ',' | '#' | '\'') || c == ' ');
                if plain {
                    out.push_str(t);
                } else {
                    out.push('"');
                    out.push_str(t);
                    out.push('"');
                }
            }
        }
        out.push(')');
    }

    fn address(&self) -> Option<Address> {
        let host = self.get("HOST")?.to_string();
        Some(Address {
            port: match self.get("PORT") {
                Some(p) => p.parse().ok().filter(|p| *p > 0)?,
                None => DEFAULT_PORT,
            },
            tls: self
                .get("PROTOCOL")
                .is_some_and(|p| p.eq_ignore_ascii_case("TCPS")),
            host,
        })
        .filter(|a| !a.host.is_empty())
    }
}

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    /// 跳过空白和注释。
    fn skip(&mut self) {
        loop {
            self.rest = self.rest.trim_start();
            if !self.rest.starts_with('#') {
                return;
            }
            self.rest = self.rest.split_once('\n').map_or("", |(_, r)| r);
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip();
        match self.rest.strip_prefix(c) {
            Some(r) => {
                self.rest = r;
                true
            }
            None => false,
        }
    }

    /// 读到 stop 里的字符为止。引号里的内容原样保留，不含引号。
    fn word(&mut self, stop: &[char]) -> Option<String> {
        self.skip();
        for q in ['"', '\''] {
            if let Some(r) = self.rest.strip_prefix(q) {
                let (text, rest) = r.split_once(q)?;
                self.rest = rest;
                return Some(text.to_string());
            }
        }
        let end = self
            .rest
            .find(|c: char| stop.contains(&c) || c == '#')
            .unwrap_or(self.rest.len());
        let (text, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// `(名称=…)`，开头的括号还没读。
    fn node(&mut self, depth: usize) -> Option<Node> {
        if depth > 32 || !self.eat('(') {
            return None;
        }
        let name = self.word(&['=', '(', ')'])?;
        if name.is_empty() || !self.eat('=') {
            return None;
        }
        self.skip();
        let value = if self.rest.starts_with('(') {
            let mut items = Vec::new();
            while !self.eat(')') {
                items.push(self.node(depth + 1)?);
            }
            NodeValue::List(items)
        } else {
            let text = self.word(&['(', ')'])?;
            if !self.eat(')') {
                return None;
            }
            NodeValue::Text(text)
        };
        Some(Node { name, value })
    }
}

/// 一个解析好的连接描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor(Node);

impl Descriptor {
    /// 解析 `(DESCRIPTION=…)`，前面可以带 `别名 =`。至少要有一个能用的地址。
    pub fn parse(text: &str) -> Option<Self> {
        let mut p = Parser { rest: text };
        p.skip();
        if !p.rest.starts_with('(') {
            p.word(&['=', '('])?;
            if !p.eat('=') {
                return None;
            }
        }
        let node = p.node(0)?;
        p.skip();
        let d = Descriptor(node);
        let root = d.0.is("DESCRIPTION") || d.0.is("DESCRIPTION_LIST");
        (p.rest.is_empty() && root && !d.addresses().is_empty()).then_some(d)
    }

    fn build(host: &str, port: u16, tls: bool, service: &str, sid: bool) -> Self {
        Descriptor(Node::list(
            "DESCRIPTION",
            vec![
                Node::list(
                    "ADDRESS",
                    vec![
                        Node::text("PROTOCOL", if tls { "TCPS" } else { "TCP" }),
                        Node::text("HOST", host),
                        Node::text("PORT", port.to_string()),
                    ],
                ),
                Node::list(
                    "CONNECT_DATA",
                    vec![Node::text(
                        if sid { "SID" } else { "SERVICE_NAME" },
                        service,
                    )],
                ),
            ],
        ))
    }

    /// 按出现的顺序，不重复。
    pub fn addresses(&self) -> Vec<Address> {
        let mut nodes = Vec::new();
        self.0.find("ADDRESS", &mut nodes);
        let mut out = Vec::new();
        for a in nodes.into_iter().filter_map(Node::address) {
            if !out.contains(&a) {
                out.push(a);
            }
        }
        out
    }

    /// 服务名或 SID（第二项为 true 时是 SID）。
    pub fn service(&self) -> Option<(String, bool)> {
        let mut nodes = Vec::new();
        self.0.find("CONNECT_DATA", &mut nodes);
        nodes.iter().find_map(|n| {
            n.get("SERVICE_NAME")
                .map(|s| (s.to_string(), false))
                .or_else(|| n.get("SID").map(|s| (s.to_string(), true)))
        })
    }

    /// 换成另一个服务名，地址和其他设置不变。
    pub fn set_service(&mut self, service: &str) {
        self.0.each_mut("CONNECT_DATA", &mut |n| {
            n.remove("SID");
            // 指定的实例可能没有这个服务。
            n.remove("INSTANCE_NAME");
            n.set("SERVICE_NAME", service);
        });
    }

    pub fn tls(&self) -> bool {
        self.addresses().iter().any(|a| a.tls)
    }

    fn security(&self, name: &str) -> Option<String> {
        let mut nodes = Vec::new();
        self.0.find("SECURITY", &mut nodes);
        nodes
            .iter()
            .find_map(|n| n.get(name))
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    }

    /// 描述里没有要求核对服务器名称时返回 false。
    pub fn dn_match(&self) -> bool {
        !self
            .security("SSL_SERVER_DN_MATCH")
            .is_some_and(|v| ["NO", "OFF", "FALSE"].contains(&v.to_ascii_uppercase().as_str()))
    }

    /// 描述里写的钱包目录；`SYSTEM` 表示系统信任的证书，不算。
    pub fn wallet_dir(&self) -> Option<String> {
        ["WALLET_LOCATION", "MY_WALLET_DIRECTORY"]
            .into_iter()
            .find_map(|n| self.security(n))
            .filter(|d| !d.eq_ignore_ascii_case("SYSTEM"))
    }

    /// 每个 DESCRIPTION 里加上连接超时，已经写了的不改。
    fn timeout(&mut self, secs: u64) {
        self.0.each_mut("DESCRIPTION", &mut |d| {
            if d.get("TRANSPORT_CONNECT_TIMEOUT").is_none()
                && let Some(l) = d.items_mut()
            {
                l.insert(0, Node::text("TRANSPORT_CONNECT_TIMEOUT", secs.to_string()));
            }
        });
    }

    fn set_security(&mut self, ssl: &SslConfig, cert_dn: &str, wallet: Option<&str>) {
        self.0.each_mut("DESCRIPTION", &mut |d| {
            if !d.items().iter().any(|n| n.is("SECURITY"))
                && let Some(l) = d.items_mut()
            {
                l.push(Node::list("SECURITY", Vec::new()));
            }
            d.each_mut("SECURITY", &mut |s| {
                let full = ssl.mode == SslMode::VerifyFull;
                s.set("SSL_SERVER_DN_MATCH", if full { "YES" } else { "NO" });
                if !full {
                    s.remove("SSL_SERVER_CERT_DN");
                } else if !cert_dn.is_empty() {
                    s.set("SSL_SERVER_CERT_DN", cert_dn);
                }
                if let Some(w) = wallet {
                    s.remove("WALLET_LOCATION");
                    // 21c 以前的客户端库只认这个名称，新版两个都认。
                    s.set("MY_WALLET_DIRECTORY", w);
                }
            });
        });
    }

    /// 地址改成本机的转发端口。TCPS 按 HTTP 代理的方式连接转发端口，客户端仍然用真实的主机名核对证书；
    /// proxy 为 false（客户端库不支持）时直接连接转发端口。
    fn reroute(&mut self, routes: &[Route], proxy: bool) {
        self.0.each_mut("ADDRESS", &mut |n| {
            let Some(a) = n.address() else { return };
            let Some(r) = routes.iter().find(|r| r.host == a.host && r.port == a.port) else {
                return;
            };
            n.remove("HTTPS_PROXY");
            n.remove("HTTPS_PROXY_PORT");
            if a.tls && proxy {
                if let Some(l) = n.items_mut() {
                    l.insert(0, Node::text("HTTPS_PROXY_PORT", r.local.to_string()));
                    l.insert(0, Node::text("HTTPS_PROXY", "127.0.0.1"));
                }
            } else {
                n.set("HOST", "127.0.0.1");
                n.set("PORT", r.local.to_string());
            }
        });
    }
}

impl std::fmt::Display for Descriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = String::new();
        self.0.write(&mut s);
        f.write_str(&s)
    }
}

/// 连接用的描述：填了连接描述时用它，否则由主机、端口和服务名拼成。
pub fn target(host: &str, port: u16, o: &OracleOptions, ssl: &SslConfig) -> Option<Descriptor> {
    if o.descriptor.is_empty() {
        let tls = ssl.mode.verify();
        Some(Descriptor::build(host, port, tls, &o.service, o.sid))
    } else {
        Descriptor::parse(&o.descriptor)
    }
}

/// 交给客户端库的文本。client 是客户端库的主版本号。
pub fn dsn(
    mut d: Descriptor,
    o: &OracleOptions,
    ssl: &SslConfig,
    wallet: Option<&str>,
    routes: &[Route],
    timeout: u64,
    client: u32,
) -> String {
    d.timeout(timeout);
    if d.tls() {
        d.set_security(ssl, &o.cert_dn, wallet);
    }
    if !routes.is_empty() {
        d.reroute(routes, client >= 18);
    }
    d.to_string()
}

/// 解析简写的地址：`//主机:端口/服务名`、`主机:端口:SID`、`tcps://…`，或者完整的连接描述。
/// 返回主机、端口、服务名、是不是 SID、是不是 TCPS。
pub fn parse_easy(s: &str) -> Option<(String, u16, String, bool, bool)> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    let tls = lower.starts_with("tcps:");
    let s = if tls || lower.starts_with("tcp:") {
        s.split_once(':')?.1
    } else {
        s
    };
    let s = s.trim_start_matches('/').split('?').next()?;
    let (addr, service, sid) = match s.split_once('/') {
        Some((a, svc)) => (a, svc.split([':', '/']).next()?, false),
        None => match s.rsplit_once(':') {
            Some((a, sid)) if a.contains(':') && !s.ends_with(']') => (a, sid, true),
            _ => (s, "", false),
        },
    };
    let (host, port) = crate::model::parse_addr(
        addr.split(',').next()?,
        if tls { 2484 } else { DEFAULT_PORT },
    )?;
    Some((host, port, service.to_string(), sid, tls))
}

/// 按别名找连接描述。dir 是 `tnsnames.ora` 所在的目录或客户端的安装目录，没有时再看环境变量指定的位置。
/// 别名没写域名时，也匹配带域名的（`orcl` 找到 `orcl.world`）。
pub fn resolve_alias(alias: &str, dir: &str) -> Option<String> {
    let env = |k: &str| std::env::var_os(k).map(std::path::PathBuf::from);
    let dirs = [
        (!dir.is_empty()).then(|| crate::util::expand_home(dir)),
        env("TNS_ADMIN"),
        env("ORACLE_HOME"),
    ];
    let files = dirs.into_iter().flatten().flat_map(|d| {
        [
            d.join("tnsnames.ora"),
            d.join("network/admin/tnsnames.ora"),
            d,
        ]
    });
    files.filter(|f| f.is_file()).find_map(|f| {
        let list = tnsnames(&f).ok()?;
        let same = |n: &str| n.eq_ignore_ascii_case(alias);
        list.iter()
            .find(|(n, _)| same(n))
            .or_else(|| {
                list.iter()
                    .find(|(n, _)| n.split_once('.').is_some_and(|(n, _)| same(n)))
            })
            .map(|(_, d)| d.clone())
    })
}

/// 读取 `tnsnames.ora`：别名和连接描述的原文，按文件里的顺序。同名的以后面的为准，解析不了的跳过。
pub fn tnsnames(path: &Path) -> std::io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    include(path, 0, &mut out)?;
    Ok(out)
}

fn include(path: &Path, depth: usize, out: &mut Vec<(String, String)>) -> std::io::Result<()> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = String::from_utf8_lossy(bytes);
    let mut p = Parser { rest: &text };
    loop {
        p.skip();
        if p.rest.is_empty() {
            return Ok(());
        }
        let names = p.word(&['=', '(', '\n']).unwrap_or_default();
        if !p.eat('=') {
            // 不认识的内容，从下一行继续。
            p.rest = p.rest.split_once('\n').map_or("", |(_, r)| r);
            continue;
        }
        if names.eq_ignore_ascii_case("IFILE") {
            let file = p.word(&['\n']).unwrap_or_default();
            if depth < MAX_INCLUDE {
                let file = path.parent().unwrap_or(Path::new("")).join(file);
                // 引用的文件读不出来时，其余的别名仍然可以用。
                let _ = include(&file, depth + 1, out);
            }
            continue;
        }
        p.skip();
        let start = p.rest;
        if p.node(0).is_none() {
            p.rest = start.split_once('\n').map_or("", |(_, r)| r);
            continue;
        }
        let body = start[..start.len() - p.rest.len()].trim();
        if Descriptor::parse(body).is_none() {
            continue;
        }
        for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            let item = (name.to_string(), body.to_string());
            match out.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                Some(old) => *old = item,
                None => out.push(item),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssl(mode: SslMode) -> SslConfig {
        SslConfig {
            mode,
            ..Default::default()
        }
    }

    #[test]
    fn plain() {
        let mut o = OracleOptions {
            service: "ORCL".into(),
            ..Default::default()
        };
        let off = ssl(SslMode::Disable);
        let make = |o: &OracleOptions, s: &SslConfig, w, r: &[Route], v| {
            dsn(target("db", 1521, o, s).unwrap(), o, s, w, r, 10, v)
        };
        assert_eq!(
            make(&o, &off, None, &[], 23),
            "(DESCRIPTION=(TRANSPORT_CONNECT_TIMEOUT=10)(ADDRESS=(PROTOCOL=TCP)(HOST=db)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=ORCL)))"
        );
        o.sid = true;
        let route = [Route {
            host: "db".into(),
            port: 1521,
            local: 9000,
        }];
        assert_eq!(
            make(&o, &off, None, &route, 23),
            "(DESCRIPTION=(TRANSPORT_CONNECT_TIMEOUT=10)(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT=9000))(CONNECT_DATA=(SID=ORCL)))"
        );
        o.cert_dn = "CN=db, O=X".into();
        let full = ssl(SslMode::VerifyFull);
        assert_eq!(
            make(&o, &full, Some("C:/my wallet"), &route, 23),
            "(DESCRIPTION=(TRANSPORT_CONNECT_TIMEOUT=10)(ADDRESS=(HTTPS_PROXY=127.0.0.1)(HTTPS_PROXY_PORT=9000)(PROTOCOL=TCPS)(HOST=db)(PORT=1521))(CONNECT_DATA=(SID=ORCL))(SECURITY=(SSL_SERVER_DN_MATCH=YES)(SSL_SERVER_CERT_DN=\"CN=db, O=X\")(MY_WALLET_DIRECTORY=\"C:/my wallet\")))"
        );
        // 老的客户端库不能经代理，直接连接转发端口。
        let s = make(&o, &ssl(SslMode::VerifyCa), None, &route, 12);
        assert!(s.contains("(HOST=127.0.0.1)(PORT=9000)") && s.contains("DN_MATCH=NO"));
        assert!(!s.contains("CERT_DN") && !s.contains("HTTPS_PROXY"));
    }

    #[test]
    fn descriptors() {
        let text = "prod.world =
  (DESCRIPTION = # 主库
    (retry_count=3)
    (ADDRESS_LIST =
      (LOAD_BALANCE = off)
      (address = (protocol = tcps)(port = 1522)(host = a.example.com))
      (ADDRESS = (PROTOCOL = TCP)(HOST = b)(PORT = 1521)))
    (CONNECT_DATA = (SERVER = DEDICATED)(service_name = app.world))
    (security = (ssl_server_dn_match = no)(WALLET_LOCATION = \"C:\\w (1)\")))";
        let d = Descriptor::parse(text).unwrap();
        let addr = |host: &str, port, tls| Address {
            host: host.into(),
            port,
            tls,
        };
        assert_eq!(
            d.addresses(),
            [addr("a.example.com", 1522, true), addr("b", 1521, false)]
        );
        assert_eq!(d.service(), Some(("app.world".into(), false)));
        assert!(d.tls() && !d.dn_match());
        assert_eq!(d.wallet_dir().as_deref(), Some("C:\\w (1)"));
        // 写出来再解析，内容不变。
        assert_eq!(Descriptor::parse(&d.to_string()), Some(d.clone()));

        let routes =
            [("a.example.com", 1522, 7001), ("b", 1521, 7002)].map(|(h, port, local)| Route {
                host: h.into(),
                port,
                local,
            });
        let s = dsn(
            d,
            &OracleOptions::default(),
            &ssl(SslMode::VerifyFull),
            Some("/w"),
            &routes,
            5,
            23,
        );
        assert!(s.contains("(HTTPS_PROXY=127.0.0.1)(HTTPS_PROXY_PORT=7001)(protocol=tcps)(port=1522)(host=a.example.com)"), "{s}");
        assert!(s.contains("(HOST=127.0.0.1)(PORT=7002)"), "{s}");
        assert!(
            s.contains("(SSL_SERVER_DN_MATCH=YES)(MY_WALLET_DIRECTORY=/w)"),
            "{s}"
        );
        assert!(!s.contains("WALLET_LOCATION"));

        for bad in [
            "",
            "x",
            "(DESCRIPTION=",
            "(DESCRIPTION=(ADDRESS=(HOST=a)(PORT=x)))",
            "(DESCRIPTION=(CONNECT_DATA=(SID=a)))",
            "(DESCRIPTION=(ADDRESS=(HOST=a)))(x=1)",
            "(ADDRESS=(HOST=a)(PORT=1))",
        ] {
            assert!(Descriptor::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn easy() {
        let p = |s: &str| parse_easy(s).unwrap();
        assert_eq!(
            p("//db:1522/app"),
            ("db".into(), 1522, "app".into(), false, false)
        );
        assert_eq!(p("db/app"), ("db".into(), 1521, "app".into(), false, false));
        assert_eq!(
            p("db:1521:ORCL"),
            ("db".into(), 1521, "ORCL".into(), true, false)
        );
        assert_eq!(
            p("tcps://db/app:dedicated?wallet_location=/w"),
            ("db".into(), 2484, "app".into(), false, true)
        );
        assert_eq!(
            p("[::1]:1521/x"),
            ("::1".into(), 1521, "x".into(), false, false)
        );
    }

    #[test]
    fn names_file() {
        let dir = std::env::temp_dir().join(format!("rain-tns-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let one = "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h1)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s1)))";
        std::fs::write(
            dir.join("tnsnames.ora"),
            format!(
                "\u{feff}# 注释 = (x\r\nIFILE = more.ora\r\nIFILE=missing.ora\r\nA, B =\r\n  {one}\r\n\r\nLISTENER = (ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1))\r\nbroken = (DESCRIPTION=\r\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("more.ora"),
            format!("c={one}\na = {}", one.replace("h1", "old")),
        )
        .unwrap();
        let list = tnsnames(&dir.join("tnsnames.ora")).unwrap();
        let path = dir.display().to_string();
        assert_eq!(resolve_alias("b", &path).as_deref(), Some(one));
        assert_eq!(resolve_alias("none", &path), None);
        std::fs::remove_dir_all(&dir).unwrap();
        let names: Vec<&str> = list.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["c", "A", "B"]);
        assert!(list.iter().all(|(_, d)| d == one));
    }
}
