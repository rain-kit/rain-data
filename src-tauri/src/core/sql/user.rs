//! 用户和权限：按用户和权限页的修改生成建用户、改属性、授权、授予角色和撤销的语句。

mod dameng;
mod mssql;
mod oracle;

use std::collections::{BTreeMap, BTreeSet};

pub use dameng::script as dameng_script;
pub use mssql::{drop_mapped, script as mssql_script};
pub use oracle::{ADMIN_PRIVILEGES, script as oracle_script};

use super::dml::text_literal;
use crate::core::db::DbKind;
use crate::core::schema::{
    DefaultGrant, DefaultObject, Grant, GrantLevel, RoleGrant, UserDef, UserInfo,
};
use crate::i18n::Msg;

type R<T> = Result<T, Msg>;

/// SQL 预览里代替密码显示的文字。
const MASKED: &str = "'******'";

/// SQL Server 账户的验证方式：登录名和密码、Windows、Microsoft Entra ID、不能登录的数据库用户。
pub const MSSQL_AUTH: [&str; 4] = [
    mssql::SQL_LOGIN,
    mssql::WINDOWS,
    mssql::EXTERNAL,
    mssql::NO_LOGIN,
];

/// 授权的位置：范围、库、模式、名称、列、参数。
type Key = (GrantLevel, String, String, String, String, String);

/// 成员关系的选项：ADMIN、INHERIT、SET。
type Opts = (bool, bool, bool);

struct Gen<'a> {
    kind: DbKind,
    info: &'a UserInfo,
    mask: bool,
}

