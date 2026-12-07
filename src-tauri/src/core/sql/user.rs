//! 用户和权限：按用户和权限页的修改生成建用户、改属性、授权和撤销权限的语句。

use std::collections::{BTreeMap, BTreeSet};

use super::dml::text_literal;
use crate::core::db::DbKind;
use crate::core::schema::{Grant, UserDef, UserInfo};
use crate::i18n::Msg;

type R<T> = Result<T, Msg>;

/// SQL 预览里代替密码显示的文字。
const MASKED: &str = "'******'";

/// 授权的位置：库、模式、表。
type Level = (String, String, String);

struct Gen<'a> {
    kind: DbKind,
    info: &'a UserInfo,
    mask: bool,
}

impl Gen<'_> {
    fn literal(&self, s: &str) -> String {
        text_literal(self.kind, s, self.info.backslash_escapes)
    }

    fn password(&self, s: &str) -> String {
        if self.mask { MASKED.to_string() } else { self.literal(s) }
    }

    fn ident(&self, s: &str) -> String {
        self.kind.quote_ident(s)
    }

    /// MySQL 是 `'用户'@'主机'`，PostgreSQL 是带引号的角色名。
    fn account(&self, u: &UserDef) -> String {
        match self.kind {
            DbKind::Mysql => format!("{}@{}", self.literal(u.name.trim()), self.literal(host(u))),
            _ => self.ident(u.name.trim()),
        }
    }

    /// MySQL 的 IDENTIFIED 子句，插件和密码都没有时为空。
    fn identified(&self, plugin: &str, password: &str) -> R<String> {
        let plugin = plugin.trim();
        if !plugin.is_empty() && !plugin.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(option_invalid(plugin));
        }
        Ok(match (plugin.is_empty(), password.is_empty()) {
            (true, true) => String::new(),
            (true, false) => format!(" IDENTIFIED BY {}", self.password(password)),
            (false, true) if self.info.mariadb => format!(" IDENTIFIED VIA {plugin}"),
            (false, true) => format!(" IDENTIFIED WITH {plugin}"),
            (false, false) if self.info.mariadb => {
                format!(" IDENTIFIED VIA {plugin} USING PASSWORD({})", self.password(password))
            }
            (false, false) => format!(" IDENTIFIED WITH {plugin} BY {}", self.password(password)),
        })
    }

    fn expire(&self, u: &UserDef) -> R<String> {
        Ok(match u.expire.as_str() {
            "" => " PASSWORD EXPIRE DEFAULT".to_string(),
            "never" => " PASSWORD EXPIRE NEVER".to_string(),
            "interval" => format!(" PASSWORD EXPIRE INTERVAL {} DAY", u.expire_days.max(1)),
            v => return Err(option_invalid(v)),
        })
    }

    fn mysql_account(&self, old: Option<&UserDef>, new: &UserDef) -> R<Vec<String>> {
        let info = self.info;
        let acct = self.account(new);
        let mut out = Vec::new();
        let Some(old) = old else {
            let mut s = format!("CREATE USER {acct}{}", self.identified(&new.plugin, &new.password)?);
            if info.password_expire && !new.expire.is_empty() {
                s += &self.expire(new)?;
            }
            if info.lock && new.locked {
                s += " ACCOUNT LOCK";
            }
            out.push(s);
            if info.password_expire && new.expired {
                out.push(format!("ALTER USER {acct} PASSWORD EXPIRE"));
            }
            return Ok(out);
        };
        let old_acct = self.account(old);
        if old_acct != acct {
            out.push(format!("RENAME USER {old_acct} TO {acct}"));
        }
        let mut parts = String::new();
        let plugin_changed = new.plugin.trim() != old.plugin.trim();
        if plugin_changed && new.password.is_empty() {
            return Err(msg!("err.user.pluginNeedsPassword", "修改认证插件时要同时设置新密码"));
        }
        if plugin_changed || !new.password.is_empty() {
            let plugin = if plugin_changed { new.plugin.as_str() } else { "" };
            parts += &self.identified(plugin, &new.password)?;
        }
        if info.password_expire && (old.expire != new.expire || old.expire_days != new.expire_days) {
            parts += &self.expire(new)?;
        }
        if info.lock && old.locked != new.locked {
            parts += if new.locked { " ACCOUNT LOCK" } else { " ACCOUNT UNLOCK" };
        }
        if !parts.is_empty() {
            out.push(format!("ALTER USER {acct}{parts}"));
        }
        if info.password_expire && old.expired != new.expired {
            if new.expired {
                out.push(format!("ALTER USER {acct} PASSWORD EXPIRE"));
            } else if new.password.is_empty() {
                return Err(msg!("err.user.unexpireNeedsPassword", "要取消密码过期，请设置新密码"));
            }
        }
        Ok(out)
    }

    fn pg_account(&self, old: Option<&UserDef>, new: &UserDef) -> R<Vec<String>> {
        if new.conn_limit < -1 {
            return Err(option_invalid(&new.conn_limit.to_string()));
        }
        let base = UserDef::default();
        let prev = old.unwrap_or(&base);
        let role = self.account(new);
        let mut attrs = Vec::new();
        let flags = [
            (prev.superuser, new.superuser, "SUPERUSER"),
            (prev.create_db, new.create_db, "CREATEDB"),
            (prev.create_role, new.create_role, "CREATEROLE"),
            (prev.inherit, new.inherit, "INHERIT"),
            (prev.login, new.login, "LOGIN"),
            (prev.replication, new.replication, "REPLICATION"),
            (prev.bypass_rls, new.bypass_rls, "BYPASSRLS"),
        ];
        for (a, b, name) in flags {
            if a != b {
                attrs.push(if b { name.to_string() } else { format!("NO{name}") });
            }
        }
        if prev.conn_limit != new.conn_limit {
            attrs.push(format!("CONNECTION LIMIT {}", new.conn_limit));
        }
        if !new.password.is_empty() {
            attrs.push(format!("PASSWORD {}", self.password(&new.password)));
        }
        if prev.valid_until.trim() != new.valid_until.trim() {
            let v = new.valid_until.trim();
            attrs.push(format!("VALID UNTIL {}", self.literal(if v.is_empty() { "infinity" } else { v })));
        }
        let with = if attrs.is_empty() { String::new() } else { format!(" WITH {}", attrs.join(" ")) };
        let mut out = Vec::new();
        match old {
            None => out.push(format!("CREATE ROLE {role}{with}")),
            Some(old) => {
                let old_role = self.account(old);
                if old_role != role {
                    out.push(format!("ALTER ROLE {old_role} RENAME TO {role}"));
                }
                if !with.is_empty() {
                    out.push(format!("ALTER ROLE {role}{with}"));
                }
            }
        }
        if prev.comment != new.comment {
            let c = if new.comment.is_empty() { "NULL".to_string() } else { self.literal(&new.comment) };
            out.push(format!("COMMENT ON ROLE {role} IS {c}"));
        }
        Ok(out)
    }

    /// 授权语句里 ON 后面的部分。
    fn on(&self, (database, schema, table): &Level) -> String {
        match self.kind {
            DbKind::Mysql if database.is_empty() => "*.*".to_string(),
            DbKind::Mysql if table.is_empty() => format!("{}.*", self.ident(database)),
            DbKind::Mysql => format!("{}.{}", self.ident(database), self.ident(table)),
            _ if table.is_empty() => format!("DATABASE {}", self.ident(database)),
            _ => format!("TABLE {}.{}", self.ident(schema), self.ident(table)),
        }
    }

    /// 一级授权的变化：先撤销再授予。
    fn level(
        &self,
        out: &mut Vec<String>,
        on: &str,
        acct: &str,
        old: (&BTreeSet<String>, bool),
        new: (&BTreeSet<String>, bool),
    ) {
        let (old_privs, old_go) = old;
        let (new_privs, new_go) = new;
        let removed: Vec<&str> = old_privs.difference(new_privs).map(String::as_str).collect();
        let added: Vec<&str> = new_privs.difference(old_privs).map(String::as_str).collect();
        let kept: Vec<&str> = new_privs.intersection(old_privs).map(String::as_str).collect();
        let mysql = self.kind == DbKind::Mysql;
        if mysql {
            // MySQL 的转授权限属于整级，不跟着某个权限。
            let mut revoke = removed.clone();
            if old_go && !new_go {
                revoke.push("GRANT OPTION");
            }
            if !revoke.is_empty() {
                out.push(format!("REVOKE {} ON {on} FROM {acct}", revoke.join(", ")));
            }
            let grant: Vec<&str> = if new_go && !old_go {
                if new_privs.is_empty() { vec!["USAGE"] } else { new_privs.iter().map(String::as_str).collect() }
            } else {
                added
            };
            if !grant.is_empty() {
                let go = if new_go { " WITH GRANT OPTION" } else { "" };
                out.push(format!("GRANT {} ON {on} TO {acct}{go}", grant.join(", ")));
            }
            return;
        }
        if !removed.is_empty() {
            out.push(format!("REVOKE {} ON {on} FROM {acct}", removed.join(", ")));
        }
        if old_go && !new_go && !kept.is_empty() {
            out.push(format!("REVOKE GRANT OPTION FOR {} ON {on} FROM {acct}", kept.join(", ")));
        }
        let grant: Vec<&str> = if new_go && !old_go { new_privs.iter().map(String::as_str).collect() } else { added };
        if !grant.is_empty() {
            let go = if new_go { " WITH GRANT OPTION" } else { "" };
            out.push(format!("GRANT {} ON {on} TO {acct}{go}", grant.join(", ")));
        }
    }
}

