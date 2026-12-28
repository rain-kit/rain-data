//! 用户、角色和授权。
//!
//! 直接读 SYSOBJECTS、SYSUSERS 和 SYSGRANTS：DBA_ 开头的视图审计员看不到，对象授权也没有写类型，
//! 列授权还会重复出现在表授权里。
//!
//! 用户分成数据库管理员、审计员、安全员几类（SYSOBJECTS.INFO1），各类只能管理自己这一类的账户，
//! 列表里只有和当前登录的用户同一类的。

use std::collections::BTreeMap;

use super::meta::{lit, num, q, text, yes};
use super::{DmSession, Row, code, denied};
use crate::core::db::{DbError, DbResult, Grid, Variable};
use crate::core::schema::{
    Grant, GrantLevel, LevelInfo, Privilege, Quota, RoleGrant, UserDef, UserInfo, UserItem,
};
use crate::core::sql::user::dameng_script;

/// 普通用户读系统表和动态视图要有的角色。
pub(super) const DICTIONARY: &str = "SOI";
const VIEWS: &str = "VTI";

/// 服务器不给出密码，写在导出的语句里，执行前要改成真正的密码。
const PASSWORD_PLACEHOLDER: &str = "\"<password>\"";

/// 用户自己建的用户和角色的最小 ID，之前的都是数据库自带的。
const FIRST_USER: u64 = 50331748;
const FIRST_ROLE: u64 = 67108964;

/// 没有权限时说明缺哪个。
pub(super) fn need<T>(r: DbResult<T>, privilege: &str) -> DbResult<T> {
    r.map_err(|e| {
        // 查系统表和动态视图被拒绝时，不同的对象报的错误码不同。
        if denied(&e) || matches!(code(&e), Some(-5513 | -5515 | -2106)) {
            e.because(msg!(
                "err.privilegeRequired",
                "没有权限，需要授予：{privilege}",
                privilege
            ))
        } else {
            e
        }
    })
}

/// 字节数写成最大的整数单位。
fn size(mut n: u64) -> String {
    let mut unit = "";
    for u in ["K", "M", "G", "T"] {
        if n == 0 || !n.is_multiple_of(1024) {
            break;
        }
        (n, unit) = (n / 1024, u);
    }
    format!("{n}{unit}")
}

/// 从 GET_DDL 的结果里取出密码和默认表空间之间的资源限制等选项。概要文件另外设置。
fn options(ddl: &str) -> String {
    let rest = ddl.rsplit_once("<PASSWORD>").map_or("", |x| x.1);
    let end = [" DEFAULT TABLESPACE ", " DEFAULT INDEX ", " PROFILE \""]
        .iter()
        .filter_map(|k| rest.find(k))
        .min()
        .unwrap_or(rest.len());
    let words: Vec<&str> = rest[..end].split_whitespace().collect();
    if words.is_empty() {
        String::new()
    } else {
        format!(" {}", words.join(" "))
    }
}

/// SYSUSERS 里的地址或时间段写成语句：`a|b`，时间段的各部分用 `&` 隔开。
fn limits(keyword: &str, list: &str) -> Option<String> {
    let items: Vec<String> = list
        .split('|')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let parts: Vec<String> = s
                .split('&')
                .map(|p| {
                    // 星期几是关键字，不加引号。
                    if p.bytes().all(|b| b.is_ascii_alphabetic()) {
                        p.to_string()
                    } else {
                        q(p)
                    }
                })
                .collect();
            match &parts[..] {
                [a, b, c, d] => format!("{a} {b} TO {c} {d}"),
                _ => parts.join(" "),
            }
        })
        .collect();
    (!items.is_empty()).then(|| format!("{keyword} {}", items.join(", ")))
}

