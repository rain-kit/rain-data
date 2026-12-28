//! SQL Server 的登录名、数据库用户、角色和权限。
//!
//! 账户分两级：`host` 为空的是登录名和服务器角色，权限在整个服务器上，同时可以编辑它在 `database` 里对应的用户；
//! `host` 是数据库名的是只属于这个库的用户和角色。服务器一级的权限只能在 master 里授予，所以语句里带着 `USE`；
//! Azure SQL Database 不能切换数据库，由会话直接连到要改的库。

use std::collections::{BTreeMap, BTreeSet};

use super::{Key, MASKED, R, grant_key, option_invalid, privileges};
use crate::core::db::DbKind;
use crate::core::schema::{Grant, GrantLevel, RoleGrant, UserDef, UserInfo};
use crate::core::sql::dml::text_literal;

/// 登录名和用户的验证方式，放在 `UserDef.plugin` 里。
pub const SQL_LOGIN: &str = "SQL";
pub const WINDOWS: &str = "WINDOWS";
pub const EXTERNAL: &str = "EXTERNAL PROVIDER";
/// 数据库用户没有对应的登录名，也不能登录。
pub const NO_LOGIN: &str = "WITHOUT LOGIN";

/// 一项权限的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Grant,
    /// 可以转授。
    GrantOption,
    Deny,
}

type States = BTreeMap<String, State>;

pub(super) fn q(s: &str) -> String {
    DbKind::Mssql.quote_ident(s.trim())
}

fn lit(s: &str) -> String {
    text_literal(DbKind::Mssql, s, false)
}

fn states(privs: &[String], grantable: &[String], denied: &[String]) -> R<States> {
    let mut out = States::new();
    for p in privileges(privs)? {
        out.insert(p, State::Grant);
    }
    for p in privileges(grantable)? {
        out.insert(p, State::GrantOption);
    }
    for p in privileges(denied)? {
        out.insert(p, State::Deny);
    }
    Ok(out)
}

/// 一个范围上各项权限的变化。on 是带前导空格的 `ON ...`，服务器和数据库一级为空。
/// column 不为空时权限写成 `SELECT ([列])`。forced 里的权限即使没有变化也重新写一次。
fn changes(
    out: &mut Vec<String>,
    on: &str,
    to: &str,
    column: &str,
    (old, new): (&States, &States),
    forced: &BTreeSet<String>,
) {
    // 同样的动作合并成一条语句，撤销在前。
    let mut groups: BTreeMap<u8, Vec<String>> = BTreeMap::new();
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for p in names {
        let (o, n) = (old.get(p).copied(), new.get(p).copied());
        if o == n && !forced.contains(p) {
            continue;
        }
        let had_option = o == Some(State::GrantOption);
        let action = match n {
            None if had_option => 1,
            None => 0,
            Some(State::Grant) if had_option => 2,
            Some(State::Grant) => 5,
            Some(State::GrantOption) => 6,
            Some(State::Deny) if had_option => 4,
            Some(State::Deny) => 3,
        };
        let name = if column.is_empty() {
            p.clone()
        } else {
            format!("{p} ({})", q(column))
        };
        groups.entry(action).or_default().push(name);
    }
    for (action, names) in groups {
        let p = names.join(", ");
        out.push(match action {
            0 => format!("REVOKE {p}{on} FROM {to}"),
            1 => format!("REVOKE {p}{on} FROM {to} CASCADE"),
            2 => format!("REVOKE GRANT OPTION FOR {p}{on} FROM {to} CASCADE"),
            3 => format!("DENY {p}{on} TO {to}"),
            4 => format!("DENY {p}{on} TO {to} CASCADE"),
            5 => format!("GRANT {p}{on} TO {to}"),
            _ => format!("GRANT {p}{on} TO {to} WITH GRANT OPTION"),
        });
    }
}