impl Gen<'_> {
    fn mysql(&self) -> bool {
        self.kind == DbKind::Mysql
    }

    fn literal(&self, s: &str) -> String {
        text_literal(self.kind, s, self.info.backslash_escapes)
    }

    fn password(&self, s: &str) -> String {
        if self.mask {
            MASKED.to_string()
        } else {
            self.literal(s)
        }
    }

    fn ident(&self, s: &str) -> String {
        self.kind.quote_ident(s)
    }

    /// 授权语句里的账户：MySQL 是 `'用户'@'主机'`，MariaDB 的角色和 PostgreSQL 是带引号的名称。
    fn account(&self, u: &UserDef) -> String {
        self.grantee(u.name.trim(), &u.host, u.role)
    }

    fn grantee(&self, name: &str, host: &str, role: bool) -> String {
        match self.kind {
            DbKind::Mysql if role && self.info.mariadb => self.ident(name),
            DbKind::Mysql => {
                let h = host.trim();
                format!(
                    "{}@{}",
                    self.literal(name),
                    self.literal(if h.is_empty() { "%" } else { h })
                )
            }
            _ => self.ident(name),
        }
    }

    fn role_ref(&self, r: &RoleGrant) -> String {
        self.grantee(r.name.trim(), &r.host, true)
    }

    /// MySQL 的 IDENTIFIED 子句，插件和密码都没有时为空。
    fn identified(&self, plugin: &str, password: &str) -> R<String> {
        let plugin = plugin.trim();
        if !plugin.is_empty()
            && !plugin
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(option_invalid(plugin));
        }
        Ok(match (plugin.is_empty(), password.is_empty()) {
            (true, true) => String::new(),
            (true, false) => format!(" IDENTIFIED BY {}", self.password(password)),
            (false, true) if self.info.mariadb => format!(" IDENTIFIED VIA {plugin}"),
            (false, true) => format!(" IDENTIFIED WITH {plugin}"),
            (false, false) if self.info.mariadb => {
                format!(
                    " IDENTIFIED VIA {plugin} USING PASSWORD({})",
                    self.password(password)
                )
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

    /// 资源限制的 WITH 子句：新建时写非 0 的，修改时写变了的。
    fn limits(&self, old: Option<&UserDef>, new: &UserDef) -> String {
        if !self.info.resource_limits {
            return String::new();
        }
        let base = UserDef::default();
        let o = old.unwrap_or(&base);
        let items = [
            ("MAX_QUERIES_PER_HOUR", o.max_queries, new.max_queries),
            ("MAX_UPDATES_PER_HOUR", o.max_updates, new.max_updates),
            (
                "MAX_CONNECTIONS_PER_HOUR",
                o.max_connections,
                new.max_connections,
            ),
            (
                "MAX_USER_CONNECTIONS",
                o.max_user_connections,
                new.max_user_connections,
            ),
        ];
        let parts: Vec<String> = items
            .iter()
            .filter(|(_, a, b)| a != b)
            .map(|(k, _, b)| format!("{k} {b}"))
            .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!(" WITH {}", parts.join(" "))
        }
    }

    fn mysql_account(&self, old: Option<&UserDef>, new: &UserDef) -> R<Vec<String>> {
        let info = self.info;
        let acct = self.account(new);
        let mut out = Vec::new();
        if new.role {
            match old {
                None => out.push(format!("CREATE ROLE {acct}")),
                Some(old) => {
                    let old_acct = self.account(old);
                    if old_acct != acct {
                        if info.mariadb {
                            return Err(msg!("err.user.roleRename", "MariaDB 的角色不能改名"));
                        }
                        out.push(format!("RENAME USER {old_acct} TO {acct}"));
                    }
                }
            }
            return Ok(out);
        }
        let Some(old) = old else {
            let mut s = format!(
                "CREATE USER {acct}{}{}",
                self.identified(&new.plugin, &new.password)?,
                self.limits(None, new)
            );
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
            return Err(msg!(
                "err.user.pluginNeedsPassword",
                "修改认证插件时要同时设置新密码"
            ));
        }
        if plugin_changed || !new.password.is_empty() {
            let plugin = if plugin_changed {
                new.plugin.as_str()
            } else {
                ""
            };
            parts += &self.identified(plugin, &new.password)?;
        }
        parts += &self.limits(Some(old), new);
        if info.password_expire && (old.expire != new.expire || old.expire_days != new.expire_days)
        {
            parts += &self.expire(new)?;
        }
        if info.lock && old.locked != new.locked {
            parts += if new.locked {
                " ACCOUNT LOCK"
            } else {
                " ACCOUNT UNLOCK"
            };
        }
        if !parts.is_empty() {
            out.push(format!("ALTER USER {acct}{parts}"));
        }
        if info.password_expire && old.expired != new.expired {
            if new.expired {
                out.push(format!("ALTER USER {acct} PASSWORD EXPIRE"));
            } else if new.password.is_empty() {
                return Err(msg!(
                    "err.user.unexpireNeedsPassword",
                    "要取消密码过期，请设置新密码"
                ));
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
                attrs.push(if b {
                    name.to_string()
                } else {
                    format!("NO{name}")
                });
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
            attrs.push(format!(
                "VALID UNTIL {}",
                self.literal(if v.is_empty() { "infinity" } else { v })
            ));
        }
        let with = if attrs.is_empty() {
            String::new()
        } else {
            format!(" WITH {}", attrs.join(" "))
        };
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
            let c = if new.comment.is_empty() {
                "NULL".to_string()
            } else {
                self.literal(&new.comment)
            };
            out.push(format!("COMMENT ON ROLE {role} IS {c}"));
        }
        Ok(out)
    }

    /// 授权语句里 ON 后面的部分。
    fn on(&self, (level, database, schema, name, _, args): &Key) -> R<String> {
        let q = |s: &str| self.ident(s);
        let routine = |kw: &str| -> R<String> {
            if self.mysql() {
                Ok(format!("{kw} {}.{}", q(database), q(name)))
            } else {
                if args.contains(';') || args.contains("--") {
                    return Err(option_invalid(args));
                }
                Ok(format!("{kw} {}.{}({args})", q(schema), q(name)))
            }
        };
        Ok(match (self.mysql(), level) {
            (true, GrantLevel::Database) => format!("{}.*", q(database)),
            (true, GrantLevel::Table | GrantLevel::Column) => {
                format!("{}.{}", q(database), q(name))
            }
            (false, GrantLevel::Database) => format!("DATABASE {}", q(database)),
            (false, GrantLevel::Schema) => format!("SCHEMA {}", q(schema)),
            (false, GrantLevel::Table | GrantLevel::Column) => {
                format!("TABLE {}.{}", q(schema), q(name))
            }
            (false, GrantLevel::Sequence) => format!("SEQUENCE {}.{}", q(schema), q(name)),
            (false, GrantLevel::AllTables) => format!("ALL TABLES IN SCHEMA {}", q(schema)),
            (_, GrantLevel::Function) => routine("FUNCTION")?,
            (_, GrantLevel::Procedure) => routine("PROCEDURE")?,
            (_, l) => return Err(option_invalid(&format!("{l:?}"))),
        })
    }

    /// 一级授权的变化：先撤销再授予。column 不为空时权限写成 `SELECT (列)`。
    fn level(
        &self,
        out: &mut Vec<String>,
        on: &str,
        acct: &str,
        key: &Key,
        old: (&BTreeSet<String>, bool),
        new: (&BTreeSet<String>, bool),
    ) {
        let (level, column) = (key.0, key.4.as_str());
        let name = |p: &str| {
            if column.is_empty() {
                p.to_string()
            } else {
                format!("{p} ({})", self.ident(column))
            }
        };
        let list = |v: &[&str]| v.iter().map(|p| name(p)).collect::<Vec<_>>().join(", ");
        let (old_privs, mut old_go) = old;
        let (new_privs, mut new_go) = new;
        // MySQL 的列权限没有转授。
        if self.mysql() && level == GrantLevel::Column {
            (old_go, new_go) = (false, false);
        }
        let removed: Vec<&str> = old_privs
            .difference(new_privs)
            .map(String::as_str)
            .collect();
        let added: Vec<&str> = new_privs
            .difference(old_privs)
            .map(String::as_str)
            .collect();
        let kept: Vec<&str> = new_privs
            .intersection(old_privs)
            .map(String::as_str)
            .collect();
        let all: Vec<&str> = new_privs.iter().map(String::as_str).collect();
        let go = if new_go { " WITH GRANT OPTION" } else { "" };
        if self.mysql() {
            // MySQL 的转授权限属于整级，不跟着某个权限。
            let mut revoke: Vec<String> = removed.iter().map(|p| name(p)).collect();
            if old_go && !new_go {
                revoke.push("GRANT OPTION".into());
            }
            if !revoke.is_empty() {
                out.push(format!("REVOKE {} ON {on} FROM {acct}", revoke.join(", ")));
            }
            let usage = matches!(level, GrantLevel::Database | GrantLevel::Table);
            let grant: Vec<&str> = if new_go && !old_go {
                if all.is_empty() && usage {
                    vec!["USAGE"]
                } else {
                    all
                }
            } else {
                added
            };
            if !grant.is_empty() {
                out.push(format!("GRANT {} ON {on} TO {acct}{go}", list(&grant)));
            }
            return;
        }
        if !removed.is_empty() {
            out.push(format!("REVOKE {} ON {on} FROM {acct}", list(&removed)));
        }
        if old_go && !new_go && !kept.is_empty() {
            out.push(format!(
                "REVOKE GRANT OPTION FOR {} ON {on} FROM {acct}",
                list(&kept)
            ));
        }
        let grant = if new_go && !old_go { all } else { added };
        if !grant.is_empty() {
            out.push(format!("GRANT {} ON {on} TO {acct}{go}", list(&grant)));
        }
    }

    /// 成员关系的选项：没有 INHERIT、SET 选项的数据库里后两项总是 true。
    fn options(&self, r: &RoleGrant) -> Opts {
        if self.info.role_options {
            (r.admin, r.inherit, r.set)
        } else {
            (r.admin, true, true)
        }
    }

    /// 一个角色授予关系的变化；None 表示没有授予。
    fn membership(
        &self,
        out: &mut Vec<String>,
        role: &str,
        to: &str,
        old: Option<Opts>,
        new: Option<Opts>,
    ) {
        match (old, new) {
            (Some(_), None) => out.push(format!("REVOKE {role} FROM {to}")),
            (None, Some((admin, inherit, set))) => {
                let with = if self.info.role_options {
                    let mut o = Vec::new();
                    if admin {
                        o.push("ADMIN TRUE");
                    }
                    o.push(if inherit {
                        "INHERIT TRUE"
                    } else {
                        "INHERIT FALSE"
                    });
                    if !set {
                        o.push("SET FALSE");
                    }
                    format!(" WITH {}", o.join(", "))
                } else if admin {
                    " WITH ADMIN OPTION".to_string()
                } else {
                    String::new()
                };
                out.push(format!("GRANT {role} TO {to}{with}"));
            }
            (Some(o), Some(n)) if self.mysql() && !self.info.mariadb => {
                if o.0 && !n.0 {
                    out.push(format!("REVOKE {role} FROM {to}"));
                    out.push(format!("GRANT {role} TO {to}"));
                } else if !o.0 && n.0 {
                    out.push(format!("GRANT {role} TO {to} WITH ADMIN OPTION"));
                }
            }
            (Some(o), Some(n)) => {
                let changes = [
                    (o.0, n.0, "ADMIN"),
                    (o.1, n.1, "INHERIT"),
                    (o.2, n.2, "SET"),
                ];
                let on: Vec<&str> = changes
                    .iter()
                    .filter(|(a, b, _)| !a && *b)
                    .map(|c| c.2)
                    .collect();
                if !on.is_empty() {
                    let with = if self.info.role_options {
                        on.iter()
                            .map(|k| format!("{k} TRUE"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        "ADMIN OPTION".to_string()
                    };
                    out.push(format!("GRANT {role} TO {to} WITH {with}"));
                }
                for (_, _, k) in changes.iter().filter(|(a, b, _)| *a && !b) {
                    out.push(format!("REVOKE {k} OPTION FOR {role} FROM {to}"));
                }
            }
            _ => {}
        }
    }

    fn roles(
        &self,
        out: &mut Vec<String>,
        acct: &str,
        old: &[RoleGrant],
        new: &[RoleGrant],
    ) -> R<()> {
        let map = |l: &[RoleGrant]| -> R<BTreeMap<String, Opts>> {
            let mut m = BTreeMap::new();
            for r in l {
                if r.name.trim().is_empty() {
                    return Err(msg!("err.user.nameEmpty", "用户名不能为空"));
                }
                m.insert(self.role_ref(r), self.options(r));
            }
            Ok(m)
        };
        let (o, n) = (map(old)?, map(new)?);
        let keys: BTreeSet<&String> = o.keys().chain(n.keys()).collect();
        for k in keys {
            self.membership(out, k, acct, o.get(k).copied(), n.get(k).copied());
        }
        if !self.info.default_roles {
            return Ok(());
        }
        let defaults = |l: &[RoleGrant]| {
            l.iter()
                .filter(|r| r.default)
                .map(|r| self.role_ref(r))
                .collect::<BTreeSet<_>>()
        };
        let (od, nd) = (defaults(old), defaults(new));
        if od == nd {
            return Ok(());
        }
        let list = if nd.is_empty() {
            "NONE".to_string()
        } else {
            nd.iter().cloned().collect::<Vec<_>>().join(", ")
        };
        if self.info.single_default_role {
            if nd.len() > 1 {
                return Err(msg!("err.user.singleDefaultRole", "只能选一个默认角色"));
            }
            out.push(format!("SET DEFAULT ROLE {list} FOR {acct}"));
        } else {
            out.push(format!("SET DEFAULT ROLE {list} TO {acct}"));
        }
        Ok(())
    }

    fn members(&self, out: &mut Vec<String>, role: &str, old: &[RoleGrant], new: &[RoleGrant]) {
        let map = |l: &[RoleGrant]| {
            l.iter()
                .map(|r| (self.ident(r.name.trim()), self.options(r)))
                .collect::<BTreeMap<_, _>>()
        };
        let (o, n) = (map(old), map(new));
        let keys: BTreeSet<&String> = o.keys().chain(n.keys()).collect();
        for k in keys {
            self.membership(out, role, k, o.get(k).copied(), n.get(k).copied());
        }
    }
}

fn option_invalid(value: &str) -> Msg {
    msg!("err.user.optionInvalid", "选项无效：{value}", value)
}

/// 权限名统一成大写，只能是字母、下划线和空格。
fn privileges(list: &[String]) -> R<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for p in list {
        let name = p
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c == ' ')
        {
            return Err(msg!(
                "err.user.privilegeInvalid",
                "权限名无效：{name}",
                name = p
            ));
        }
        out.insert(name);
    }
    Ok(out)
}

fn grant_key(g: &Grant) -> Key {
    (
        g.level,
        g.database.clone(),
        g.schema.clone(),
        g.name.clone(),
        g.column.clone(),
        g.args.clone(),
    )
}

fn grants(list: &[Grant], kind: DbKind) -> R<BTreeMap<Key, (BTreeSet<String>, bool)>> {
    let mut out: BTreeMap<Key, (BTreeSet<String>, bool)> = BTreeMap::new();
    for g in list {
        let needs_name = !matches!(
            g.level,
            GrantLevel::Database | GrantLevel::Schema | GrantLevel::AllTables
        );
        let needs_schema = kind != DbKind::Mysql && g.level != GrantLevel::Database;
        if g.database.is_empty()
            || (needs_name && g.name.is_empty())
            || (needs_schema && g.schema.is_empty())
            || (g.level == GrantLevel::Column && g.column.is_empty())
        {
            return Err(option_invalid(&format!("{}.{}", g.database, g.name)));
        }
        let e = out.entry(grant_key(g)).or_default();
        e.0.extend(privileges(&g.privileges)?);
        e.1 |= g.grant_option;
    }
    Ok(out)
}

/// 新建（old 为 None）或修改账户的语句：先改账户本身，再改角色，最后撤销和授予权限。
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
    if kind == DbKind::Oracle {
        return oracle::statements(info, old, new, mask, None);
    }
    if kind == DbKind::Dameng {
        return dameng::statements(info, old, new, mask, None);
    }
    if kind == DbKind::Mssql {
        return mssql::statements(info, old, new, mask, None);
    }
    let g = Gen { kind, info, mask };
    let mut out = match kind {
        DbKind::Mysql => g.mysql_account(old, new)?,
        _ => g.pg_account(old, new)?,
    };
    let acct = g.account(new);
    let empty = BTreeSet::new();
    if info.roles {
        g.roles(
            &mut out,
            &acct,
            old.map(|o| o.roles.as_slice()).unwrap_or_default(),
            &new.roles,
        )?;
    }
    if info.members {
        g.members(
            &mut out,
            &acct,
            old.map(|o| o.members.as_slice()).unwrap_or_default(),
            &new.members,
        );
    }
    if kind == DbKind::Mysql {
        let old_global = old
            .map(|o| privileges(&o.global))
            .transpose()?
            .unwrap_or_default();
        let new_global = privileges(&new.global)?;
        let old_go = old.is_some_and(|o| o.global_grant);
        let key: Key = Default::default();
        g.level(
            &mut out,
            "*.*",
            &acct,
            &key,
            (&old_global, old_go),
            (&new_global, new.global_grant),
        );
    }
    let mut old_grants = old
        .map(|o| grants(&o.grants, kind))
        .transpose()?
        .unwrap_or_default();
    old_grants.retain(|k, _| k.0 != GrantLevel::AllTables);
    let new_grants = grants(&new.grants, kind)?;
    // 撤销表上的权限时数据库会一并撤销各列上的同名权限：列上原来的这些权限当作已经没有，要保留的重新授予。
    let table_revoked: Vec<(Key, BTreeSet<String>)> = old_grants
        .iter()
        .filter(|(k, _)| k.0 == GrantLevel::Table)
        .map(|(k, (p, _))| {
            (
                k.clone(),
                p.difference(new_grants.get(k).map_or(&empty, |v| &v.0))
                    .cloned()
                    .collect(),
            )
        })
        .collect();
    for (t, revoked) in table_revoked {
        for (k, (p, _)) in old_grants.iter_mut() {
            if k.0 == GrantLevel::Column && (&k.1, &k.2, &k.3) == (&t.1, &t.2, &t.3) {
                p.retain(|x| !revoked.contains(x));
            }
        }
    }
    let keys: BTreeSet<&Key> = old_grants.keys().chain(new_grants.keys()).collect();
    for key in keys {
        let (op, og) = old_grants
            .get(key)
            .map(|(p, g)| (p, *g))
            .unwrap_or((&empty, false));
        let (np, ng) = new_grants
            .get(key)
            .map(|(p, g)| (p, *g))
            .unwrap_or((&empty, false));
        g.level(&mut out, &g.on(key)?, &acct, key, (op, og), (np, ng));
    }
    if !info.default_privileges.is_empty() {
        g.defaults(
            &mut out,
            &acct,
            old.map(|o| o.default_grants.as_slice()).unwrap_or_default(),
            &new.default_grants,
        )?;
    }
    Ok(out)
}