fn object_level(kind: &str, sub: &str, info: u64) -> Option<GrantLevel> {
    Some(match (kind, sub) {
        ("SCHOBJ", "UTAB" | "STAB" | "VIEW") => GrantLevel::Table,
        ("SCHOBJ", "SEQ") => GrantLevel::Sequence,
        ("SCHOBJ", "PROC") if info & 1 == 1 => GrantLevel::Procedure,
        ("SCHOBJ", "PROC") => GrantLevel::Function,
        ("SCHOBJ", "PKG") => GrantLevel::Package,
        ("SCHOBJ", "CLASS" | "TYPE") => GrantLevel::Type,
        ("DIR", _) => GrantLevel::Directory,
        _ => return None,
    })
}

fn object_word(sub: &str, info: u64) -> &str {
    match sub {
        "UTAB" | "STAB" => "TABLE",
        "SEQ" => "SEQUENCE",
        "PROC" if info & 1 == 1 => "PROCEDURE",
        "PROC" => "FUNCTION",
        "PKG" => "PACKAGE",
        "TRIG" => "TRIGGER",
        "SYNOM" => "SYNONYM",
        "CLASS" => "TYPE",
        s => s,
    }
}

impl DmSession {
    async fn column(&mut self, sql: &str) -> DbResult<Vec<String>> {
        Ok(self.rows(sql).await?.iter().map(|r| text(r, 0)).collect())
    }

    /// 当前用户的类别：0 是数据库管理员这一类，1 审计，2 安全。
    async fn user_class(&mut self) -> DbResult<u64> {
        let rows = self
            .rows("SELECT INFO1 FROM SYSOBJECTS WHERE TYPE$ = 'UR' AND SUBTYPE$ = 'USER' AND ID = UID")
            .await?;
        Ok(rows.first().and_then(|r| num(r, 0)).unwrap_or(0))
    }

    pub(super) async fn load_user_info(&mut self) -> DbResult<UserInfo> {
        let class = self.user_class().await?;
        // 没有列出全部权限的视图，管理员的角色有这一类的全部权限。
        let mut global = self
            .column(&format!(
                "SELECT DISTINCT SF_GET_SYS_PRIV(G.PRIVID) FROM SYSGRANTS G JOIN SYSOBJECTS U ON U.ID = G.URID \
                 WHERE G.OBJID = -1 AND U.TYPE$ = 'UR' AND U.INFO1 = {class} ORDER BY 1"
            ))
            .await?;
        if class == 0 {
            let any = self
                .column("SELECT SF_GET_PARA_VALUE(1, 'ENABLE_DDL_ANY_PRIV')")
                .await?;
            if any.first().is_some_and(|v| v == "0") {
                // 这个参数关闭时，建、改、删任意对象的权限不能授予。
                global.retain(|p| {
                    !["CREATE ANY ", "ALTER ANY ", "DROP ANY "]
                        .iter()
                        .any(|k| p.starts_with(k))
                });
            }
        } else {
            // 审计员和安全员管理账户的权限不能转授。
            global.retain(|p| p == "CREATE SESSION" || p.ends_with(" DATABASE"));
        }
        let mut levels = Vec::new();
        let mut tablespaces = Vec::new();
        if class == 0 {
            let table = [
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "REFERENCES",
                "ALTER",
                "INDEX",
                "SELECT FOR DUMP",
            ];
            for (level, privileges) in [
                (GrantLevel::Table, &table[..]),
                (
                    GrantLevel::Column,
                    &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
                ),
                (GrantLevel::Sequence, &["SELECT"]),
                (GrantLevel::Function, &["EXECUTE"]),
                (GrantLevel::Procedure, &["EXECUTE"]),
                (GrantLevel::Package, &["EXECUTE"]),
                (GrantLevel::Type, &["EXECUTE"]),
                (GrantLevel::Directory, &["READ", "WRITE"]),
            ] {
                levels.push(LevelInfo::new(level, privileges, true));
            }
            // SYSTEM、ROLL、TEMP 不能存放用户的数据，也不能设置配额。
            tablespaces = self
                .column("SELECT DISTINCT NAME FROM V$TABLESPACE WHERE ID >= 4 ORDER BY 1")
                .await?;
        }
        Ok(UserInfo {
            lock: true,
            global: global
                .into_iter()
                .map(|name| Privilege {
                    name,
                    comment: String::new(),
                })
                .collect(),
            levels,
            roles: true,
            tablespaces,
            profiles: self
                .column("SELECT NAME FROM SYSOBJECTS WHERE TYPE$ = 'PROFILE' ORDER BY 1")
                .await?,
            unlimited_quotas: true,
            privilege_options: true,
            fixed_name: true,
            auto_privileges: vec!["CREATE SESSION".into()],
            auto_roles: vec![
                match class {
                    1 => "DB_AUDIT_PUBLIC",
                    2 => "DB_POLICY_PUBLIC",
                    _ => "PUBLIC",
                }
                .into(),
            ],
            ..UserInfo::default()
        })
    }

