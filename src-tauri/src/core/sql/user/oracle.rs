//! Oracle 的用户、角色和授权语句。
//!
//! 和其他数据库不同的地方：每项权限各自能不能转授，要取消转授只能撤销后重新授予；列权限只能整表撤销；
//! 连到 CDB 的根容器时，授权分所有容器和当前容器两种范围。

use std::collections::{BTreeMap, BTreeSet};

use super::{R, option_invalid, privileges};
use crate::core::db::DbKind;
use crate::core::schema::{Grant, GrantLevel, Quota, RoleGrant, UserDef, UserInfo};

/// SQL 预览里代替密码显示的文字，Oracle 的密码用双引号。
pub(super) const MASKED: &str = "\"******\"";

/// 管理权限，存在密码文件里，不能和别的权限写在一条语句里，也不能转授。
pub const ADMIN_PRIVILEGES: [&str; 5] = ["SYSDBA", "SYSOPER", "SYSBACKUP", "SYSDG", "SYSKM"];

/// 权限名 → 能不能转授。
type Privs = BTreeMap<String, bool>;

pub(super) fn q(s: &str) -> String {
    DbKind::Oracle.quote_ident(s.trim())
}

pub(super) fn password_required() -> crate::i18n::Msg {
    msg!("err.user.passwordRequired", "要设置密码")
}

/// 新建（old 为 None）或修改账户的语句。identified 不为空时代替 `IDENTIFIED ...` 子句，用于导出。
pub(super) fn statements(
    info: &UserInfo,
    old: Option<&UserDef>,
    new: &UserDef,
    mask: bool,
    identified: Option<&str>,
) -> R<Vec<String>> {
    if old.is_some_and(|o| o.name.trim() != new.name.trim()) {
        return Err(msg!("err.user.rename", "用户和角色不能改名"));
    }
    let g = Gen {
        info,
        name: q(&new.name),
        // 授权语句的范围。
        scope: match new.scope.as_str() {
            "" => "",
            "all" => " CONTAINER = ALL",
            "current" => " CONTAINER = CURRENT",
            v => return Err(option_invalid(v)),
        },
        mask,
        cascade: false,
    };
    let mut out = if new.role {
        g.role(old, new, identified)?
    } else {
        g.user(old, new, identified)?
    };
    let base = UserDef::default();
    let prev = old.unwrap_or(&base);
    g.system(&mut out, prev, new)?;
    g.roles(&mut out, old, new)?;
    g.objects(&mut out, &prev.grants, &new.grants)?;
    Ok(out)
}

/// 重新建出账户的语句。create 为 false 时账户已经存在（PDB 里的公用用户），只有授权。
pub fn script(info: &UserInfo, def: &UserDef, identified: &str, create: bool) -> R<Vec<String>> {
    let bare = UserDef {
        global: Vec::new(),
        global_admin: Vec::new(),
        grants: Vec::new(),
        roles: Vec::new(),
        ..def.clone()
    };
    let mut def = def.clone();
    if create {
        // 另一种范围的角色这时还没有授予。
        def.inherited.roles.clear();
    }
    let old = if create { None } else { Some(&bare) };
    let mut out = statements(info, old, &def, false, Some(identified))?;
    out.extend(def.others.iter().cloned());
    Ok(out)
}

pub(super) struct Gen<'a> {
    pub info: &'a UserInfo,
    pub name: String,
    pub scope: &'static str,
    pub mask: bool,
    /// 撤销能转授的对象权限时要带 CASCADE（达梦）。
    pub cascade: bool,
}