fn on(key: &Key) -> R<String> {
    let (level, _, schema, name, _, _) = key;
    let object = format!(" ON OBJECT::{}.{}", q(schema), q(name));
    Ok(match level {
        GrantLevel::Database => String::new(),
        GrantLevel::Schema => format!(" ON SCHEMA::{}", q(schema)),
        GrantLevel::Table
        | GrantLevel::Column
        | GrantLevel::Sequence
        | GrantLevel::Function
        | GrantLevel::Procedure => object,
        GrantLevel::Type => format!(" ON TYPE::{}.{}", q(schema), q(name)),
        l => return Err(option_invalid(&format!("{l:?}"))),
    })
}

fn grants(list: &[Grant]) -> R<BTreeMap<Key, States>> {
    let mut out: BTreeMap<Key, States> = BTreeMap::new();
    for g in list {
        let needs_name = !matches!(g.level, GrantLevel::Database | GrantLevel::Schema);
        if (g.level != GrantLevel::Database && g.schema.is_empty())
            || (needs_name && g.name.is_empty())
            || (g.level == GrantLevel::Column && g.column.is_empty())
        {
            return Err(option_invalid(&format!("{}.{}", g.schema, g.name)));
        }
        let mut key = grant_key(g);
        // 只有当前库的授权。
        key.1.clear();
        out.entry(key)
            .or_default()
            .extend(states(&g.privileges, &g.grantable, &g.denied)?);
    }
    Ok(out)
}

fn object_grants(out: &mut Vec<String>, to: &str, old: &[Grant], new: &[Grant]) -> R<()> {
    let (old, new) = (grants(old)?, grants(new)?);
    let empty = States::new();
    let none = BTreeSet::new();
    // 表上的权限变化时，列上的同名权限会被清掉，要保留的重新写一次。
    let mut touched: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
    let keys: BTreeSet<&Key> = old.keys().chain(new.keys()).collect();
    for key in keys {
        let (o, n) = (
            old.get(key).unwrap_or(&empty),
            new.get(key).unwrap_or(&empty),
        );
        let table = (key.2.as_str(), key.3.as_str());
        let forced = if key.0 == GrantLevel::Column {
            touched.get(&table).unwrap_or(&none)
        } else {
            &none
        };
        changes(out, &on(key)?, to, &key.4, (o, n), forced);
        if key.0 == GrantLevel::Table {
            let changed = o
                .keys()
                .chain(n.keys())
                .filter(|p| o.get(*p) != n.get(*p))
                .cloned()
                .collect();
            touched.insert(table, changed);
        }
    }
    Ok(())
}

/// 角色成员的变化。server 选出服务器角色（host 为空）或数据库角色。
fn roles(out: &mut Vec<String>, member: &str, server: bool, old: &[RoleGrant], new: &[RoleGrant]) {
    let set = |l: &[RoleGrant]| -> BTreeSet<String> {
        l.iter()
            .filter(|r| r.host.is_empty() == server)
            .map(|r| q(&r.name))
            .collect()
    };
    let (o, n) = (set(old), set(new));
    let kind = if server { "SERVER ROLE" } else { "ROLE" };
    for r in o.difference(&n) {
        out.push(format!("ALTER {kind} {r} DROP MEMBER {member}"));
    }
    for r in n.difference(&o) {
        out.push(format!("ALTER {kind} {r} ADD MEMBER {member}"));
    }
}

fn password_required() -> crate::i18n::Msg {
    msg!("err.user.passwordRequired", "新建用户时要填写密码")
}