    /// 和当前用户同一类的用户和角色，数据库自带的排在后面。
    pub(super) async fn load_users(&mut self) -> DbResult<Vec<UserItem>> {
        let class = self.user_class().await?;
        let rows = self
            .rows(&format!(
                "SELECT NAME, SUBTYPE$, ID, CASE WHEN ID = UID THEN 'Y' ELSE 'N' END FROM SYSOBJECTS \
                 WHERE TYPE$ = 'UR' AND INFO1 = {class} ORDER BY NAME"
            ))
            .await?;
        let mut out: Vec<UserItem> = rows
            .iter()
            .map(|r| {
                let role = text(r, 1) == "ROLE";
                let first = if role { FIRST_ROLE } else { FIRST_USER };
                UserItem {
                    name: text(r, 0),
                    host: String::new(),
                    role,
                    system: num(r, 2).is_some_and(|id| id < first),
                    current: yes(r, 3),
                }
            })
            .collect();
        out.sort_by_key(|u| u.system);
        Ok(out)
    }

    async fn account(&mut self, name: &str) -> DbResult<Option<(u64, UserDef)>> {
        let rows = self
            .rows(&format!(
                "SELECT O.ID, O.SUBTYPE$, U.LOCKED_STATUS, \
                        (SELECT MAX(T.NAME) FROM V$TABLESPACE T WHERE T.ID = (O.INFO3 & 0xffff)), \
                        (SELECT MAX(P.NAME) FROM SYSUSERPROFILES X JOIN SYSOBJECTS P ON P.ID = X.PID WHERE X.UID = O.ID), \
                        O.INFO1 \
                 FROM SYSOBJECTS O LEFT JOIN SYSUSERS U ON U.ID = O.ID WHERE O.TYPE$ = 'UR' AND O.NAME = {}",
                lit(name)
            ))
            .await?;
        let Some(r) = rows.first() else {
            return Ok(None);
        };
        let id = num(r, 0).unwrap_or(0);
        let mut def = UserDef {
            name: name.into(),
            role: text(r, 1) == "ROLE",
            ..UserDef::default()
        };
        if def.role {
            return Ok(Some((id, def)));
        }
        // 1 是手动锁定，3 是登录失败次数太多。
        def.locked = matches!(num(r, 2), Some(1 | 3));
        def.default_tablespace = text(r, 3);
        def.profile = text(r, 4);
        if num(r, 5) != Some(0) {
            // 审计员和安全员不能设置表空间和配额。
            def.default_tablespace.clear();
            return Ok(Some((id, def)));
        }
        let quotas = self
            .rows(&format!(
                "SELECT T.NAME, SF_GET_USER_TABLESPACE_QUOTA({id}, T.ID) * SF_GET_EXTENT_SIZE * SF_GET_PAGE_SIZE, \
                        SF_GET_USER_TABLESPACE_USED({id}, T.ID) * SF_GET_EXTENT_SIZE * SF_GET_PAGE_SIZE \
                 FROM (SELECT DISTINCT ID, NAME FROM V$TABLESPACE WHERE ID >= 4) T ORDER BY T.NAME"
            ))
            .await?;
        def.quotas = quotas
            .iter()
            .filter_map(|r| {
                // 不限制时是负数。
                Some(Quota {
                    tablespace: text(r, 0),
                    limit: size(num(r, 1)?),
                    used: num(r, 2).unwrap_or(0),
                })
            })
            .collect();
        Ok(Some((id, def)))
    }

