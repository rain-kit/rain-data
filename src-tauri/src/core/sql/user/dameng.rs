//! 达梦的用户、角色和授权语句。授权部分和 Oracle 共用。
//!
//! 和 Oracle 不同的地方：建用户时只能写密码、锁定和默认表空间，其他选项建好后逐条修改；没有配额就是不限制；
//! 新用户自动带有 CREATE SESSION 和 PUBLIC 角色；撤销能转授的对象权限必须带 CASCADE。

use super::R;
use super::oracle::{Gen, MASKED, password_required, q, quotas};
use crate::core::schema::{RoleGrant, UserDef, UserInfo};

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
        scope: "",
        mask,
        cascade: true,
    };
    let name = &g.name;
    // 新建之后账户自动带有的权限和角色。
    let mut base = UserDef::default();
    let mut out = Vec::new();
    match old {
        Some(_) if new.role => {}
        None if new.role => out.push(format!("CREATE ROLE {name}")),
        Some(o) => {
            if !new.password.is_empty() {
                out.push(format!(
                    "ALTER USER {name} IDENTIFIED BY {}",
                    password(&new.password, mask)
                ));
            }
            change(&mut out, name, o, new)?;
        }
        None => {
            let auth = match identified {
                Some(s) => s.to_string(),
                None if new.password.is_empty() => return Err(password_required()),
                None => format!(" IDENTIFIED BY {}", password(&new.password, mask)),
            };
            out.push(format!("CREATE USER {name}{auth}"));
            change(&mut out, name, &base, new)?;
            base.global = info.auto_privileges.clone();
            base.roles = info
                .auto_roles
                .iter()
                .map(|r| RoleGrant {
                    name: r.clone(),
                    ..RoleGrant::default()
                })
                .collect();
        }
    }
    let prev = old.unwrap_or(&base);
    g.system(&mut out, prev, new)?;
    g.roles(&mut out, Some(prev), new)?;
    g.objects(&mut out, &prev.grants, &new.grants)?;
    Ok(out)
}

/// 重新建出账户的语句，extra 是界面上没有的选项。create 为 false 时账户是数据库自带的，只有授权。
pub fn script(
    info: &UserInfo,
    def: &UserDef,
    identified: &str,
    extra: &[String],
    create: bool,
) -> R<Vec<String>> {
    let bare = UserDef {
        global: Vec::new(),
        global_admin: Vec::new(),
        grants: Vec::new(),
        roles: Vec::new(),
        ..def.clone()
    };
    let old = if create { None } else { Some(&bare) };
    let mut out = statements(info, old, def, false, Some(identified))?;
    if create && !def.role {
        out.extend(
            extra
                .iter()
                .map(|e| format!("ALTER USER {} {e}", q(&def.name))),
        );
    }
    out.extend(def.others.iter().cloned());
    Ok(out)
}

fn password(s: &str, mask: bool) -> String {
    if mask { MASKED.into() } else { q_raw(s) }
}

