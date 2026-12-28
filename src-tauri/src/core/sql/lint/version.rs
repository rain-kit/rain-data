//! 版本规则：sqlparser 不知道服务器版本，解析通过后再查当前版本不支持的写法。

use super::token::{Scan, T};
use super::{Diag, Severity, cte_list};
use crate::core::db::DbKind;
use crate::i18n::Msg;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Product {
    MySql,
    MariaDb,
    Postgres,
    Mssql,
}

impl Product {
    fn name(self) -> &'static str {
        match self {
            Product::MySql => "MySQL",
            Product::MariaDb => "MariaDB",
            Product::Postgres => "PostgreSQL",
            Product::Mssql => "SQL Server",
        }
    }
}

/// 版本号。补丁号不知道时（如 Aurora 的 `8.0.mysql_aurora.3.05`）为 None，同一个小版本内的规则不判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ver {
    major: u32,
    minor: u32,
    patch: Option<u32>,
}

impl Ver {
    const fn new(major: u32, minor: u32, patch: u32) -> Ver {
        Ver {
            major,
            minor,
            patch: Some(patch),
        }
    }

    /// 至少是 req；补丁号不知道且大小版本相同时算满足。
    fn at_least(self, req: Ver) -> bool {
        match (self.major, self.minor).cmp(&(req.major, req.minor)) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => self.patch.is_none_or(|p| p >= req.patch.unwrap_or(0)),
        }
    }

    /// PostgreSQL 10 起只显示大版本，更早的版本补丁号为 0 时省略。
    fn show(self, product: Product) -> String {
        let (major, minor) = (self.major, self.minor);
        match (product, self.patch) {
            // 用产品的年份，内部版本号很少有人认得。
            (Product::Mssql, _) => match major {
                11 => "2012".into(),
                12 => "2014".into(),
                13 => "2016".into(),
                14 => "2017".into(),
                15 => "2019".into(),
                16 => "2022".into(),
                17 => "2025".into(),
                _ => format!("{major}.{minor}"),
            },
            (Product::Postgres, _) if major >= 10 => major.to_string(),
            (Product::Postgres, Some(0) | None) | (_, None) => format!("{major}.{minor}"),
            (_, Some(p)) => format!("{major}.{minor}.{p}"),
        }
    }
}

/// 版本字符串开头的 major.minor[.patch]，没写小版本和补丁号时为 0；补丁号位置不是数字时为 None。
fn parse_ver(s: &str) -> Option<Ver> {
    let num = |s: &str| {
        let d = s.bytes().take_while(u8::is_ascii_digit).count();
        (s[..d].parse::<u32>().ok(), d)
    };
    let (major, n) = num(s);
    let major = major?;
    let Some(r) = s[n..].strip_prefix('.') else {
        return Some(Ver::new(major, 0, 0));
    };
    let (minor, n) = num(r);
    let patch = match r[n..].strip_prefix('.') {
        Some(p) => num(p).0,
        None => Some(0),
    };
    Some(Ver {
        major,
        minor: minor.unwrap_or(0),
        patch,
    })
}

/// 兼容 MySQL 或 PostgreSQL 协议、但版本号和实际语法对不上的产品，不检查版本。
const OTHER_PRODUCTS: &[&str] = &[
    "tidb",
    "oceanbase",
    "polardb",
    "doris",
    "starrocks",
    "singlestore",
    "memsql",
    "vitess",
    "greatdb",
    "matrixone",
    "databend",
    "clickhouse",
    "manticore",
    "sphinx",
    "proxysql",
    "redshift",
    "greenplum",
    "cockroach",
    "yugabyte",
    "opengauss",
    "gaussdb",
    "kingbase",
    "highgo",
    "vastbase",
    "materialize",
    "risingwave",
    "questdb",
    "crate",
];