    pub(super) async fn load_user(&mut self, name: &str) -> DbResult<Option<UserDef>> {
        let Some((id, mut def)) = self.account(name).await? else {
            return Ok(None);
        };
        let rows = self
            .rows(&format!(
                "SELECT SF_GET_SYS_PRIV(G.PRIVID), MAX(G.GRANTABLE), O.TYPE$, O.SUBTYPE$, O.INFO1, S.NAME, O.NAME, C.NAME \
                 FROM SYSGRANTS G LEFT JOIN SYSOBJECTS O ON O.ID = G.OBJID LEFT JOIN SYSOBJECTS S ON S.ID = O.SCHID AND S.TYPE$ = 'SCH' \
                 LEFT JOIN SYSCOLUMNS C ON C.ID = G.OBJID AND C.COLID = G.COLID AND G.COLID >= 0 \
                 WHERE G.URID = {id} \
                 GROUP BY G.PRIVID, G.OBJID, G.COLID, O.TYPE$, O.SUBTYPE$, O.INFO1, S.NAME, O.NAME, C.NAME"
            ))
            .await?;
        let mut found: BTreeMap<(GrantLevel, String, String, String), Grant> = BTreeMap::new();
        for r in &rows {
            let (privilege, go) = (text(r, 0), yes(r, 1));
            let (kind, sub) = (text(r, 2), text(r, 3));
            let (owner, object, col) = (text(r, 5), text(r, 6), text(r, 7));
            match kind.as_str() {
                "" => {
                    if go {
                        def.global_admin.push(privilege.clone());
                    }
                    def.global.push(privilege);
                    continue;
                }
                "UR" => {
                    def.roles.push(RoleGrant {
                        name: object,
                        admin: go,
                        ..RoleGrant::default()
                    });
                    continue;
                }
                _ => {}
            }
            let Some(level) = object_level(&kind, &sub, num(r, 4).unwrap_or(0)) else {
                let on = if owner.is_empty() {
                    q(&object)
                } else {
                    format!("{}.{}", q(&owner), q(&object))
                };
                let with = if go { " WITH GRANT OPTION" } else { "" };
                def.others
                    .push(format!("GRANT {privilege} ON {on} TO {}{with}", q(name)));
                continue;
            };
            let level = if col.is_empty() {
                level
            } else {
                GrantLevel::Column
            };
            let g = found
                .entry((level, owner.clone(), object.clone(), col.clone()))
                .or_insert_with(|| Grant {
                    level,
                    database: owner,
                    name: object,
                    column: col,
                    ..Grant::default()
                });
            if go {
                g.grantable.push(privilege.clone());
            }
            g.privileges.push(privilege);
        }
        def.grants = found
            .into_values()
            .map(|mut g| {
                g.privileges.sort();
                g.grantable.sort();
                g
            })
            .collect();
        def.global.sort();
        def.global_admin.sort();
        def.roles.sort_by(|a, b| a.name.cmp(&b.name));
        def.others.sort();
        Ok(Some(def))
    }