type DefaultKey = (String, String, DefaultObject);

fn default_grants(list: &[DefaultGrant]) -> R<BTreeMap<DefaultKey, (BTreeSet<String>, bool)>> {
    let mut out: BTreeMap<DefaultKey, (BTreeSet<String>, bool)> = BTreeMap::new();
    for d in list {
        let (owner, schema) = (d.owner.trim(), d.schema.trim());
        // 模式本身的默认权限不能限定在某个模式里。
        if owner.is_empty() || (d.object == DefaultObject::Schemas && !schema.is_empty()) {
            return Err(option_invalid(&format!("{owner}.{schema}")));
        }
        let e = out
            .entry((owner.to_string(), schema.to_string(), d.object))
            .or_default();
        e.0.extend(privileges(&d.privileges)?);
        e.1 |= d.grant_option;
    }
    Ok(out)
}

impl Gen<'_> {
    /// PostgreSQL 默认权限的变化：`ALTER DEFAULT PRIVILEGES FOR ROLE 所有者 [IN SCHEMA 模式]` 加上授予或撤销。
    fn defaults(
        &self,
        out: &mut Vec<String>,
        acct: &str,
        old: &[DefaultGrant],
        new: &[DefaultGrant],
    ) -> R<()> {
        let (o, n) = (default_grants(old)?, default_grants(new)?);
        let empty = BTreeSet::new();
        let keys: BTreeSet<&DefaultKey> = o.keys().chain(n.keys()).collect();
        for key in keys {
            let (owner, schema, object) = key;
            let (op, og) = o.get(key).map(|(p, g)| (p, *g)).unwrap_or((&empty, false));
            let (np, ng) = n.get(key).map(|(p, g)| (p, *g)).unwrap_or((&empty, false));
            let mut stmts = Vec::new();
            let on = match object {
                DefaultObject::Tables => "TABLES",
                DefaultObject::Sequences => "SEQUENCES",
                DefaultObject::Functions => "FUNCTIONS",
                DefaultObject::Types => "TYPES",
                DefaultObject::Schemas => "SCHEMAS",
            };
            self.level(&mut stmts, on, acct, &Key::default(), (op, og), (np, ng));
            let scope = if schema.is_empty() {
                String::new()
            } else {
                format!(" IN SCHEMA {}", self.ident(schema))
            };
            for s in stmts {
                out.push(format!(
                    "ALTER DEFAULT PRIVILEGES FOR ROLE {}{scope} {s}",
                    self.ident(owner)
                ));
            }
        }
        Ok(())
    }
}