/// 登录名本身。identified 是导出时代替密码的部分（密码的散列和 SID）。
fn login(
    info: &UserInfo,
    out: &mut Vec<String>,
    old: Option<&UserDef>,
    new: &UserDef,
    mask: bool,
    identified: Option<&str>,
) -> R<()> {
    let name = q(&new.name);
    let password = |s: &str| if mask { MASKED.to_string() } else { lit(s) };
    let on_off = |b: bool| if b { "ON" } else { "OFF" };
    let sql = matches!(new.plugin.as_str(), "" | SQL_LOGIN);
    let policy = info.password_policy;
    if new.must_change && !new.check_expiration {
        return Err(msg!(
            "err.user.mustChange",
            "下次登录时必须修改密码，要同时打开密码过期检查"
        ));
    }
    let Some(old) = old else {
        let mut with = Vec::new();
        let mut s = format!("CREATE LOGIN {name}");
        match new.plugin.as_str() {
            WINDOWS => s.push_str(" FROM WINDOWS"),
            EXTERNAL => s.push_str(" FROM EXTERNAL PROVIDER"),
            "" | SQL_LOGIN => {
                let change = if new.must_change { " MUST_CHANGE" } else { "" };
                with.push(match identified {
                    Some(i) => i.to_string(),
                    None if new.password.is_empty() => return Err(password_required()),
                    None => format!("PASSWORD = {}{change}", password(&new.password)),
                });
            }
            v => return Err(option_invalid(v)),
        }
        if policy && !new.default_database.trim().is_empty() {
            with.push(format!("DEFAULT_DATABASE = {}", q(&new.default_database)));
        }
        if policy && sql {
            with.push(format!(
                "CHECK_EXPIRATION = {}",
                on_off(new.check_expiration)
            ));
            with.push(format!("CHECK_POLICY = {}", on_off(new.check_policy)));
        }
        if !with.is_empty() {
            s.push_str(&format!(" WITH {}", with.join(", ")));
        }
        out.push(s);
        if new.locked {
            out.push(format!("ALTER LOGIN {name} DISABLE"));
        }
        return Ok(());
    };
    if old.plugin != new.plugin {
        return Err(msg!(
            "err.user.authFixed",
            "验证方式不能修改，要删除后重新创建"
        ));
    }
    if q(&old.name) != name {
        out.push(format!("ALTER LOGIN {} WITH NAME = {name}", q(&old.name)));
    }
    let mut with = Vec::new();
    if !new.password.is_empty() {
        // 改密码的同时解锁多次输错密码后锁住的登录名。
        let change = if new.must_change { " MUST_CHANGE" } else { "" };
        with.push(format!("PASSWORD = {}{change}", password(&new.password)));
    } else if new.must_change && !old.must_change {
        return Err(msg!(
            "err.user.mustChangePassword",
            "要求下次登录时修改密码，要同时设置新密码"
        ));
    }
    if old.default_database.trim() != new.default_database.trim()
        && !new.default_database.trim().is_empty()
    {
        with.push(format!("DEFAULT_DATABASE = {}", q(&new.default_database)));
    }
    // 打开过期检查要先打开密码策略，关闭策略要先关闭过期检查，写在一条语句里没有先后。
    if old.check_expiration != new.check_expiration {
        with.push(format!(
            "CHECK_EXPIRATION = {}",
            on_off(new.check_expiration)
        ));
    }
    if old.check_policy != new.check_policy {
        with.push(format!("CHECK_POLICY = {}", on_off(new.check_policy)));
    }
    if !with.is_empty() {
        out.push(format!("ALTER LOGIN {name} WITH {}", with.join(", ")));
    }
    if old.locked != new.locked {
        let state = if new.locked { "DISABLE" } else { "ENABLE" };
        out.push(format!("ALTER LOGIN {name} {state}"));
    }
    Ok(())
}