fn host(u: &UserDef) -> &str {
    let h = u.host.trim();
    if h.is_empty() { "%" } else { h }
}

fn option_invalid(value: &str) -> Msg {
    msg!("err.user.optionInvalid", "选项无效：{value}", value)
}

/// 权限名统一成大写，只能是字母、下划线和空格。
fn privileges(list: &[String]) -> R<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for p in list {
        let name = p.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c == ' ') {
            return Err(msg!("err.user.privilegeInvalid", "权限名无效：{name}", name = p));
        }
        out.insert(name);
    }
    Ok(out)
}

fn grants(list: &[Grant]) -> R<BTreeMap<Level, (BTreeSet<String>, bool)>> {
    let mut out: BTreeMap<Level, (BTreeSet<String>, bool)> = BTreeMap::new();
    for g in list {
        if g.database.is_empty() {
            return Err(option_invalid(&g.table));
        }
        let key = (g.database.clone(), g.schema.clone(), g.table.clone());
        let e = out.entry(key).or_default();
        e.0.extend(privileges(&g.privileges)?);
        e.1 |= g.grant_option;
    }
    Ok(out)
}

/// 新建（old 为 None）或修改账户的语句：先改账户本身，再撤销和授予权限。
/// mask 为 true 时密码显示成 `'******'`，用于预览。
pub fn user_statements(
    kind: DbKind,
    info: &UserInfo,
    old: Option<&UserDef>,
    new: &UserDef,
    mask: bool,
) -> R<Vec<String>> {
    if new.name.trim().is_empty() {
        return Err(msg!("err.user.nameEmpty", "用户名不能为空"));
    }
    let g = Gen { kind, info, mask };
    let mut out = match kind {
        DbKind::Mysql => g.mysql_account(old, new)?,
        _ => g.pg_account(old, new)?,
    };
    let acct = g.account(new);
    let empty = BTreeSet::new();
    if kind == DbKind::Mysql {
        let old_global = old.map(|o| privileges(&o.global)).transpose()?.unwrap_or_default();
        let new_global = privileges(&new.global)?;
        let old_go = old.is_some_and(|o| o.global_grant);
        g.level(&mut out, "*.*", &acct, (&old_global, old_go), (&new_global, new.global_grant));
    }
    let old_grants = old.map(|o| grants(&o.grants)).transpose()?.unwrap_or_default();
    let new_grants = grants(&new.grants)?;
    let levels: BTreeSet<&Level> = old_grants.keys().chain(new_grants.keys()).collect();
    for key in levels {
        let (op, og) = old_grants.get(key).map(|(p, g)| (p, *g)).unwrap_or((&empty, false));
        let (np, ng) = new_grants.get(key).map(|(p, g)| (p, *g)).unwrap_or((&empty, false));
        g.level(&mut out, &g.on(key), &acct, (op, og), (np, ng));
    }
    Ok(out)
}