impl Gen<'_> {
    fn password(&self, s: &str) -> R<String> {
        if s.contains(['"', '\0', '\n', '\r']) {
            return Err(msg!(
                "err.user.passwordInvalid",
                "Oracle 的密码不能包含双引号和换行"
            ));
        }
        Ok(if self.mask {
            MASKED.into()
        } else {
            format!("\"{s}\"")
        })
    }

    fn role(
        &self,
        old: Option<&UserDef>,
        new: &UserDef,
        identified: Option<&str>,
    ) -> R<Vec<String>> {
        let auth = match identified {
            Some(s) => s.to_string(),
            None if !new.password_set => String::new(),
            None if !new.password.is_empty() => {
                format!(" IDENTIFIED BY {}", self.password(&new.password)?)
            }
            None if old.is_some_and(|o| o.password_set) => String::new(),
            None => return Err(password_required()),
        };
        let name = &self.name;
        Ok(match old {
            None => vec![format!("CREATE ROLE {name}{auth}{}", self.everywhere())],
            Some(_) if identified.is_some() => Vec::new(),
            Some(o) if o.password_set && !new.password_set => {
                vec![format!("ALTER ROLE {name} NOT IDENTIFIED")]
            }
            Some(_) if !auth.is_empty() => vec![format!("ALTER ROLE {name}{auth}")],
            Some(_) => Vec::new(),
        })
    }

    /// 根容器里的账户只能对所有容器建立和修改。
    fn everywhere(&self) -> &'static str {
        if self.scope.is_empty() {
            ""
        } else {
            " CONTAINER = ALL"
        }
    }

    fn user(
        &self,
        old: Option<&UserDef>,
        new: &UserDef,
        identified: Option<&str>,
    ) -> R<Vec<String>> {
        let base = UserDef::default();
        let prev = old.unwrap_or(&base);
        let mut local = String::new();
        for (key, a, b) in [
            (
                "DEFAULT TABLESPACE",
                &prev.default_tablespace,
                &new.default_tablespace,
            ),
            (
                "TEMPORARY TABLESPACE",
                &prev.temp_tablespace,
                &new.temp_tablespace,
            ),
        ] {
            if a.trim() != b.trim() && !b.trim().is_empty() {
                local += &format!(" {key} {}", q(b));
            }
        }
        local += &quotas(&prev.quotas, &new.quotas, "0")?;
        if prev.profile.trim() != new.profile.trim() && !new.profile.trim().is_empty() {
            local += &format!(" PROFILE {}", q(&new.profile));
        }
        let name = &self.name;
        let Some(old) = old else {
            let auth = match identified {
                Some(s) => s.to_string(),
                None if !new.password.is_empty() => {
                    format!(" IDENTIFIED BY {}", self.password(&new.password)?)
                }
                None if self.info.no_authentication && !new.expired => " NO AUTHENTICATION".into(),
                None => return Err(password_required()),
            };
            let expire = if new.expired { " PASSWORD EXPIRE" } else { "" };
            let lock = if new.locked { " ACCOUNT LOCK" } else { "" };
            return Ok(vec![format!(
                "CREATE USER {name}{auth}{local}{expire}{lock}{}",
                self.everywhere()
            )]);
        };
        let mut all = String::new();
        if !new.password.is_empty() {
            all += &format!(" IDENTIFIED BY {}", self.password(&new.password)?);
        }
        // 设置新密码会取消过期，要保留时重新写上。
        if new.expired && (!old.expired || !new.password.is_empty()) {
            all += " PASSWORD EXPIRE";
        } else if old.expired && !new.expired && new.password.is_empty() {
            return Err(msg!(
                "err.user.unexpireNeedsPassword",
                "要取消密码过期，请设置新密码"
            ));
        }
        if old.locked != new.locked {
            all += if new.locked {
                " ACCOUNT LOCK"
            } else {
                " ACCOUNT UNLOCK"
            };
        }
        let mut out = Vec::new();
        let mut alter = |parts: &str, container: &str| {
            if !parts.is_empty() {
                out.push(format!("ALTER USER {name}{parts}{container}"));
            }
        };
        // 密码和锁定只能对所有容器修改，表空间、配额和概要文件可以只改当前容器。
        if self.scope.ends_with("CURRENT") {
            alter(&all, self.everywhere());
            alter(&local, self.scope);
        } else {
            alter(&(all + &local), self.scope);
        }
        Ok(out)
    }

    pub(super) fn system(&self, out: &mut Vec<String>, old: &UserDef, new: &UserDef) -> R<()> {
        let map = |u: &UserDef| -> R<Privs> { privs(&u.global, &u.global_admin) };
        let (o, n) = (map(old)?, map(new)?);
        let d = Diff::new(&o, &n);
        let special = |p: &&str| ADMIN_PRIVILEGES.contains(p);
        let name = &self.name;
        let c = self.scope;
        let normal: Vec<&str> = d.revoke.iter().copied().filter(|p| !special(p)).collect();
        if !normal.is_empty() {
            out.push(format!("REVOKE {} FROM {name}{c}", normal.join(", ")));
        }
        for p in d.revoke.iter().filter(|p| special(p)) {
            out.push(format!("REVOKE {p} FROM {name}{c}"));
        }
        for (list, with) in [(&d.plain, ""), (&d.option, " WITH ADMIN OPTION")] {
            let normal: Vec<&str> = list.iter().copied().filter(|p| !special(p)).collect();
            if !normal.is_empty() {
                out.push(format!("GRANT {} TO {name}{with}{c}", normal.join(", ")));
            }
        }
        for p in d.plain.iter().chain(&d.option).filter(|p| special(p)) {
            out.push(format!("GRANT {p} TO {name}{c}"));
        }
        Ok(())
    }

    pub(super) fn roles(
        &self,
        out: &mut Vec<String>,
        old: Option<&UserDef>,
        new: &UserDef,
    ) -> R<()> {
        let map = |l: &[RoleGrant]| -> R<BTreeMap<String, (bool, bool)>> {
            l.iter()
                .map(|r| {
                    if r.name.trim().is_empty() {
                        return Err(msg!("err.user.nameEmpty", "用户名不能为空"));
                    }
                    Ok((q(&r.name), (r.admin, r.default)))
                })
                .collect()
        };
        let o = map(old.map(|o| o.roles.as_slice()).unwrap_or_default())?;
        let n = map(&new.roles)?;
        let (name, c) = (&self.name, self.scope);
        for (r, (admin, _)) in &o {
            if n.get(r).is_none_or(|x| *admin && !x.0) {
                out.push(format!("REVOKE {r} FROM {name}{c}"));
            }
        }
        // 重新授予的角色可能不再是默认启用的。
        let mut reset = false;
        for (r, (admin, default)) in &n {
            let had = o.get(r);
            if had.is_none_or(|x| x.0 != *admin) {
                let with = if *admin { " WITH ADMIN OPTION" } else { "" };
                out.push(format!("GRANT {r} TO {name}{with}{c}"));
            }
            reset |= had.is_none_or(|x| x.1 != *default || x.0 && !admin);
        }
        if new.role || !self.info.default_roles || !reset {
            return Ok(());
        }
        // 别的范围授予的角色也在这个设置里，不列出就会停用。
        let mut all = n;
        for (r, v) in map(&new.inherited.roles)? {
            all.entry(r).or_insert(v);
        }
        let defaults: Vec<&str> = all
            .iter()
            .filter(|(_, v)| v.1)
            .map(|(r, _)| r.as_str())
            .collect();
        let list = if defaults.len() == all.len() {
            // 新用户的角色本来就全部默认启用。
            if old.is_none() {
                return Ok(());
            }
            "ALL".to_string()
        } else if defaults.is_empty() {
            "NONE".into()
        } else {
            defaults.join(", ")
        };
        out.push(format!("ALTER USER {name} DEFAULT ROLE {list}{c}"));
        Ok(())
    }

    pub(super) fn objects(&self, out: &mut Vec<String>, old: &[Grant], new: &[Grant]) -> R<()> {
        let (o, n) = (targets(old)?, targets(new)?);
        let (name, c) = (&self.name, self.scope);
        let empty = Target::default();
        let keys: BTreeSet<_> = o.keys().chain(n.keys()).collect();
        for key in keys {
            let (level, owner, object) = key;
            let on = match level {
                GrantLevel::Database => format!("SCHEMA {}", q(owner)),
                GrantLevel::Directory => format!("DIRECTORY {}", q(object)),
                _ => format!("{}.{}", q(owner), q(object)),
            };
            let option = if *level == GrantLevel::Database {
                " WITH ADMIN OPTION"
            } else {
                " WITH GRANT OPTION"
            };
            let (a, b) = (o.get(key).unwrap_or(&empty), n.get(key).unwrap_or(&empty));
            let mut revoke: BTreeSet<&str> =
                Diff::new(&a.whole, &b.whole).revoke.into_iter().collect();
            // 列权限只能整表撤销，少了一列或取消转授时先撤销这项权限，再把留下的重新授予。
            for (p, cols) in &a.columns {
                let kept = b.columns.get(p);
                let lost = |(col, go): (&String, &bool)| {
                    kept.and_then(|k| k.get(col)).is_none_or(|x| *go && !x)
                };
                if cols.iter().any(lost) {
                    revoke.insert(p);
                }
            }
            if !revoke.is_empty() {
                let list: Vec<&str> = revoke.iter().copied().collect();
                let granted = |p: &&str| {
                    a.whole.get(*p) == Some(&true)
                        || a.columns.get(*p).is_some_and(|l| l.values().any(|g| *g))
                };
                let cascade = if self.cascade && list.iter().any(granted) {
                    " CASCADE"
                } else {
                    ""
                };
                out.push(format!(
                    "REVOKE {} ON {on} FROM {name}{c}{cascade}",
                    list.join(", ")
                ));
            }
            let left: Privs = a
                .whole
                .iter()
                .filter(|(p, _)| !revoke.contains(p.as_str()))
                .map(|(p, g)| (p.clone(), *g))
                .collect();
            let d = Diff::new(&left, &b.whole);
            for (go, list, with) in [(false, d.plain, ""), (true, d.option, option)] {
                let mut parts: Vec<String> = list.iter().map(|p| p.to_string()).collect();
                // 同一项权限不能在一条语句里既授予整张表又授予列（ORA-01711），列的另外授予。
                let mut apart: Vec<String> = Vec::new();
                for (p, cols) in &b.columns {
                    let had = a.columns.get(p).filter(|_| !revoke.contains(p.as_str()));
                    let add: Vec<String> = cols
                        .iter()
                        .filter(|(col, g)| **g == go && had.and_then(|h| h.get(*col)) != Some(g))
                        .map(|(col, _)| q(col))
                        .collect();
                    if !add.is_empty() {
                        let to = if list.contains(&p.as_str()) {
                            &mut apart
                        } else {
                            &mut parts
                        };
                        to.push(format!("{p} ({})", add.join(", ")));
                    }
                }
                for parts in [parts, apart].iter().filter(|l| !l.is_empty()) {
                    out.push(format!(
                        "GRANT {} ON {on} TO {name}{with}{c}",
                        parts.join(", ")
                    ));
                }
            }
        }
        Ok(())
    }
}