/// 从版本字符串识别产品和版本，认不出时返回 None。
pub(crate) fn detect(kind: DbKind, version: &str) -> Option<(Product, Ver)> {
    let lower = version.to_ascii_lowercase();
    if OTHER_PRODUCTS.iter().any(|p| lower.contains(p)) {
        return None;
    }
    match kind {
        DbKind::Mysql if lower.contains("mariadb") => {
            let v = version
                .trim()
                .strip_prefix("5.5.5-")
                .unwrap_or(version.trim());
            Some((Product::MariaDb, parse_ver(v)?))
        }
        DbKind::Mysql => {
            let v = parse_ver(version.trim())?;
            (5..=9).contains(&v.major).then_some((Product::MySql, v))
        }
        DbKind::Postgres => {
            let v = version.trim();
            let v = v.strip_prefix("PostgreSQL ").unwrap_or(v);
            let mut ver = parse_ver(v)?;
            if ver.major >= 10 {
                ver.patch = Some(0);
            }
            Some((Product::Postgres, ver))
        }
        // Azure 总是最新的。
        DbKind::Mssql if version.starts_with("Azure") => Some((Product::Mssql, Ver::new(99, 0, 0))),
        DbKind::Mssql => Some((Product::Mssql, parse_ver(version.trim())?)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    Cte,
    RecursiveCte,
    Window,
    Lateral,
    JsonTable,
    SetOp,
    ValuesRow,
    Returning,
    FullOuterJoin,
    OnConflict,
    OnDuplicate,
    Ilike,
    DoubleColon,
    Fetch,
    WithTies,
    Limit,
    /// SQL Server 某个版本才有的函数，在 [`MSSQL_FUNCTIONS`] 里的位置。
    Function(usize),
}

/// SQL Server 的函数和开始支持它的版本。
const MSSQL_FUNCTIONS: &[(&str, u32)] = &[
    ("CONCAT", 11),
    ("FORMAT", 11),
    ("IIF", 11),
    ("CHOOSE", 11),
    ("EOMONTH", 11),
    ("DATEFROMPARTS", 11),
    ("TRY_CAST", 11),
    ("TRY_CONVERT", 11),
    ("TRY_PARSE", 11),
    ("STRING_SPLIT", 13),
    ("STRING_ESCAPE", 13),
    ("OPENJSON", 13),
    ("JSON_VALUE", 13),
    ("JSON_QUERY", 13),
    ("JSON_MODIFY", 13),
    ("ISJSON", 13),
    ("DATEDIFF_BIG", 13),
    ("COMPRESS", 13),
    ("DECOMPRESS", 13),
    ("STRING_AGG", 14),
    ("CONCAT_WS", 14),
    ("TRANSLATE", 14),
    ("TRIM", 14),
    ("APPROX_COUNT_DISTINCT", 15),
    ("GREATEST", 16),
    ("LEAST", 16),
    ("DATETRUNC", 16),
    ("DATE_BUCKET", 16),
    ("GENERATE_SERIES", 16),
    ("JSON_OBJECT", 16),
    ("JSON_ARRAY", 16),
    ("JSON_PATH_EXISTS", 16),
    ("REGEXP_LIKE", 17),
    ("REGEXP_REPLACE", 17),
    ("REGEXP_SUBSTR", 17),
];

impl Feature {
    fn label(self) -> Msg {
        match self {
            Feature::Cte => msg!("lint.feature.cte", "WITH 公用表表达式"),
            Feature::RecursiveCte => msg!("lint.feature.recursiveCte", "WITH RECURSIVE 递归查询"),
            Feature::Window => msg!("lint.feature.window", "窗口函数 OVER"),
            Feature::Lateral => msg!("lint.feature.lateral", "LATERAL"),
            Feature::JsonTable => msg!("lint.feature.jsonTable", "JSON_TABLE"),
            Feature::SetOp => msg!("lint.feature.setOp", "INTERSECT / EXCEPT"),
            Feature::ValuesRow => msg!("lint.feature.valuesRow", "VALUES ROW(...) 语句"),
            Feature::Returning => msg!("lint.feature.returning", "RETURNING"),
            Feature::FullOuterJoin => msg!("lint.feature.fullJoin", "FULL OUTER JOIN"),
            Feature::OnConflict => msg!("lint.feature.onConflict", "ON CONFLICT"),
            Feature::OnDuplicate => msg!("lint.feature.onDuplicate", "ON DUPLICATE KEY UPDATE"),
            Feature::Ilike => msg!("lint.feature.ilike", "ILIKE"),
            Feature::DoubleColon => msg!("lint.feature.doubleColon", ":: 类型转换"),
            Feature::Fetch => msg!("lint.feature.fetch", "FETCH FIRST"),
            Feature::WithTies => msg!("lint.feature.withTies", "FETCH ... WITH TIES"),
            Feature::Limit => msg!("lint.feature.limit", "LIMIT，用 TOP 或 OFFSET ... FETCH"),
            Feature::Function(i) => msg!(
                "lint.feature.function",
                "函数 {name}",
                name = MSSQL_FUNCTIONS[i].0
            ),
        }
    }
}

enum Req {
    Always,
    Since(Ver),
    Never,
}

/// 各产品对写法的要求。stmt 是语句开头的关键字，RETURNING 在 MariaDB 里因语句而异。
fn requirement(product: Product, f: Feature, stmt: &str) -> Req {
    use Feature::*;
    use Req::*;
    let v = Ver::new;
    if product == Product::Mssql {
        return match f {
            Function(i) => Since(v(MSSQL_FUNCTIONS[i].1, 0, 0)),
            Fetch => Since(v(11, 0, 0)),
            // `geography::Point(...)` 是调用类型的静态方法，`TOP 5 WITH TIES` 一直都有。
            Cte | Window | SetOp | FullOuterJoin | DoubleColon | WithTies => Always,
            RecursiveCte | Lateral | JsonTable | ValuesRow | Returning | OnConflict
            | OnDuplicate | Ilike | Limit => Never,
        };
    }
    match product {
        Product::MySql => match f {
            Cte | RecursiveCte | Window => Since(v(8, 0, 0)),
            Lateral => Since(v(8, 0, 14)),
            JsonTable => Since(v(8, 0, 4)),
            SetOp => Since(v(8, 0, 31)),
            ValuesRow => Since(v(8, 0, 19)),
            OnDuplicate => Always,
            Returning | FullOuterJoin | OnConflict | Ilike | DoubleColon | Fetch | WithTies => {
                Never
            }
            Limit | Function(_) => Always,
        },
        Product::MariaDb => match f {
            Cte => Since(v(10, 2, 1)),
            RecursiveCte => Since(v(10, 2, 2)),
            Window => Since(v(10, 2, 0)),
            JsonTable | Fetch | WithTies => Since(v(10, 6, 0)),
            SetOp => Since(v(10, 3, 0)),
            Returning => match stmt {
                "DELETE" => Since(v(10, 0, 5)),
                "INSERT" | "REPLACE" => Since(v(10, 5, 0)),
                _ => Never,
            },
            OnDuplicate => Always,
            Lateral | ValuesRow | FullOuterJoin | OnConflict | Ilike | DoubleColon => Never,
            Limit | Function(_) => Always,
        },
        Product::Postgres => match f {
            Cte | RecursiveCte | Window | Fetch => Since(v(8, 4, 0)),
            Lateral => Since(v(9, 3, 0)),
            JsonTable => Since(v(17, 0, 0)),
            OnConflict => Since(v(9, 5, 0)),
            WithTies => Since(v(13, 0, 0)),
            OnDuplicate => Never,
            SetOp | ValuesRow | Returning | FullOuterJoin | Ilike | DoubleColon | Limit
            | Function(_) => Always,
        },
        Product::Mssql => Always,
    }
}

/// 语句里用到的写法和它所在的记号。
fn features(scan: &Scan, first: &str, product: Product) -> Vec<(usize, Feature)> {
    let mut out = Vec::new();
    let n = scan.toks.len();
    for i in 0..n {
        if scan.is(i, "WITH") {
            if scan.is(i + 1, "TIES") {
                out.push((i, Feature::WithTies));
            } else if !cte_list(scan, i).0.is_empty() {
                let recursive = scan.is(i + 1, "RECURSIVE");
                out.push((
                    i,
                    if recursive {
                        Feature::RecursiveCte
                    } else {
                        Feature::Cte
                    },
                ));
            }
        } else if scan.is(i, "OVER") && (scan.punct(i + 1, '(') || scan.is_name(i + 1)) {
            out.push((i, Feature::Window));
        } else if scan.is(i, "LATERAL") && (scan.punct(i + 1, '(') || scan.is_name(i + 1)) {
            out.push((i, Feature::Lateral));
        } else if scan.is(i, "JSON_TABLE") && scan.punct(i + 1, '(') {
            out.push((i, Feature::JsonTable));
        } else if scan.is(i, "INTERSECT") || scan.is(i, "EXCEPT") {
            out.push((i, Feature::SetOp));
        } else if i == 0 && first == "VALUES" && scan.is(1, "ROW") {
            out.push((i, Feature::ValuesRow));
        } else if scan.is(i, "RETURNING") {
            out.push((i, Feature::Returning));
        } else if scan.is(i, "FULL") && scan.is(i + 1, "OUTER") && scan.is(i + 2, "JOIN") {
            out.push((i, Feature::FullOuterJoin));
        } else if scan.is(i, "ON") && scan.is(i + 1, "CONFLICT") {
            out.push((i, Feature::OnConflict));
        } else if scan.is(i, "ON") && scan.is(i + 1, "DUPLICATE") {
            out.push((i, Feature::OnDuplicate));
        } else if scan.is(i, "ILIKE") {
            out.push((i, Feature::Ilike));
        } else if scan.punct(i, ':')
            && scan.punct(i + 1, ':')
            && scan.toks[i].end == scan.toks[i + 1].start
        {
            out.push((i, Feature::DoubleColon));
        } else if scan.is(i, "FETCH") && (scan.is(i + 1, "FIRST") || scan.is(i + 1, "NEXT")) {
            out.push((i, Feature::Fetch));
        } else if product == Product::Mssql {
            let value = scan
                .toks
                .get(i + 1)
                .is_some_and(|t| matches!(t.t, T::Num | T::Param));
            if scan.is(i, "LIMIT") && value {
                out.push((i, Feature::Limit));
            } else if scan.punct(i + 1, '(')
                && !(i > 0 && scan.punct(i - 1, '.'))
                && let Some(f) = MSSQL_FUNCTIONS.iter().position(|f| scan.is(i, f.0))
            {
                // 自己的函数要带模式名调用，不会混淆。
                out.push((i, Feature::Function(f)));
            }
        }
    }
    out
}

/// 检查一条已经通过语法检查的语句。
pub(super) fn check(scan: &Scan, first: &str, product: Product, ver: Ver) -> Vec<Diag> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for (i, f) in features(scan, first, product) {
        if seen.contains(&f) {
            continue;
        }
        let p = product;
        let m = match requirement(p, f, first) {
            Req::Always => continue,
            Req::Since(req) if ver.at_least(req) => continue,
            Req::Since(req) => msg!(
                "lint.versionTooLow",
                "{product} {version} 不支持 {feature}，需要 {required} 或更高版本",
                version = ver.show(p),
                required = req.show(p),
                product = p.name(),
                feature = f.label()
            ),
            Req::Never => msg!(
                "lint.unsupported",
                "{product} 不支持 {feature}",
                product = p.name(),
                feature = f.label()
            ),
        };
        seen.push(f);
        let t = scan.toks[i];
        let end = if scan.toks[i].t == T::Punct {
            scan.toks[i + 1].end
        } else {
            t.end
        };
        out.push(Diag::new(t.start, end, Severity::Error, m));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::token::scan;
    use super::*;

    fn run(sql: &str, kind: DbKind, version: &str) -> Vec<String> {
        let (p, v) = detect(kind, version).expect("认得出的版本");
        let s = scan(sql, kind);
        let first = crate::core::sql::classify::first_keyword(sql, kind);
        check(&s, &first, p, v)
            .iter()
            .map(|d| d.message.text().to_string())
            .collect()
    }

    #[test]
    fn detects_products() {
        assert_eq!(
            detect(DbKind::Mysql, "8.0.32").map(|x| x.0),
            Some(Product::MySql)
        );
        assert_eq!(
            detect(DbKind::Mysql, "5.7.44-log MySQL Community Server (GPL)").map(|x| x.1),
            Some(Ver::new(5, 7, 44))
        );
        let aurora = detect(DbKind::Mysql, "8.0.mysql_aurora.3.05.2 Source distribution").unwrap();
        assert_eq!(
            aurora.1,
            Ver {
                major: 8,
                minor: 0,
                patch: None
            }
        );
        assert_eq!(
            detect(
                DbKind::Mysql,
                "5.5.5-10.11.6-MariaDB-1:10.11.6+maria~ubu2204 mariadb.org binary distribution"
            )
            .map(|x| x.1),
            Some(Ver::new(10, 11, 6))
        );
        assert_eq!(
            detect(DbKind::Mysql, "10.6.16-MariaDB").map(|x| x.0),
            Some(Product::MariaDb)
        );
        assert!(detect(DbKind::Mysql, "8.0.11-TiDB-v7.5.0 TiDB Server").is_none());
        assert!(detect(DbKind::Mysql, "5.7.99 Doris version doris-2.1.0").is_none());
        let pg = detect(
            DbKind::Postgres,
            "PostgreSQL 16.4 (Debian 16.4-1.pgdg120+2) on x86_64-pc-linux-gnu",
        )
        .unwrap();
        assert_eq!(pg, (Product::Postgres, Ver::new(16, 4, 0)));
        assert_eq!(
            detect(DbKind::Postgres, "PostgreSQL 9.6.24 on x86_64").map(|x| x.1),
            Some(Ver::new(9, 6, 24))
        );
        assert_eq!(
            detect(DbKind::Postgres, "PostgreSQL 17beta1 on x86_64").map(|x| x.1.major),
            Some(17)
        );
        assert!(
            detect(
                DbKind::Postgres,
                "PostgreSQL 8.0.2 on i686-pc-linux-gnu, Redshift 1.0.7"
            )
            .is_none()
        );
        assert!(detect(DbKind::Postgres, "CockroachDB CCL v23.1").is_none());
    }

    #[test]
    fn mysql_rules() {
        let cte = "WITH x AS (SELECT 1) SELECT * FROM x";
        assert_eq!(
            run(cte, DbKind::Mysql, "5.7.44"),
            ["MySQL 5.7.44 不支持 WITH 公用表表达式，需要 8.0.0 或更高版本"]
        );
        assert!(run(cte, DbKind::Mysql, "8.0.11").is_empty());
        assert!(
            run(
                "SELECT a, COUNT(*) FROM t GROUP BY a WITH ROLLUP",
                DbKind::Mysql,
                "5.7.44"
            )
            .is_empty()
        );
        assert_eq!(
            run(
                "SELECT * FROM t, LATERAL (SELECT 1) x",
                DbKind::Mysql,
                "8.0.13"
            )
            .len(),
            1
        );
        assert!(
            run(
                "SELECT * FROM t, LATERAL (SELECT 1) x",
                DbKind::Mysql,
                "8.0.mysql_aurora.3.05"
            )
            .is_empty()
        );
        assert_eq!(
            run("DELETE FROM t RETURNING id", DbKind::Mysql, "8.4.0"),
            ["MySQL 不支持 RETURNING"]
        );
        assert!(
            run(
                "SELECT ROW_NUMBER() OVER (ORDER BY a) FROM t",
                DbKind::Mysql,
                "8.0.0"
            )
            .is_empty()
        );
        assert_eq!(
            run(
                "SELECT ROW_NUMBER() OVER w, RANK() OVER w FROM t WINDOW w AS (ORDER BY a)",
                DbKind::Mysql,
                "5.7.1"
            )
            .len(),
            1
        );
    }

    #[test]
    fn mariadb_rules() {
        let v = "10.4.32-MariaDB";
        assert!(run("DELETE FROM t RETURNING id", DbKind::Mysql, v).is_empty());
        assert_eq!(
            run("INSERT INTO t VALUES (1) RETURNING id", DbKind::Mysql, v).len(),
            1
        );
        assert!(
            run(
                "INSERT INTO t VALUES (1) RETURNING id",
                DbKind::Mysql,
                "10.5.0-MariaDB"
            )
            .is_empty()
        );
        assert_eq!(
            run(
                "SELECT a FROM t INTERSECT SELECT a FROM u",
                DbKind::Mysql,
                "10.2.44-MariaDB"
            )
            .len(),
            1
        );
    }

    #[test]
    fn mssql_rules() {
        let r = |sql: &str, v: &str| run(sql, DbKind::Mssql, v);
        assert_eq!(
            r("SELECT STRING_AGG(a, ',') FROM t", "13.0.5026.0"),
            ["SQL Server 2016 不支持 函数 STRING_AGG，需要 2017 或更高版本"]
        );
        assert!(r("SELECT STRING_AGG(a, ',') FROM t", "14.0.1000.169").is_empty());
        assert!(r("SELECT dbo.STRING_AGG(a) FROM t", "13.0.5026.0").is_empty());
        assert_eq!(r("SELECT * FROM t LIMIT 5", "Azure 12.0.2000.8").len(), 1);
        assert!(r("SELECT TOP 5 WITH TIES limit FROM t ORDER BY a", "15.0.1").is_empty());
    }

    #[test]
    fn postgres_rules() {
        let ties = "SELECT * FROM t ORDER BY a FETCH FIRST 5 ROWS WITH TIES";
        assert_eq!(
            run(ties, DbKind::Postgres, "PostgreSQL 12.19"),
            ["PostgreSQL 12 不支持 FETCH ... WITH TIES，需要 13 或更高版本"]
        );
        assert!(run(ties, DbKind::Postgres, "PostgreSQL 13.0").is_empty());
        assert_eq!(
            run(
                "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING",
                DbKind::Postgres,
                "PostgreSQL 9.4.26"
            )
            .len(),
            1
        );
        assert!(
            run(
                "SELECT a::text FROM t WHERE a ILIKE 'x'",
                DbKind::Postgres,
                "PostgreSQL 9.4.26"
            )
            .is_empty()
        );
    }
}