    /// 重新建出账户的语句，密码要自己填。
    pub(super) async fn load_user_script(&mut self, name: &str) -> DbResult<Option<Vec<String>>> {
        let Some(def) = self.load_user(name).await? else {
            return Ok(None);
        };
        let info = self.load_user_info().await?;
        let system = self
            .rows(&format!(
                "SELECT ID FROM SYSOBJECTS WHERE TYPE$ = 'UR' AND NAME = {} AND ID < {}",
                lit(name),
                if def.role { FIRST_ROLE } else { FIRST_USER }
            ))
            .await?;
        let mut auth = String::new();
        let mut extra = Vec::new();
        if !def.role {
            // 审计员没有执行这个包的权限，读不到资源限制时只写密码。
            let ddl = self
                .rows(&format!(
                    "SELECT DBMS_METADATA.GET_DDL('USER', {})",
                    lit(name)
                ))
                .await
                .unwrap_or_default();
            let ddl = ddl.first().map(|r| text(r, 0)).unwrap_or_default();
            auth = format!(" IDENTIFIED BY {PASSWORD_PLACEHOLDER}{}", options(&ddl));
            let rows = self
                .rows(&format!(
                    "SELECT U.ALLOW_ADDR, U.NOT_ALLOW_ADDR, U.ALLOW_DT, U.NOT_ALLOW_DT, \
                            (SELECT MAX(T.NAME) FROM V$TABLESPACE T WHERE T.ID = ((O.INFO3 >> 16) & 0xffff) AND T.ID >= 4) \
                     FROM SYSUSERS U JOIN SYSOBJECTS O ON O.ID = U.ID WHERE O.TYPE$ = 'UR' AND O.NAME = {}",
                    lit(name)
                ))
                .await?;
            if let Some(r) = rows.first() {
                let index = text(r, 4);
                if !index.is_empty() && !def.default_tablespace.is_empty() {
                    extra.push(format!("DEFAULT INDEX TABLESPACE {}", q(&index)));
                }
                for (i, k) in [
                    "ALLOW_IP",
                    "NOT_ALLOW_IP",
                    "ALLOW_DATETIME",
                    "NOT_ALLOW_DATETIME",
                ]
                .iter()
                .enumerate()
                {
                    extra.extend(limits(k, &text(r, i)));
                }
            }
        }
        dameng_script(&info, &def, &auth, &extra, system.is_empty())
            .map(Some)
            .map_err(|m| DbError::new(m.text().to_string()))
    }

    /// 用户拥有的对象，写成 `TABLE T1`；不在同名模式里的写上模式名，另外建的模式也列出。
    pub(super) async fn load_owned(&mut self, name: &str) -> DbResult<Vec<String>> {
        let schemas = format!(
            "SELECT S.ID, S.NAME FROM SYSOBJECTS S JOIN SYSOBJECTS U ON U.ID = S.PID \
             WHERE S.TYPE$ = 'SCH' AND U.TYPE$ = 'UR' AND U.NAME = {}",
            lit(name)
        );
        let mut out: Vec<String> = self
            .rows(&schemas)
            .await?
            .iter()
            .map(|r| text(r, 1))
            .filter(|s| s != name)
            .map(|s| format!("SCHEMA {s}"))
            .collect();
        out.sort();
        // 分区的子表、外键和物化视图自动建的触发器不单独列出。
        let rows = self
            .rows(&format!(
                "SELECT O.SUBTYPE$, O.INFO1, S.NAME, O.NAME FROM ({schemas}) S JOIN SYSOBJECTS O ON O.SCHID = S.ID \
                 WHERE O.TYPE$ = 'SCHOBJ' AND NOT (O.SUBTYPE$ = 'UTAB' AND O.PID <> -1) \
                   AND NOT (O.SUBTYPE$ = 'TRIG' AND O.NAME LIKE '%$!_TRG!_%' ESCAPE '!') \
                   AND NOT (O.SUBTYPE$ = 'TRIG' AND O.NAME LIKE 'REF!_CON!_TRIG%' ESCAPE '!')"
            ))
            .await?;
        let mut objects: Vec<String> = rows
            .iter()
            .map(|r| {
                let (sub, schema, object) = (text(r, 0), text(r, 2), text(r, 3));
                let word = object_word(&sub, num(r, 1).unwrap_or(0));
                if schema == name {
                    format!("{word} {object}")
                } else {
                    format!("{word} {schema}.{object}")
                }
            })
            .collect();
        objects.sort();
        out.extend(objects);
        Ok(out)
    }