/// 建好或改好数据库用户，返回它的名称；不需要用户时返回 None。login 是它对应的登录名，为空时是独立的用户。
fn database_user(
    out: &mut Vec<String>,
    old: Option<&UserDef>,
    new: &UserDef,
    login: Option<&str>,
    mask: bool,
) -> R<Option<String>> {
    let (before, after) = if login.is_some() {
        (
            old.map(|o| o.db_user.trim()).unwrap_or_default(),
            new.db_user.trim(),
        )
    } else {
        (
            old.map(|o| o.name.trim()).unwrap_or_default(),
            new.name.trim(),
        )
    };
    let wanted = !new.grants.is_empty() || new.roles.iter().any(|r| !r.host.is_empty());
    let after = match login {
        // 有授权就要有用户，默认和登录名同名。
        Some(l) if after.is_empty() && wanted => l,
        _ => after,
    };
    if after.is_empty() {
        if !before.is_empty() {
            out.push(format!("DROP USER {}", q(before)));
        }
        return Ok(None);
    }
    let schema = new.default_schema.trim();
    let mut with = Vec::new();
    if before.is_empty() {
        let mut s = format!("CREATE USER {}", q(after));
        match (login, new.plugin.as_str()) {
            (Some(l), _) => s.push_str(&format!(" FOR LOGIN {}", q(l))),
            (None, EXTERNAL) => s.push_str(" FROM EXTERNAL PROVIDER"),
            (None, NO_LOGIN) => s.push_str(" WITHOUT LOGIN"),
            (None, WINDOWS) => {}
            (None, "" | SQL_LOGIN) => {
                if new.password.is_empty() {
                    return Err(password_required());
                }
                with.push(format!(
                    "PASSWORD = {}",
                    if mask {
                        MASKED.to_string()
                    } else {
                        lit(&new.password)
                    }
                ));
            }
            (None, v) => return Err(option_invalid(v)),
        }
        if !schema.is_empty() {
            with.push(format!("DEFAULT_SCHEMA = {}", q(schema)));
        }
        if !with.is_empty() {
            s.push_str(&format!(" WITH {}", with.join(", ")));
        }
        out.push(s);
        return Ok(Some(q(after)));
    }
    if before != after {
        with.push(format!("NAME = {}", q(after)));
    }
    if login.is_none() && !new.password.is_empty() {
        with.push(format!(
            "PASSWORD = {}",
            if mask {
                MASKED.to_string()
            } else {
                lit(&new.password)
            }
        ));
    }
    if old.is_some_and(|o| o.default_schema.trim() != schema) {
        with.push(format!(
            "DEFAULT_SCHEMA = {}",
            if schema.is_empty() {
                "NULL".into()
            } else {
                q(schema)
            }
        ));
    }
    if !with.is_empty() {
        out.push(format!("ALTER USER {} WITH {}", q(before), with.join(", ")));
    }
    Ok(Some(q(after)))
}

pub(super) fn statements(
    info: &UserInfo,
    old: Option<&UserDef>,
    new: &UserDef,
    mask: bool,
    identified: Option<&str>,
) -> R<Vec<String>> {
    if old.is_some_and(|o| o.host != new.host || o.role != new.role) {
        return Err(option_invalid(&new.host));
    }
    let empty = UserDef::default();
    let prev = old.unwrap_or(&empty);
    // 切换数据库，后面没有语句时不写。
    let mut out = Vec::new();
    let mut section = |db: &str, stmts: Vec<String>| {
        if !stmts.is_empty() {
            if info.switch_database && !db.is_empty() {
                out.push(format!("USE {}", q(db)));
            }
            out.extend(stmts);
        }
    };
    let name = q(&new.name);
    if new.host.is_empty() {
        let mut s = Vec::new();
        if new.role {
            match old {
                None => s.push(format!("CREATE SERVER ROLE {name}")),
                Some(o) if q(&o.name) != name => s.push(format!(
                    "ALTER SERVER ROLE {} WITH NAME = {name}",
                    q(&o.name)
                )),
                Some(_) => {}
            }
        } else {
            login(info, &mut s, old, new, mask, identified)?;
        }
        roles(&mut s, &name, true, &prev.roles, &new.roles);
        changes(
            &mut s,
            "",
            &name,
            "",
            (
                &states(&prev.global, &prev.global_admin, &prev.global_denied)?,
                &states(&new.global, &new.global_admin, &new.global_denied)?,
            ),
            &BTreeSet::new(),
        );
        section("master", s);
        if new.role {
            return Ok(out);
        }
    }
    let mut s = Vec::new();
    let user = if new.role {
        match old {
            None => s.push(format!("CREATE ROLE {name}")),
            Some(o) if q(&o.name) != name => {
                s.push(format!("ALTER ROLE {} WITH NAME = {name}", q(&o.name)));
            }
            Some(_) => {}
        }
        Some(name)
    } else {
        let login = new.host.is_empty().then(|| new.name.trim());
        database_user(&mut s, old, new, login, mask)?
    };
    if let Some(user) = user {
        // 用户是刚建的，原来没有任何授权。
        let fresh = new.host.is_empty() && prev.db_user.trim().is_empty();
        let prev = if fresh { &empty } else { prev };
        roles(&mut s, &user, false, &prev.roles, &new.roles);
        object_grants(&mut s, &user, &prev.grants, &new.grants)?;
    }
    let db = if new.host.is_empty() {
        &new.database
    } else {
        &new.host
    };
    section(db, s);
    Ok(out)
}