/// 密码的首尾空格要保留。
fn q_raw(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// 每项各用一条语句，写在一起时对顺序有要求。
fn change(out: &mut Vec<String>, name: &str, old: &UserDef, new: &UserDef) -> R<()> {
    let mut alter = |s: String| out.push(format!("ALTER USER {name} {s}"));
    let (a, b) = (old.default_tablespace.trim(), new.default_tablespace.trim());
    if a != b && !b.is_empty() {
        alter(format!("DEFAULT TABLESPACE {}", q(b)));
    }
    let limits = quotas(&old.quotas, &new.quotas, "UNLIMITED")?;
    if !limits.is_empty() {
        alter(limits.trim_start().to_string());
    }
    let (a, b) = (old.profile.trim(), new.profile.trim());
    if a != b {
        alter(if b.is_empty() {
            "DROP PROFILE".into()
        } else {
            format!("PROFILE {}", q(b))
        });
    }
    if old.locked != new.locked {
        alter(if new.locked {
            "ACCOUNT LOCK".into()
        } else {
            "ACCOUNT UNLOCK".into()
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::schema::{Grant, GrantLevel, Quota};

    fn info() -> UserInfo {
        UserInfo {
            roles: true,
            auto_privileges: vec!["CREATE SESSION".into()],
            auto_roles: vec!["PUBLIC".into()],
            ..Default::default()
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn role(name: &str, admin: bool) -> RoleGrant {
        RoleGrant {
            name: name.into(),
            admin,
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

    fn run(old: Option<&UserDef>, new: &UserDef) -> Vec<String> {
        statements(&info(), old, new, false, None).unwrap()
    }

    #[test]
    fn accounts() {
        let u = UserDef {
            name: "U".into(),
            password: "a\"b ".into(),
            default_tablespace: "MAIN".into(),
            profile: "P".into(),
            quotas: vec![quota("MAIN", "100m"), quota("X", "0")],
            locked: true,
            global: strs(&["CREATE SESSION"]),
            roles: vec![role("PUBLIC", false)],
            ..Default::default()
        };
        assert_eq!(
            run(None, &u),
            [
                "CREATE USER \"U\" IDENTIFIED BY \"a\"\"b \"",
                "ALTER USER \"U\" DEFAULT TABLESPACE \"MAIN\"",
                "ALTER USER \"U\" QUOTA 100M ON \"MAIN\" QUOTA 0 ON \"X\"",
                "ALTER USER \"U\" PROFILE \"P\"",
                "ALTER USER \"U\" ACCOUNT LOCK",
            ]
        );
        assert_eq!(
            statements(&info(), None, &u, true, None).unwrap()[0],
            "CREATE USER \"U\" IDENTIFIED BY \"******\""
        );
        // 自动带有的没有选时撤销。
        let bare = UserDef {
            name: "U".into(),
            password: "x".into(),
            ..Default::default()
        };
        assert_eq!(
            run(None, &bare),
            [
                "CREATE USER \"U\" IDENTIFIED BY \"x\"",
                "REVOKE CREATE SESSION FROM \"U\"",
                "REVOKE \"PUBLIC\" FROM \"U\"",
            ]
        );
        let old = UserDef {
            password: String::new(),
            ..u.clone()
        };
        assert!(run(Some(&old), &old).is_empty());
        let new = UserDef {
            password: "x".into(),
            locked: false,
            quotas: vec![quota("X", "0")],
            profile: String::new(),
            ..old.clone()
        };
        assert_eq!(
            run(Some(&old), &new),
            [
                "ALTER USER \"U\" IDENTIFIED BY \"x\"",
                "ALTER USER \"U\" QUOTA UNLIMITED ON \"MAIN\"",
                "ALTER USER \"U\" DROP PROFILE",
                "ALTER USER \"U\" ACCOUNT UNLOCK",
            ]
        );
        let renamed = UserDef {
            name: "V".into(),
            ..old.clone()
        };
        assert!(statements(&info(), Some(&old), &renamed, false, None).is_err());
        let empty = UserDef {
            password: String::new(),
            ..bare
        };
        assert!(statements(&info(), None, &empty, false, None).is_err());
        assert_eq!(
            script(
                &info(),
                &old,
                " IDENTIFIED BY \"<password>\" READ ONLY",
                &strs(&["ALLOW_IP \"127.0.0.1\""]),
                true
            )
            .unwrap()
            .iter()
            .map(String::as_str)
            .filter(|s| s.starts_with("CREATE") || s.contains("ALLOW_IP"))
            .collect::<Vec<_>>(),
            [
                "CREATE USER \"U\" IDENTIFIED BY \"<password>\" READ ONLY",
                "ALTER USER \"U\" ALLOW_IP \"127.0.0.1\"",
            ]
        );
    }

    #[test]
    fn grants() {
        let grant = |column: &str, p: &[&str], go: &[&str]| Grant {
            level: if column.is_empty() {
                GrantLevel::Table
            } else {
                GrantLevel::Column
            },
            database: "S".into(),
            name: "T".into(),
            column: column.into(),
            privileges: strs(p),
            grantable: strs(go),
            ..Default::default()
        };
        let old = UserDef {
            name: "R".into(),
            role: true,
            global: strs(&["CREATE TABLE", "CREATE VIEW"]),
            global_admin: strs(&["CREATE TABLE"]),
            roles: vec![role("A", true)],
            grants: vec![
                grant("", &["DELETE", "SELECT"], &["SELECT"]),
                grant("A", &["UPDATE"], &["UPDATE"]),
                grant("B", &["UPDATE"], &[]),
            ],
            ..Default::default()
        };
        assert_eq!(
            run(
                None,
                &UserDef {
                    global: vec![],
                    global_admin: vec![],
                    roles: vec![],
                    grants: vec![],
                    ..old.clone()
                }
            ),
            ["CREATE ROLE \"R\""]
        );
        let new = UserDef {
            global_admin: Vec::new(),
            roles: vec![role("A", false)],
            grants: vec![
                grant("", &["SELECT"], &["SELECT"]),
                grant("B", &["UPDATE"], &[]),
            ],
            ..old.clone()
        };
        // 系统权限和角色的撤销不能带 CASCADE；对象权限里有能转授的时必须带。
        assert_eq!(
            run(Some(&old), &new),
            [
                "REVOKE CREATE TABLE FROM \"R\"",
                "GRANT CREATE TABLE TO \"R\"",
                "REVOKE \"A\" FROM \"R\"",
                "GRANT \"A\" TO \"R\"",
                "REVOKE DELETE, UPDATE ON \"S\".\"T\" FROM \"R\" CASCADE",
                "GRANT UPDATE (\"B\") ON \"S\".\"T\" TO \"R\"",
            ]
        );
    }
}
