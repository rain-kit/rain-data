//! Amazon OpenSearch Service 的 IAM 认证：按 AWS Signature Version 4 给每个请求签名。
//!
//! 路径按非 S3 服务的规则再编码一次（请求里已经编码过一次），查询参数解码后按名称和值排序重新编码。

use chrono::{DateTime, Utc};
use reqwest::Url;
use ring::{digest, hmac};

/// Amazon OpenSearch Service（含 Elasticsearch 域）签名用的服务名。
pub const SERVICE: &str = "es";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key: String,
    pub secret_key: String,
    /// 临时凭证的会话令牌，长期凭证为空。
    pub session_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsSigner {
    pub creds: AwsCredentials,
    pub region: String,
    pub service: String,
}

impl AwsSigner {
    /// 要加到请求上的头：x-amz-date、x-amz-content-sha256、x-amz-security-token（有会话令牌时）和 authorization。
    /// Host 按地址算出，和 HTTP 客户端发出的一致：默认端口不写。
    pub fn sign(
        &self,
        method: &str,
        url: &Url,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Vec<(&'static str, String)> {
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let payload = hex(digest::digest(&digest::SHA256, body).as_ref());
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let mut signed = vec![
            ("host", host),
            ("x-amz-content-sha256", payload.clone()),
            ("x-amz-date", amz_date.clone()),
        ];
        if !self.creds.session_token.is_empty() {
            signed.push(("x-amz-security-token", self.creds.session_token.clone()));
        }
        let auth = self.authorization(
            method,
            &canonical_uri(url.path()),
            &canonical_query(url),
            &signed,
            &payload,
            &amz_date,
        );
        let mut out: Vec<_> = signed.into_iter().filter(|(k, _)| *k != "host").collect();
        out.push(("authorization", auth));
        out
    }

    /// headers 按名称排好序，名称是小写。
    fn authorization(
        &self,
        method: &str,
        uri: &str,
        query: &str,
        headers: &[(&str, String)],
        payload: &str,
        amz_date: &str,
    ) -> String {
        let date = &amz_date[..8];
        let names = headers
            .iter()
            .map(|(k, _)| *k)
            .collect::<Vec<_>>()
            .join(";");
        let canonical_headers: String = headers
            .iter()
            .map(|(k, v)| format!("{k}:{}\n", collapse_spaces(v)))
            .collect();
        let request = format!("{method}\n{uri}\n{query}\n{canonical_headers}\n{names}\n{payload}");
        let scope = format!("{date}/{}/{}/aws4_request", self.region, self.service);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(digest::digest(&digest::SHA256, request.as_bytes()).as_ref())
        );
        let mac = |key: &[u8], data: &str| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
                .as_ref()
                .to_vec()
        };
        let k = mac(format!("AWS4{}", self.creds.secret_key).as_bytes(), date);
        let k = mac(&k, &self.region);
        let k = mac(&k, &self.service);
        let k = mac(&k, "aws4_request");
        let signature = hex(&mac(&k, &to_sign));
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            self.creds.access_key
        )
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn collapse_spaces(v: &str) -> String {
    v.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 除 `A-Z a-z 0-9 - _ . ~` 以外都编码成 %XX；keep_slash 时保留 /。
fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn canonical_uri(path: &str) -> String {
    if path.is_empty() {
        "/".to_string()
    } else {
        uri_encode(path, true)
    }
}

fn canonical_query(url: &Url) -> String {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (uri_encode(&k, false), uri_encode(&v, false)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// 从终端节点地址识别区域：`search-x.us-east-1.es.amazonaws.com`、`vpc-x.cn-north-1.es.amazonaws.com.cn`、
/// `search-x.aos.us-east-1.on.aws`。自定义域名识别不出。
pub fn region_from_host(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    let region = if labels.ends_with(&["es", "amazonaws", "com"]) && n >= 4 {
        labels[n - 4]
    } else if labels.ends_with(&["es", "amazonaws", "com", "cn"]) && n >= 5 {
        labels[n - 5]
    } else if labels.ends_with(&["on", "aws"]) && n >= 4 && labels[n - 4] == "aos" {
        labels[n - 3]
    } else {
        return None;
    };
    let ok = region.contains('-')
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then(|| region.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// AWS SigV4 测试套件的凭证和时间。
    fn suite() -> (AwsSigner, String) {
        let s = AwsSigner {
            creds: AwsCredentials {
                access_key: "AKIDEXAMPLE".into(),
                secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
                session_token: String::new(),
            },
            region: "us-east-1".into(),
            service: "service".into(),
        };
        (s, "20150830T123600Z".into())
    }

    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn signing_suite() {
        let (s, date) = suite();
        let headers = [
            ("host", "example.amazonaws.com".to_string()),
            ("x-amz-date", date.clone()),
        ];
        let sig = |method: &str, query: &str| {
            s.authorization(method, "/", query, &headers, EMPTY_SHA256, &date)
                .rsplit("Signature=")
                .next()
                .unwrap()
                .to_string()
        };
        // get-vanilla
        assert_eq!(
            sig("GET", ""),
            "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        // post-vanilla
        assert_eq!(
            sig("POST", ""),
            "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"
        );
        let url = Url::parse("https://example.amazonaws.com/?Param2=value2&Param1=value1").unwrap();
        // get-vanilla-query-order-key-case
        assert_eq!(
            sig("GET", &canonical_query(&url)),
            "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        );
        assert_eq!(
            s.authorization("GET", "/", "", &headers, EMPTY_SHA256, &date),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn signed_headers() {
        let (mut s, _) = suite();
        s.creds.session_token = "tok".into();
        let now = Utc.with_ymd_and_hms(2015, 8, 30, 12, 36, 0).unwrap();
        let url = Url::parse("https://search-x.us-east-1.es.amazonaws.com/logs/_search").unwrap();
        let h = s.sign("POST", &url, b"{}", now);
        let get = |k: &str| h.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("x-amz-date"), Some("20150830T123600Z"));
        assert_eq!(get("x-amz-security-token"), Some("tok"));
        assert_eq!(
            get("x-amz-content-sha256"),
            Some("44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a")
        );
        assert!(
            get("authorization").unwrap().contains(
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token,"
            )
        );
        assert_eq!(get("host"), None);
    }

    #[test]
    fn canonical_parts() {
        // 地址里已经编码过一次，再编码一次。
        assert_eq!(
            canonical_uri("/a%20b/_doc/%E4%B8%AD"),
            "/a%2520b/_doc/%25E4%25B8%25AD"
        );
        assert_eq!(canonical_uri("/logs-*,x/_search"), "/logs-%2A%2Cx/_search");
        assert_eq!(canonical_uri(""), "/");
        let url = Url::parse("https://h/_cat/indices?v&s=index:desc&h=a%20b").unwrap();
        assert_eq!(canonical_query(&url), "h=a%20b&s=index%3Adesc&v=");
    }

    #[test]
    fn regions() {
        let r = |h: &str| region_from_host(h);
        assert_eq!(
            r("search-logs-abc123.us-east-1.es.amazonaws.com").as_deref(),
            Some("us-east-1")
        );
        assert_eq!(
            r("vpc-logs-abc.cn-north-1.es.amazonaws.com.cn").as_deref(),
            Some("cn-north-1")
        );
        assert_eq!(
            r("search-logs-abc.aos.eu-west-3.on.aws").as_deref(),
            Some("eu-west-3")
        );
        assert_eq!(
            r("SEARCH-X.AP-SOUTHEAST-1.ES.AMAZONAWS.COM.").as_deref(),
            Some("ap-southeast-1")
        );
        assert_eq!(r("es.example.com"), None);
        assert_eq!(r("es.amazonaws.com"), None);
        assert_eq!(r("10.0.0.1"), None);
    }
}