/// 删除账户的语句。cascade 时连同它拥有的对象一起删除，只用于 Oracle 和达梦的用户。
pub fn drop_user(kind: DbKind, info: &UserInfo, user: &UserDef, cascade: bool) -> String {
    let g = Gen {
        kind,
        info,
        mask: false,
    };
    let acct = g.account(user);
    match kind {
        DbKind::Mssql => mssql::drop(user),
        DbKind::Mysql if user.role => format!("DROP ROLE {acct}"),
        DbKind::Mysql => format!("DROP USER {acct}"),
        DbKind::Oracle | DbKind::Dameng if !user.role => {
            format!("DROP USER {acct}{}", if cascade { " CASCADE" } else { "" })
        }
        _ => format!("DROP ROLE {acct}"),
    }
}

/// PostgreSQL 删除角色前在每个库里执行：把它拥有的对象转给 to（为空时不转），再删掉它剩下拥有的对象和授权。
pub fn release_owned(user: &UserDef, to: &str) -> Vec<String> {
    let q = |s: &str| DbKind::Postgres.quote_ident(s.trim());
    let mut out = Vec::new();
    if !to.trim().is_empty() {
        out.push(format!("REASSIGN OWNED BY {} TO {}", q(&user.name), q(to)));
    }
    out.push(format!("DROP OWNED BY {}", q(&user.name)));
    out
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
            roles: true,
            role_host: true,
            default_roles: true,
            resource_limits: true,
            ..UserInfo::default()
        }
    }

    fn pg_info() -> UserInfo {
        UserInfo {
            role_attrs: true,
            comment: true,
            per_database: true,
            roles: true,
            members: true,
            ..UserInfo::default()
        }
    }

    fn user(name: &str) -> UserDef {
        UserDef {
            name: name.into(),
            host: "%".into(),
            ..UserDef::default()
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn grant(
        level: GrantLevel,
        database: &str,
        schema: &str,
        name: &str,
        privileges: &[&str],
    ) -> Grant {
        Grant {
            level,
            database: database.into(),
            schema: schema.into(),
            name: name.into(),
            privileges: strs(privileges),
            ..Grant::default()
        }
    }

    fn role(name: &str, host: &str, admin: bool, default: bool) -> RoleGrant {
        RoleGrant {
            name: name.into(),
            host: host.into(),
            admin,
            default,
            ..RoleGrant::default()
        }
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
        u.max_user_connections = 5;
        u.global = strs(&["PROCESS"]);
        u.grants = vec![
            grant(GrantLevel::Database, "shop", "", "", &["select", "INSERT"]),
            Grant {
                grant_option: true,
                ..grant(GrantLevel::Table, "shop", "", "item", &["UPDATE"])
            },
            Grant {
                column: "na`me".into(),
                ..grant(
                    GrantLevel::Column,
                    "shop",
                    "",
                    "item",
                    &["SELECT", "UPDATE"],
                )
            },
            grant(GrantLevel::Procedure, "shop", "", "p1", &["EXECUTE"]),
        ];
        let s = user_statements(DbKind::Mysql, &info, None, &u, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE USER 'app'@'%' IDENTIFIED WITH caching_sha2_password BY 'p''w\\\\' \
                 WITH MAX_USER_CONNECTIONS 5 PASSWORD EXPIRE INTERVAL 90 DAY ACCOUNT LOCK",
                "GRANT PROCESS ON *.* TO 'app'@'%'",
                "GRANT INSERT, SELECT ON `shop`.* TO 'app'@'%'",
                "GRANT UPDATE ON `shop`.`item` TO 'app'@'%' WITH GRANT OPTION",
                "GRANT SELECT (`na``me`), UPDATE (`na``me`) ON `shop`.`item` TO 'app'@'%'",
                "GRANT EXECUTE ON PROCEDURE `shop`.`p1` TO 'app'@'%'",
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
        old.grants = vec![grant(GrantLevel::Database, "shop", "", "", &["SELECT"])];
        let mut new = old.clone();
        new.host = "localhost".into();
        new.password = "x".into();
        new.locked = true;
        new.expired = true;
        new.max_queries = 100;
        new.global = strs(&["PROCESS"]);
        new.grants[0].grant_option = true;
        new.grants
            .push(grant(GrantLevel::Database, "crm", "", "", &["SELECT"]));
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "RENAME USER 'app'@'%' TO 'app'@'localhost'",
                "ALTER USER 'app'@'localhost' IDENTIFIED BY 'x' WITH MAX_QUERIES_PER_HOUR 100 ACCOUNT LOCK",
                "ALTER USER 'app'@'localhost' PASSWORD EXPIRE",
                "REVOKE RELOAD ON *.* FROM 'app'@'localhost'",
                "GRANT SELECT ON `crm`.* TO 'app'@'localhost'",
                "GRANT SELECT ON `shop`.* TO 'app'@'localhost' WITH GRANT OPTION",
            ]
        );

        let mut dropped = old.clone();
        dropped.grants.clear();
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &dropped, false).unwrap();
        assert_eq!(s, ["REVOKE SELECT ON `shop`.* FROM 'app'@'%'"]);

        let mut go = old.clone();
        go.grants[0].privileges.clear();
        go.grants[0].grant_option = true;
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &go, false).unwrap();
        assert_eq!(
            s,
            [
                "REVOKE SELECT ON `shop`.* FROM 'app'@'%'",
                "GRANT USAGE ON `shop`.* TO 'app'@'%' WITH GRANT OPTION"
            ]
        );
        // 通配库名原样写进反引号里。
        let mut wild = old.clone();
        wild.grants = vec![grant(GrantLevel::Database, "test\\_%", "", "", &["SELECT"])];
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &wild, false).unwrap();
        assert_eq!(s[1], "GRANT SELECT ON `test\\_%`.* TO 'app'@'%'");
        assert!(
            user_statements(DbKind::Mysql, &info, Some(&old), &old, false)
                .unwrap()
                .is_empty()
        );

        // 撤销表上的 UPDATE 会连带撤销列上的，要保留的列权限重新授予。
        let mut cols = old.clone();
        cols.grants = vec![
            grant(GrantLevel::Table, "shop", "", "item", &["UPDATE"]),
            Grant {
                column: "name".into(),
                ..grant(
                    GrantLevel::Column,
                    "shop",
                    "",
                    "item",
                    &["SELECT", "UPDATE"],
                )
            },
        ];
        let mut only_col = cols.clone();
        only_col.grants.remove(0);
        let s = user_statements(DbKind::Mysql, &info, Some(&cols), &only_col, false).unwrap();
        assert_eq!(
            s,
            [
                "REVOKE UPDATE ON `shop`.`item` FROM 'app'@'%'",
                "GRANT UPDATE (`name`) ON `shop`.`item` TO 'app'@'%'"
            ]
        );
    }

    #[test]
    fn mysql_roles() {
        let info = mysql_info();
        let mut r = user("reader");
        r.role = true;
        r.grants = vec![grant(GrantLevel::Database, "shop", "", "", &["SELECT"])];
        let s = user_statements(DbKind::Mysql, &info, None, &r, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE ROLE 'reader'@'%'",
                "GRANT SELECT ON `shop`.* TO 'reader'@'%'"
            ]
        );

        let old = UserDef {
            roles: vec![
                role("reader", "%", true, true),
                role("ops", "%", false, false),
            ],
            ..user("app")
        };
        let mut new = old.clone();
        new.roles = vec![
            role("reader", "%", false, false),
            role("writer", "%", false, true),
        ];
        let s = user_statements(DbKind::Mysql, &info, Some(&old), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "REVOKE 'ops'@'%' FROM 'app'@'%'",
                "REVOKE 'reader'@'%' FROM 'app'@'%'",
                "GRANT 'reader'@'%' TO 'app'@'%'",
                "GRANT 'writer'@'%' TO 'app'@'%'",
                "SET DEFAULT ROLE 'writer'@'%' TO 'app'@'%'",
            ]
        );
        assert_eq!(
            drop_user(DbKind::Mysql, &info, &r, false),
            "DROP ROLE 'reader'@'%'"
        );
    }

    #[test]
    fn mariadb_roles() {
        let info = UserInfo {
            mariadb: true,
            role_host: false,
            single_default_role: true,
            ..mysql_info()
        };
        let mut u = user("app");
        u.plugin = "ed25519".into();
        u.password = "pw".into();
        u.roles = vec![role("reader", "", true, true)];
        let s = user_statements(DbKind::Mysql, &info, None, &u, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE USER 'app'@'%' IDENTIFIED VIA ed25519 USING PASSWORD('pw')",
                "GRANT `reader` TO 'app'@'%' WITH ADMIN OPTION",
                "SET DEFAULT ROLE `reader` FOR 'app'@'%'",
            ]
        );
        let mut off = u.clone();
        off.password.clear();
        let mut next = off.clone();
        next.roles[0].admin = false;
        next.roles[0].default = false;
        let s = user_statements(DbKind::Mysql, &info, Some(&off), &next, false).unwrap();
        assert_eq!(
            s,
            [
                "REVOKE ADMIN OPTION FOR `reader` FROM 'app'@'%'",
                "SET DEFAULT ROLE NONE FOR 'app'@'%'"
            ]
        );
        let mut two = off.clone();
        two.roles.push(role("writer", "", false, true));
        assert!(user_statements(DbKind::Mysql, &info, Some(&off), &two, false).is_err());

        let r = UserDef {
            name: "reader".into(),
            role: true,
            ..UserDef::default()
        };
        assert_eq!(
            user_statements(DbKind::Mysql, &info, None, &r, false).unwrap(),
            ["CREATE ROLE `reader`"]
        );
        let renamed = UserDef {
            name: "r2".into(),
            ..r.clone()
        };
        assert!(user_statements(DbKind::Mysql, &info, Some(&r), &renamed, false).is_err());
        assert_eq!(
            drop_user(DbKind::Mysql, &info, &r, false),
            "DROP ROLE `reader`"
        );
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
        let mut no_table = user("app");
        no_table.grants = vec![grant(GrantLevel::Table, "shop", "", "", &["SELECT"])];
        assert!(user_statements(DbKind::Mysql, &info, None, &no_table, false).is_err());
        let mut schema = user("app");
        schema.grants = vec![grant(GrantLevel::Schema, "shop", "", "", &["USAGE"])];
        assert!(user_statements(DbKind::Mysql, &info, None, &schema, false).is_err());
    }

    #[test]
    fn postgres_role() {
        let info = pg_info();
        let mut u = UserDef {
            name: "app".into(),
            login: true,
            password: "pw".into(),
            ..UserDef::default()
        };
        u.comment = "应用".into();
        u.grants = vec![
            grant(GrantLevel::Database, "shop", "", "", &["CONNECT"]),
            grant(GrantLevel::Schema, "shop", "public", "", &["USAGE"]),
            grant(
                GrantLevel::Table,
                "shop",
                "public",
                "item",
                &["SELECT", "UPDATE"],
            ),
            Grant {
                column: "price".into(),
                ..grant(GrantLevel::Column, "shop", "public", "item", &["UPDATE"])
            },
            grant(
                GrantLevel::Sequence,
                "shop",
                "public",
                "item_id_seq",
                &["USAGE"],
            ),
            Grant {
                args: "integer, text".into(),
                ..grant(GrantLevel::Function, "shop", "public", "f", &["EXECUTE"])
            },
            grant(GrantLevel::AllTables, "shop", "sales", "", &["SELECT"]),
        ];
        u.roles = vec![role("readers", "", false, false)];
        u.members = vec![role("bob", "", true, false)];
        let s = user_statements(DbKind::Postgres, &info, None, &u, false).unwrap();
        assert_eq!(
            s,
            [
                "CREATE ROLE \"app\" WITH LOGIN PASSWORD 'pw'",
                "COMMENT ON ROLE \"app\" IS '应用'",
                "GRANT \"readers\" TO \"app\"",
                "GRANT \"app\" TO \"bob\" WITH ADMIN OPTION",
                "GRANT CONNECT ON DATABASE \"shop\" TO \"app\"",
                "GRANT USAGE ON SCHEMA \"public\" TO \"app\"",
                "GRANT SELECT, UPDATE ON TABLE \"public\".\"item\" TO \"app\"",
                "GRANT UPDATE (\"price\") ON TABLE \"public\".\"item\" TO \"app\"",
                "GRANT USAGE ON SEQUENCE \"public\".\"item_id_seq\" TO \"app\"",
                "GRANT EXECUTE ON FUNCTION \"public\".\"f\"(integer, text) TO \"app\"",
                "GRANT SELECT ON ALL TABLES IN SCHEMA \"sales\" TO \"app\"",
            ]
        );

        let mut old = u.clone();
        old.password.clear();
        old.grants.retain(|g| g.level != GrantLevel::AllTables);
        let mut new = old.clone();
        new.name = "web".into();
        new.conn_limit = 5;
        new.valid_until = "2030-01-01".into();
        new.comment.clear();
        new.grants.retain(|g| g.level == GrantLevel::Table);
        new.grants[0].privileges = strs(&["SELECT"]);
        new.grants[0].grant_option = true;
        new.roles.clear();
        new.members[0].admin = false;
        let s = user_statements(DbKind::Postgres, &info, Some(&old), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "ALTER ROLE \"app\" RENAME TO \"web\"",
                "ALTER ROLE \"web\" WITH CONNECTION LIMIT 5 VALID UNTIL '2030-01-01'",
                "COMMENT ON ROLE \"web\" IS NULL",
                "REVOKE \"readers\" FROM \"web\"",
                "REVOKE ADMIN OPTION FOR \"web\" FROM \"bob\"",
                "REVOKE CONNECT ON DATABASE \"shop\" FROM \"web\"",
                "REVOKE USAGE ON SCHEMA \"public\" FROM \"web\"",
                "REVOKE UPDATE ON TABLE \"public\".\"item\" FROM \"web\"",
                "GRANT SELECT ON TABLE \"public\".\"item\" TO \"web\" WITH GRANT OPTION",
                "REVOKE USAGE ON SEQUENCE \"public\".\"item_id_seq\" FROM \"web\"",
                "REVOKE EXECUTE ON FUNCTION \"public\".\"f\"(integer, text) FROM \"web\"",
            ]
        );

        let mut off = new.clone();
        off.grants[0].grant_option = false;
        let s = user_statements(DbKind::Postgres, &info, Some(&new), &off, false).unwrap();
        assert_eq!(
            s,
            ["REVOKE GRANT OPTION FOR SELECT ON TABLE \"public\".\"item\" FROM \"web\""]
        );
        assert_eq!(
            drop_user(DbKind::Postgres, &info, &off, false),
            "DROP ROLE \"web\""
        );
        assert_eq!(
            release_owned(&off, "postgres"),
            [
                "REASSIGN OWNED BY \"web\" TO \"postgres\"",
                "DROP OWNED BY \"web\""
            ]
        );
        let mut bad = off.clone();
        bad.grants = vec![Grant {
            args: "int); DROP TABLE x; --".into(),
            ..grant(GrantLevel::Function, "shop", "public", "f", &["EXECUTE"])
        }];
        assert!(user_statements(DbKind::Postgres, &info, Some(&off), &bad, false).is_err());
    }

    #[test]
    fn postgres_options_and_defaults() {
        let info = UserInfo {
            role_options: true,
            default_privileges: vec![crate::core::schema::DefaultInfo {
                object: DefaultObject::Tables,
                privileges: strs(&["SELECT"]),
            }],
            ..pg_info()
        };
        let base = UserDef {
            name: "app".into(),
            ..UserDef::default()
        };
        let mut new = base.clone();
        new.roles = vec![RoleGrant {
            inherit: false,
            ..role("readers", "", false, false)
        }];
        new.members = vec![RoleGrant {
            set: false,
            ..role("bob", "", true, false)
        }];
        new.default_grants = vec![
            DefaultGrant {
                owner: "owner".into(),
                schema: "public".into(),
                privileges: strs(&["SELECT"]),
                ..DefaultGrant::default()
            },
            DefaultGrant {
                owner: "owner".into(),
                object: DefaultObject::Sequences,
                privileges: strs(&["USAGE"]),
                grant_option: true,
                ..DefaultGrant::default()
            },
        ];
        let s = user_statements(DbKind::Postgres, &info, Some(&base), &new, false).unwrap();
        assert_eq!(
            s,
            [
                "GRANT \"readers\" TO \"app\" WITH INHERIT FALSE",
                "GRANT \"app\" TO \"bob\" WITH ADMIN TRUE, INHERIT TRUE, SET FALSE",
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"owner\" GRANT USAGE ON SEQUENCES TO \"app\" WITH GRANT OPTION",
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"owner\" IN SCHEMA \"public\" GRANT SELECT ON TABLES TO \"app\"",
            ]
        );

        let mut next = new.clone();
        next.roles[0].inherit = true;
        next.roles[0].set = false;
        next.members[0].admin = false;
        next.members[0].set = true;
        next.default_grants.remove(1);
        next.default_grants[0].privileges = strs(&["INSERT", "SELECT"]);
        let s = user_statements(DbKind::Postgres, &info, Some(&new), &next, false).unwrap();
        assert_eq!(
            s,
            [
                "GRANT \"readers\" TO \"app\" WITH INHERIT TRUE",
                "REVOKE SET OPTION FOR \"readers\" FROM \"app\"",
                "GRANT \"app\" TO \"bob\" WITH SET TRUE",
                "REVOKE ADMIN OPTION FOR \"app\" FROM \"bob\"",
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"owner\" REVOKE USAGE ON SEQUENCES FROM \"app\"",
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"owner\" IN SCHEMA \"public\" GRANT INSERT ON TABLES TO \"app\"",
            ]
        );

        // 没有选项的版本里 INHERIT、SET 不参与比较。
        let old_pg = pg_info();
        assert!(
            user_statements(
                DbKind::Postgres,
                &old_pg,
                Some(&new),
                &UserDef {
                    default_grants: Vec::new(),
                    ..next.clone()
                },
                false
            )
            .unwrap()
            .iter()
            .all(|s| !s.contains("INHERIT") && !s.contains("SET OPTION"))
        );
        let bad = UserDef {
            default_grants: vec![DefaultGrant {
                owner: "o".into(),
                schema: "s".into(),
                object: DefaultObject::Schemas,
                ..DefaultGrant::default()
            }],
            ..base.clone()
        };
        assert!(user_statements(DbKind::Postgres, &info, None, &bad, false).is_err());
    }
}