/// 重新建出账户的语句。create 为 false 时账户是数据库自带的，只有授权。
pub fn script(info: &UserInfo, def: &UserDef, identified: &str, create: bool) -> R<Vec<String>> {
    let bare = UserDef {
        global: Vec::new(),
        global_admin: Vec::new(),
        global_denied: Vec::new(),
        grants: Vec::new(),
        roles: Vec::new(),
        ..def.clone()
    };
    let mut def = def.clone();
    // 独立用户的密码读不出来，先建成不能登录的密码由使用者替换。
    if !def.host.is_empty() && !def.role && matches!(def.plugin.as_str(), "" | SQL_LOGIN) {
        def.password = "<password>".into();
    }
    // 散列已经包含密码，不能再要求下次修改。
    def.must_change = false;
    let old = if create { None } else { Some(&bare) };
    let identified = (!identified.is_empty()).then_some(identified);
    if create && identified.is_none() && def.host.is_empty() && !def.role {
        def.password = "<password>".into();
    }
    let mut out = statements(info, old, &def, false, identified)?;
    out.extend(def.others.iter().cloned());
    Ok(out)
}

pub(super) fn drop(user: &UserDef) -> String {
    let what = match (user.host.is_empty(), user.role) {
        (true, true) => "SERVER ROLE",
        (true, false) => "LOGIN",
        (false, true) => "ROLE",
        (false, false) => "USER",
    };
    format!("DROP {what} {}", q(&user.name))
}