/// 一组权限要撤销的，以及要授予的（分不能转授和能转授）。取消转授时两边都有。
struct Diff<'a> {
    revoke: Vec<&'a str>,
    plain: Vec<&'a str>,
    option: Vec<&'a str>,
}

impl<'a> Diff<'a> {
    fn new(old: &'a Privs, new: &'a Privs) -> Self {
        let grant = |go: bool| {
            new.iter()
                .filter(|(p, g)| **g == go && old.get(*p) != Some(g))
                .map(|(p, _)| p.as_str())
                .collect()
        };
        Diff {
            revoke: old
                .iter()
                .filter(|(p, g)| new.get(*p).is_none_or(|n| **g && !n))
                .map(|(p, _)| p.as_str())
                .collect(),
            plain: grant(false),
            option: grant(true),
        }
    }
}

fn privs(list: &[String], grantable: &[String]) -> R<Privs> {
    let go = privileges(grantable)?;
    Ok(privileges(list)?
        .into_iter()
        .map(|p| {
            let g = go.contains(&p);
            (p, g)
        })
        .collect())
}

/// 一个对象上的授权：整个对象的，以及 权限 → 列 → 能不能转授。
#[derive(Default)]
struct Target {
    whole: Privs,
    columns: BTreeMap<String, BTreeMap<String, bool>>,
}