/// 删除账户的语句。
pub fn drop_user(kind: DbKind, info: &UserInfo, user: &UserDef) -> String {
    let g = Gen { kind, info, mask: false };
    match kind {
        DbKind::Mysql => format!("DROP USER {}", g.account(user)),
        _ => format!("DROP ROLE {}", g.account(user)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql_info() -> UserInfo {
        UserInfo {
            host: true,
            password_expire: true,
            lock: true,
            backslash_escapes: true,
            ..UserInfo::default()
        }
    }

    fn user(name: &str) -> UserDef {
        UserDef { name: name.into(), host: "%".into(), ..UserDef::default() }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn mysql_create() {
        let info = mysql_info();
        let mut u = user("app");
        u.password = "p'w\\".into();
        u.plugin = "caching_sha2_password".into();
        u.expire = "interval".into();
        u.expire_days = 90;
        u.locked = true;
        u.global = strs(&["PROCESS"]);
        u.grants = vec![
            Grant { database: "shop".into(), privileges: strs(&["select", "INSERT"]), ..Grant::default() },
            Grant {
                database: "shop".into(),
                table: "item".into(),
                privileges: strs(&["UPDATE"]),
                grant_option: true,
                ..Grant::default()
            },
        ];
        let s = user_statements(DbKind::Mysql, &info, None, &u, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE USER 'app'@'%' IDENTIFIED WITH caching_sha2_password BY 'p''w\\\\' \
                 PASSWORD EXPIRE INTERVAL 90 DAY ACCOUNT LOCK",
                "GRANT PROCESS ON *.* TO 'app'@'%'",
                "GRANT INSERT, SELECT ON `shop`.* TO 'app'@'%'",
                "GRANT UPDATE ON `shop`.`item` TO 'app'@'%' WITH GRANT OPTION",
            ]
        );
        let masked = user_statements(DbKind::Mysql, &info, None, &u, true).unwrap();
        assert!(masked[0].contains("BY '******'"));
    }

    #[test]
    fn mysql_alter() {
        let info = mysql_info();
        let mut old = user("app");
        old.plugin = "caching_sha2_password".into();
        old.global = strs(&["PROCESS", "RELOAD"]);
        old.grants = vec![Grant { database: "shop".into(), privileges: strs(&["SELECT"]), ..Grant::default() }];
        let mut new = old.clone();
        new.host = "localhost".into();
        new.password = "x".into();
        new.locked = true;
        new.expired = true;
        new.global = strs(&["PROCESS"]);
        new.grants[0].grant_option = true;
        new.grants.push(Grant { database: "crm".into(), privileges: strs(&["SELECT"]), ..Grant::default() });
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "RENAME USER 'app'@'%' TO 'app'@'localhost'",
                "ALTER USER 'app'@'localhost' IDENTIFIED BY 'x' ACCOUNT LOCK",
                "ALTER USER 'app'@'localhost' PASSWORD EXPIRE",
                "REVOKE RELOAD ON *.* FROM 'app'@'localhost'",
                "GRANT SELECT ON `crm`.* TO 'app'@'localhost'",
                "GRANT SELECT ON `shop`.* TO 'app'@'localhost' WITH GRANT OPTION",
            ]
        );

        let mut dropped = old.clone();
        dropped.grants.clear();
        dropped.global_grant = false;
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &dropped, false).unwrap();
        assert_eq!(s, ["REVOKE SELECT ON `shop`.* FROM 'app'@'%'"]);

        let mut go = old.clone();
        go.grants[0].privileges.clear();
        go.grants[0].grant_option = true;
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &go, false).unwrap();
        assert_eq!(
            s,
            ["REVOKE SELECT ON `shop`.* FROM 'app'@'%'", "GRANT USAGE ON `shop`.* TO 'app'@'%' WITH GRANT OPTION"]
        );
        assert!(user_statements(DbKind::Mysql, &info, Some(&old), &old, false).unwrap().is_empty());
    }

    #[test]
    fn mysql_errors() {
        let info = mysql_info();
        let old = user("app");
        let mut new = old.clone();
        new.plugin = "sha256_password".into();
        assert!(user_statements(DbKind::Mysql, &info, Some(&old), &new, false).is_err());
        let mut expired = old.clone();
        expired.expired = true;
        assert!(user_statements(DbKind::Mysql, &info, Some(&expired), &old, false).is_err());
        assert!(user_statements(DbKind::Mysql, &info, None, &user(" "), false).is_err());
        let mut bad = user("app");
        bad.global = strs(&["SELECT; DROP"]);
        assert!(user_statements(DbKind::Mysql, &info, None, &bad, false).is_err());
    }

    #[test]
    fn mariadb_identified() {
        let info = UserInfo { mariadb: true, ..mysql_info() };
        let mut u = user("app");
        u.plugin = "ed25519".into();
        u.password = "pw".into();
        let s = user_statements(DbKind::Mysql, &info, None, &u, false).unwrap();
        assert_eq!(s, ["CREATE USER 'app'@'%' IDENTIFIED VIA ed25519 USING PASSWORD('pw')"]);
    }

    #[test]
    fn postgres_role() {
        let info = UserInfo { role_attrs: true, comment: true, per_database: true, ..UserInfo::default() };
        let mut u = UserDef { name: "app".into(), login: true, password: "pw".into(), ..UserDef::default() };
        u.comment = "应用".into();
        u.grants = vec![
            Grant { database: "shop".into(), privileges: strs(&["CONNECT"]), ..Grant::default() },
            Grant {
                database: "shop".into(),
                schema: "public".into(),
                table: "item".into(),
                privileges: strs(&["SELECT", "UPDATE"]),
                grant_option: false,
            },
        ];
        let s = user_statements(DbKind::Postgres, &info, None, &u, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE ROLE \"app\" WITH LOGIN PASSWORD 'pw'",
                "COMMENT ON ROLE \"app\" IS '应用'",
                "GRANT CONNECT ON DATABASE \"shop\" TO \"app\"",
                "GRANT SELECT, UPDATE ON TABLE \"public\".\"item\" TO \"app\"",
            ]
        );

        let mut old = u.clone();
        old.password.clear();
        let mut new = old.clone();
        new.name = "web".into();
        new.conn_limit = 5;
        new.valid_until = "2030-01-01".into();
        new.comment.clear();
        new.grants[1].privileges = strs(&["SELECT"]);
        new.grants[1].grant_option = true;
        let s = user_statements(DbKind::Postgres, &info, Some(&old), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "ALTER ROLE \"app\" RENAME TO \"web\"",
                "ALTER ROLE \"web\" WITH CONNECTION LIMIT 5 VALID UNTIL '2030-01-01'",
                "COMMENT ON ROLE \"web\" IS NULL",
                "REVOKE UPDATE ON TABLE \"public\".\"item\" FROM \"web\"",
                "GRANT SELECT ON TABLE \"public\".\"item\" TO \"web\" WITH GRANT OPTION",
            ]
        );

        let mut off = new.clone();
        off.grants[1].grant_option = false;
        let s = user_statements(DbKind::Postgres, &info, Some(&new), &off, false).unwrap();
        assert_eq!(s, ["REVOKE GRANT OPTION FOR SELECT ON TABLE \"public\".\"item\" FROM \"web\""]);
        assert_eq!(drop_user(DbKind::Postgres, &info, &off), "DROP ROLE \"web\"");
    }
}