/// 删除登录名之前，在每个库里删除它对应的用户。
pub fn drop_mapped(user: &UserDef) -> String {
    format!(
        "DECLARE @sql nvarchar(max) = (SELECT N'DROP USER ' + QUOTENAME(name) FROM sys.database_principals \
         WHERE sid = SUSER_SID({}) AND principal_id > 4);\nIF @sql IS NOT NULL EXEC sys.sp_executesql @sql",
        lit(user.name.trim())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> UserInfo {
        UserInfo {
            switch_database: true,
            password_policy: true,
            ..Default::default()
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn table(name: &str, column: &str, privs: &[&str], denied: &[&str]) -> Grant {
        Grant {
            level: if column.is_empty() {
                GrantLevel::Table
            } else {
                GrantLevel::Column
            },
            database: "shop".into(),
            schema: "dbo".into(),
            name: name.into(),
            column: column.into(),
            privileges: strs(privs),
            denied: strs(denied),
            ..Default::default()
        }
    }

    fn role(name: &str, host: &str) -> RoleGrant {
        RoleGrant {
            name: name.into(),
            host: host.into(),
            ..Default::default()
        }
    }

    #[test]
    fn create_login() {
        let u = UserDef {
            name: "app".into(),
            password: "a'b".into(),
            database: "shop".into(),
            default_database: "shop".into(),
            default_schema: "dbo".into(),
            check_policy: true,
            roles: vec![role("dbcreator", ""), role("db_datareader", "shop")],
            global: strs(&["VIEW SERVER STATE"]),
            grants: vec![table("t", "", &["INSERT"], &["DELETE"])],
            ..Default::default()
        };
        assert_eq!(
            statements(&info(), None, &u, false, None).unwrap(),
            [
                "USE [master]",
                "CREATE LOGIN [app] WITH PASSWORD = N'a''b', DEFAULT_DATABASE = [shop], CHECK_EXPIRATION = OFF, CHECK_POLICY = ON",
                "ALTER SERVER ROLE [dbcreator] ADD MEMBER [app]",
                "GRANT VIEW SERVER STATE TO [app]",
                "USE [shop]",
                "CREATE USER [app] FOR LOGIN [app] WITH DEFAULT_SCHEMA = [dbo]",
                "ALTER ROLE [db_datareader] ADD MEMBER [app]",
                "DENY DELETE ON OBJECT::[dbo].[t] TO [app]",
                "GRANT INSERT ON OBJECT::[dbo].[t] TO [app]",
            ]
        );
        let masked = statements(&info(), None, &u, true, None).unwrap();
        assert!(masked[1].contains(MASKED) && !masked[1].contains("a''b"));
    }

    #[test]
    fn change_permissions() {
        let old = UserDef {
            name: "app".into(),
            plugin: SQL_LOGIN.into(),
            database: "shop".into(),
            db_user: "app".into(),
            grants: vec![
                Grant {
                    grantable: strs(&["SELECT"]),
                    ..table("t", "", &["SELECT", "UPDATE"], &[])
                },
                table("t", "a", &["SELECT", "REFERENCES"], &[]),
            ],
            ..Default::default()
        };
        let mut new = old.clone();
        new.grants = vec![
            table("t", "", &["SELECT"], &["UPDATE"]),
            table("t", "a", &["SELECT", "REFERENCES"], &[]),
        ];
        assert_eq!(
            statements(&info(), Some(&old), &new, false, None).unwrap(),
            [
                "USE [shop]",
                "REVOKE GRANT OPTION FOR SELECT ON OBJECT::[dbo].[t] FROM [app] CASCADE",
                "DENY UPDATE ON OBJECT::[dbo].[t] TO [app]",
                // 表上的 SELECT 变了，列上的重新授予。
                "GRANT SELECT ([a]) ON OBJECT::[dbo].[t] TO [app]",
            ]
        );
        assert!(
            statements(&info(), Some(&old), &old, false, None)
                .unwrap()
                .is_empty()
        );
        let mut gone = old.clone();
        gone.grants.clear();
        gone.db_user.clear();
        assert_eq!(
            statements(&info(), Some(&old), &gone, false, None).unwrap(),
            ["USE [shop]", "DROP USER [app]"]
        );
    }

    #[test]
    fn database_principals() {
        let r = UserDef {
            name: "reader".into(),
            host: "shop".into(),
            role: true,
            grants: vec![Grant {
                level: GrantLevel::Schema,
                database: "shop".into(),
                schema: "s".into(),
                privileges: strs(&["SELECT"]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            statements(&UserInfo::default(), None, &r, false, None).unwrap(),
            [
                "CREATE ROLE [reader]",
                "GRANT SELECT ON SCHEMA::[s] TO [reader]"
            ]
        );
        assert_eq!(drop(&r), "DROP ROLE [reader]");
        let u = UserDef {
            name: "svc".into(),
            host: "shop".into(),
            plugin: NO_LOGIN.into(),
            ..Default::default()
        };
        assert_eq!(
            statements(&info(), None, &u, false, None).unwrap(),
            ["USE [shop]", "CREATE USER [svc] WITHOUT LOGIN"]
        );
    }
}