/// 按对象归拢，列授权归到所在的表。
fn targets(list: &[Grant]) -> R<BTreeMap<(GrantLevel, String, String), Target>> {
    let mut out: BTreeMap<_, Target> = BTreeMap::new();
    for g in list {
        let column = g.level == GrantLevel::Column;
        let level = if column { GrantLevel::Table } else { g.level };
        let named = level != GrantLevel::Database;
        let owned = level != GrantLevel::Directory;
        if named && g.name.is_empty()
            || owned && g.database.is_empty()
            || column && g.column.is_empty()
            || matches!(level, GrantLevel::Schema | GrantLevel::AllTables)
        {
            return Err(option_invalid(&format!("{}.{}", g.database, g.name)));
        }
        let owner = if owned {
            g.database.clone()
        } else {
            String::new()
        };
        let t = out.entry((level, owner, g.name.clone())).or_default();
        for (p, go) in privs(&g.privileges, &g.grantable)? {
            let e = if column {
                t.columns.entry(p).or_default().entry(g.column.clone())
            } else {
                t.whole.entry(p)
            };
            *e.or_default() |= go;
        }
    }
    Ok(out)
}

/// removed 是去掉的配额改成多少。
pub(super) fn quotas(old: &[Quota], new: &[Quota], removed: &str) -> R<String> {
    let map = |l: &[Quota]| -> R<BTreeMap<String, String>> {
        l.iter()
            .map(|x| {
                let limit = x.limit.trim().to_uppercase();
                let number = limit.strip_suffix(['K', 'M', 'G', 'T', 'P', 'E']);
                let number = number.unwrap_or(&limit).trim_end();
                let valid = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
                if x.tablespace.trim().is_empty() || !valid && limit != "UNLIMITED" {
                    return Err(msg!(
                        "err.user.quotaInvalid",
                        "配额无效：{value}，要写成 UNLIMITED 或大小，如 100M",
                        value = x.limit
                    ));
                }
                Ok((q(&x.tablespace), limit))
            })
            .collect()
    };
    let (o, n) = (map(old)?, map(new)?);
    let changed = n.iter().filter(|(t, l)| o.get(*t) != Some(l));
    let gone = o.keys().filter(|t| !n.contains_key(*t));
    Ok(changed
        .map(|(t, l)| format!(" QUOTA {l} ON {t}"))
        .chain(gone.map(|t| format!(" QUOTA {removed} ON {t}")))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> UserInfo {
        UserInfo {
            roles: true,
            default_roles: true,
            no_authentication: true,
            ..Default::default()
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn user() -> UserDef {
        UserDef {
            name: "U".into(),
            ..Default::default()
        }
    }

    fn quota(tablespace: &str, limit: &str) -> Quota {
        Quota {
            tablespace: tablespace.into(),
            limit: limit.into(),
            used: 0,
        }
    }

    fn role(name: &str, admin: bool, default: bool) -> RoleGrant {
        RoleGrant {
            name: name.into(),
            admin,
            default,
            ..Default::default()
        }
    }

    fn grant(level: GrantLevel, name: &str, column: &str, p: &[&str], go: &[&str]) -> Grant {
        Grant {
            level,
            database: "S".into(),
            name: name.into(),
            column: column.into(),
            privileges: strs(p),
            grantable: strs(go),
            ..Default::default()
        }
    }

    fn run(old: Option<&UserDef>, new: &UserDef) -> Vec<String> {
        statements(&info(), old, new, false, None).unwrap()
    }

    #[test]
    fn accounts() {
        let u = UserDef {
            password: "a b'c".into(),
            default_tablespace: "USERS".into(),
            temp_tablespace: "TEMP".into(),
            profile: "DEFAULT".into(),
            quotas: vec![quota("USERS", "100m"), quota("X", "unlimited")],
            locked: true,
            expired: true,
            ..user()
        };
        assert_eq!(
            run(None, &u),
            [
                "CREATE USER \"U\" IDENTIFIED BY \"a b'c\" DEFAULT TABLESPACE \"USERS\" TEMPORARY TABLESPACE \"TEMP\" \
              QUOTA 100M ON \"USERS\" QUOTA UNLIMITED ON \"X\" PROFILE \"DEFAULT\" PASSWORD EXPIRE ACCOUNT LOCK"
            ]
        );
        assert!(
            statements(&info(), None, &u, true, None).unwrap()[0]
                .contains("IDENTIFIED BY \"******\"")
        );
        assert_eq!(run(None, &user()), ["CREATE USER \"U\" NO AUTHENTICATION"]);
        let old = UserDef {
            password: String::new(),
            ..u.clone()
        };
        assert!(run(Some(&old), &old).is_empty());
        let new = UserDef {
            password: "x".into(),
            expired: false,
            locked: false,
            quotas: vec![quota("X", "10M")],
            profile: "P".into(),
            ..old.clone()
        };
        assert_eq!(
            run(Some(&old), &new),
            [
                "ALTER USER \"U\" IDENTIFIED BY \"x\" ACCOUNT UNLOCK QUOTA 10M ON \"X\" QUOTA 0 ON \"USERS\" PROFILE \"P\""
            ]
        );
        let local = UserDef {
            scope: "current".into(),
            ..new
        };
        assert_eq!(
            run(Some(&old), &local),
            [
                "ALTER USER \"U\" IDENTIFIED BY \"x\" ACCOUNT UNLOCK CONTAINER = ALL",
                "ALTER USER \"U\" QUOTA 10M ON \"X\" QUOTA 0 ON \"USERS\" PROFILE \"P\" CONTAINER = CURRENT"
            ]
        );
        // 设置新密码时保留过期。
        let again = UserDef {
            password: "x".into(),
            ..old.clone()
        };
        assert_eq!(
            run(Some(&old), &again),
            ["ALTER USER \"U\" IDENTIFIED BY \"x\" PASSWORD EXPIRE"]
        );
        for bad in [
            UserDef {
                name: "V".into(),
                ..old.clone()
            },
            UserDef {
                password: "a\"b".into(),
                ..old.clone()
            },
            UserDef {
                expired: false,
                ..old.clone()
            },
            UserDef {
                quotas: vec![quota("USERS", "1M ON x")],
                ..old.clone()
            },
        ] {
            assert!(statements(&info(), Some(&old), &bad, false, None).is_err());
        }
    }

    #[test]
    fn roles_and_system() {
        let r = UserDef {
            role: true,
            name: "R".into(),
            ..Default::default()
        };
        assert_eq!(run(None, &r), ["CREATE ROLE \"R\""]);
        let locked = UserDef {
            password_set: true,
            password: "p".into(),
            ..r.clone()
        };
        assert_eq!(
            run(None, &locked),
            ["CREATE ROLE \"R\" IDENTIFIED BY \"p\""]
        );
        assert_eq!(run(Some(&locked), &r), ["ALTER ROLE \"R\" NOT IDENTIFIED"]);
        let none = UserDef {
            password_set: true,
            ..r.clone()
        };
        assert!(statements(&info(), Some(&r), &none, false, None).is_err());

        let old = UserDef {
            global: strs(&["CREATE TABLE", "CREATE SESSION", "CREATE VIEW", "SYSDBA"]),
            global_admin: strs(&["CREATE TABLE"]),
            roles: vec![role("A", true, true), role("B", false, true)],
            ..user()
        };
        let new = UserDef {
            global: strs(&["CREATE TABLE", "CREATE SESSION", "CREATE TYPE", "SYSOPER"]),
            global_admin: strs(&["CREATE SESSION"]),
            roles: vec![role("A", false, true), role("C", true, false)],
            ..user()
        };
        assert_eq!(
            run(Some(&old), &new),
            [
                "REVOKE CREATE TABLE, CREATE VIEW FROM \"U\"",
                "REVOKE SYSDBA FROM \"U\"",
                "GRANT CREATE TABLE, CREATE TYPE TO \"U\"",
                "GRANT CREATE SESSION TO \"U\" WITH ADMIN OPTION",
                "GRANT SYSOPER TO \"U\"",
                "REVOKE \"A\" FROM \"U\"",
                "REVOKE \"B\" FROM \"U\"",
                "GRANT \"A\" TO \"U\"",
                "GRANT \"C\" TO \"U\" WITH ADMIN OPTION",
                "ALTER USER \"U\" DEFAULT ROLE \"A\"",
            ]
        );
        // 只撤销角色时不用重新设置默认角色；另一种范围授予的角色要一起列出。
        let fewer = UserDef {
            roles: vec![role("A", true, true)],
            ..old.clone()
        };
        assert_eq!(run(Some(&old), &fewer), ["REVOKE \"B\" FROM \"U\""]);
        let mut scoped = UserDef {
            scope: "current".into(),
            roles: vec![role("A", true, true), role("B", false, false)],
            ..old.clone()
        };
        scoped.inherited.roles = vec![role("Z", false, true)];
        assert_eq!(
            run(Some(&old), &scoped),
            ["ALTER USER \"U\" DEFAULT ROLE \"A\", \"Z\" CONTAINER = CURRENT"]
        );
    }

    #[test]
    fn object_grants() {
        use GrantLevel::*;
        let old = UserDef {
            grants: vec![
                grant(Table, "T", "", &["SELECT", "UPDATE"], &["SELECT"]),
                grant(Column, "T", "A", &["INSERT", "UPDATE"], &["INSERT"]),
                grant(Column, "T", "B", &["UPDATE"], &[]),
                grant(Package, "P", "", &["EXECUTE"], &[]),
            ],
            ..user()
        };
        // B 列不再能改：UPDATE 整表撤销，整表的和 A 列的重新授予。
        let new = UserDef {
            grants: vec![
                grant(Table, "T", "", &["SELECT", "UPDATE"], &[]),
                grant(Column, "T", "A", &["INSERT", "UPDATE"], &["INSERT"]),
                grant(Directory, "D", "", &["READ"], &["READ"]),
                grant(
                    Database,
                    "",
                    "",
                    &["SELECT ANY TABLE"],
                    &["SELECT ANY TABLE"],
                ),
            ],
            ..user()
        };
        assert_eq!(
            run(Some(&old), &new),
            [
                "GRANT SELECT ANY TABLE ON SCHEMA \"S\" TO \"U\" WITH ADMIN OPTION",
                "REVOKE SELECT, UPDATE ON \"S\".\"T\" FROM \"U\"",
                "GRANT SELECT, UPDATE ON \"S\".\"T\" TO \"U\"",
                "GRANT UPDATE (\"A\") ON \"S\".\"T\" TO \"U\"",
                "REVOKE EXECUTE ON \"S\".\"P\" FROM \"U\"",
                "GRANT READ ON DIRECTORY \"D\" TO \"U\" WITH GRANT OPTION",
            ]
        );
        // 只加不减时不撤销。
        let mut more = old.clone();
        more.grants
            .push(grant(Column, "T", "C", &["UPDATE"], &["UPDATE"]));
        assert_eq!(
            run(Some(&old), &more),
            ["GRANT UPDATE (\"C\") ON \"S\".\"T\" TO \"U\" WITH GRANT OPTION"]
        );
    }
}