    pub(super) async fn load_sessions(&mut self) -> DbResult<Grid> {
        let r = self
            .rows(
                "SELECT S.SESS_ID, S.USER_NAME, S.STATE, S.CURR_SCH, S.CLNT_HOST, S.CLNT_IP, S.APPNAME, S.CREATE_TIME, \
                        DATEDIFF(SS, S.LAST_RECV_TIME, SYSDATE), \
                        (SELECT MAX(B.SESS_ID) FROM V$TRXWAIT W JOIN V$SESSIONS B ON B.TRX_ID = W.WAIT_FOR_ID \
                          WHERE W.ID = S.TRX_ID), \
                        S.SQL_TEXT \
                 FROM V$SESSIONS S ORDER BY S.CREATE_TIME, S.SESS_ID",
            )
            .await;
        let rows: Vec<Row> = need(r, VIEWS)?;
        Ok(Grid {
            columns: [
                "SESS_ID",
                "USER_NAME",
                "STATE",
                "CURR_SCH",
                "CLNT_HOST",
                "CLNT_IP",
                "APPNAME",
                "CREATE_TIME",
                "SECONDS",
                "BLOCKED_BY",
                "SQL_TEXT",
            ]
            .map(String::from)
            .to_vec(),
            rows,
        })
    }

    /// 实例参数，status 为真时是累计的统计值。
    pub(super) async fn load_variables(&mut self, status: bool) -> DbResult<Vec<Variable>> {
        let r = self
            .rows(if status {
                "SELECT NAME, STAT_VAL, NULL FROM V$SYSSTAT ORDER BY NAME"
            } else {
                "SELECT NAME, VALUE, DESCRIPTION FROM V$PARAMETER ORDER BY NAME"
            })
            .await;
        Ok(need(r, VIEWS)?
            .iter()
            .map(|r| Variable {
                name: text(r, 0),
                value: text(r, 1),
                description: text(r, 2),
                group: String::new(),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(size(10485760), "10M");
        assert_eq!(size(1572864), "1536K");
        assert_eq!(size(0), "0");
        let ddl = "CREATE USER \"U\" IDENTIFIED BY <PASSWORD> HASH WITH SHA512 NO SALT PASSWORD_POLICY 2 ENCRYPT BY <PASSWORD> \n \
                   READ ONLY LIMIT FAILED_LOGIN_ATTEMPS 3, PASSWORD_LOCK_TIME 1 DEFAULT TABLESPACE \"MAIN\"";
        assert_eq!(
            options(ddl),
            " READ ONLY LIMIT FAILED_LOGIN_ATTEMPS 3, PASSWORD_LOCK_TIME 1"
        );
        assert_eq!(
            options("ENCRYPT BY <PASSWORD> \n PROFILE \"P\" DEFAULT TABLESPACE \"MAIN\""),
            ""
        );
        assert_eq!(options(""), "");
        assert_eq!(
            limits("ALLOW_IP", "127.0.0.1|192.168.0.*").as_deref(),
            Some("ALLOW_IP \"127.0.0.1\", \"192.168.0.*\"")
        );
        assert_eq!(
            limits(
                "ALLOW_DATETIME",
                "2026-01-01&08:00:00&2027-01-01&18:00:00|MON&09:00:00&FRI&17:00:00"
            )
            .as_deref(),
            Some(
                "ALLOW_DATETIME \"2026-01-01\" \"08:00:00\" TO \"2027-01-01\" \"18:00:00\", \
                 MON \"09:00:00\" TO FRI \"17:00:00\""
            )
        );
        assert_eq!(limits("ALLOW_IP", ""), None);
    }
}
