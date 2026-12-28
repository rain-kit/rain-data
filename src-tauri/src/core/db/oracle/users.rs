//! 用户、角色和授权。读的是 DBA_ 开头的视图，要有查询数据字典的权限。
//!
//! 在 CDB 里，COMMON 为 YES 的授权是在根容器里对所有容器授予的，在 PDB 里能看到、不能撤销。

use std::collections::BTreeMap;

use super::client::{Conn, Error, Result};
use super::meta::{Row, num, text, yes};
use crate::core::db::DbKind;
use crate::core::schema::{
    Grant, GrantLevel, LevelInfo, Privilege, Quota, RoleGrant, UserDef, UserInfo, UserItem,
};
use crate::core::sql::user::{ADMIN_PRIVILEGES, oracle_script};

pub const PRIVILEGE: &str = "SELECT_CATALOG_ROLE";

/// 读不出密码摘要时写在导出的语句里，执行前要改成真正的密码。
const PASSWORD_PLACEHOLDER: &str = " IDENTIFIED BY \"<password>\"";

/// 连到的容器。不是 CDB 时授权没有范围。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Container {
    None,
    Root,
    Pdb,
}

pub(super) fn container(c: &Conn) -> Result<Container> {
    let rows = c.query(
        "SELECT SYS_CONTEXT('USERENV', 'CDB_NAME'), SYS_CONTEXT('USERENV', 'CON_ID') FROM dual",
        &[],
    )?;
    let first = rows.first();
    let get = |i| first.map(|r| text(r, i)).unwrap_or_default();
    Ok(match (get(0).is_empty(), get(1).as_str()) {
        (true, _) => Container::None,
        (_, "1") => Container::Root,
        _ => Container::Pdb,
    })
}

fn column(c: &Conn, sql: &str) -> Result<Vec<String>> {
    Ok(c.query(sql, &[])?.iter().map(|r| text(r, 0)).collect())
}

pub fn info(c: &Conn, major: u32) -> Result<UserInfo> {
    let mut global = column(c, "SELECT name FROM system_privilege_map ORDER BY name")?;
    // 管理权限存在密码文件里，读不到时不列出；SYSRAC 不能授予。
    let admin = c.query("SELECT 1 FROM v$pwfile_users WHERE ROWNUM = 1", &[]);
    global.retain(|p| p != "SYSRAC" && (admin.is_ok() || !ADMIN_PRIVILEGES.contains(&p.as_str())));
    let mut levels = Vec::new();
    // 模式级的授权（23ai 起）可以授予带 ANY 的权限。
    if major >= 23 {
        levels.push(LevelInfo {
            level: GrantLevel::Database,
            privileges: global
                .iter()
                .filter(|p| p.contains(" ANY"))
                .cloned()
                .collect(),
            grant_option: true,
        });
    }
    let table = [
        "SELECT",
        "READ",
        "INSERT",
        "UPDATE",
        "DELETE",
        "REFERENCES",
        "ALTER",
        "INDEX",
        "DEBUG",
        "FLASHBACK",
        "ON COMMIT REFRESH",
        "QUERY REWRITE",
        "MERGE VIEW",
    ];
    for (level, privileges) in [
        (GrantLevel::Table, &table[..]),
        (GrantLevel::Column, &["INSERT", "UPDATE", "REFERENCES"]),
        (GrantLevel::Sequence, &["SELECT", "ALTER", "KEEP SEQUENCE"]),
        (GrantLevel::Function, &["EXECUTE", "DEBUG"]),
        (GrantLevel::Procedure, &["EXECUTE", "DEBUG"]),
        (GrantLevel::Package, &["EXECUTE", "DEBUG"]),
        (GrantLevel::Type, &["EXECUTE", "DEBUG", "UNDER"]),
        (GrantLevel::Directory, &["READ", "WRITE", "EXECUTE"]),
    ] {
        levels.push(LevelInfo::new(level, privileges, true));
    }
    Ok(UserInfo {
        password_expire: false,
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
        default_roles: true,
        tablespaces: column(
            c,
            "SELECT tablespace_name FROM dba_tablespaces WHERE contents = 'PERMANENT' ORDER BY 1",
        )?,
        temp_tablespaces: column(
            c,
            "SELECT tablespace_name FROM dba_tablespaces WHERE contents = 'TEMPORARY' \
             UNION SELECT group_name FROM dba_tablespace_groups ORDER BY 1",
        )?,
        profiles: column(c, "SELECT DISTINCT profile FROM dba_profiles ORDER BY 1")?,
        expire_now: true,
        privilege_options: true,
        fixed_name: true,
        role_password: true,
        role_default_on: true,
        scopes: container(c)? == Container::Root,
        no_authentication: major >= 18,
        ..UserInfo::default()
    })
}

/// 全部用户和角色，数据库自带的排在后面。PUBLIC 不在字典里，授予它的权限所有用户都有。
pub fn list(c: &Conn) -> Result<Vec<UserItem>> {
    Ok(c.query(
        "SELECT name, is_role, oracle_maintained, \
         CASE WHEN is_role = 'N' AND name = SYS_CONTEXT('USERENV', 'SESSION_USER') THEN 'Y' ELSE 'N' END \
         FROM (SELECT username name, 'N' is_role, oracle_maintained FROM dba_users \
               UNION ALL SELECT role, 'Y', oracle_maintained FROM dba_roles \
               UNION ALL SELECT 'PUBLIC', 'Y', 'Y' FROM dual) \
         ORDER BY oracle_maintained, name",
        &[],
    )?
    .iter()
    .map(|r| UserItem {
        name: text(r, 0),
        host: String::new(),
        role: yes(r, 1),
        system: yes(r, 2),
        current: yes(r, 3),
    })
    .collect())
}

/// 字节数写成最大的整数单位。
fn size(bytes: &str) -> String {
    if bytes.starts_with('-') {
        return "UNLIMITED".into();
    }
    let Ok(mut n) = bytes.parse::<u64>() else {
        return bytes.into();
    };
    let mut unit = "";
    for u in ["K", "M", "G", "T"] {
        if n == 0 || n % 1024 != 0 {
            break;
        }
        (n, unit) = (n / 1024, u);
    }
    format!("{n}{unit}")
}

fn account(c: &Conn, name: &str) -> Result<Option<UserDef>> {
    let base = UserDef {
        name: name.into(),
        ..UserDef::default()
    };
    if name == "PUBLIC" {
        return Ok(Some(UserDef { role: true, ..base }));
    }
    if let Some(r) = c
        .query(
            "SELECT account_status, default_tablespace, temporary_tablespace, profile \
             FROM dba_users WHERE username = :1",
            &[name],
        )?
        .first()
    {
        let status = text(r, 0);
        let quotas = c
            .query(
                "SELECT tablespace_name, max_bytes, bytes FROM dba_ts_quotas \
                 WHERE username = :1 AND max_bytes <> 0 AND dropped = 'NO' ORDER BY tablespace_name",
                &[name],
            )?
            .iter()
            .map(|r| Quota {
                tablespace: text(r, 0),
                limit: size(&text(r, 1)),
                used: num(r, 2).unwrap_or(0),
            })
            .collect();
        return Ok(Some(UserDef {
            // 宽限期内还能登录，不算过期。
            expired: status.contains("EXPIRED") && !status.contains("GRACE"),
            locked: status.contains("LOCKED"),
            default_tablespace: text(r, 1),
            temp_tablespace: text(r, 2),
            profile: text(r, 3),
            quotas,
            ..base
        }));
    }
    Ok(c.query(
        "SELECT authentication_type FROM dba_roles WHERE role = :1",
        &[name],
    )?
    .first()
    .map(|r| UserDef {
        role: true,
        password_set: text(r, 0) == "PASSWORD",
        ..base
    }))
}

/// 一个账户的属性和授权。在根容器里 scope 选择编辑哪种范围的授权，为空时是所有容器。
pub fn load(c: &Conn, major: u32, name: &str, scope: &str) -> Result<Option<UserDef>> {
    let Some(mut def) = account(c, name)? else {
        return Ok(None);
    };
    // 可以在这里编辑的授权的 COMMON 值；不是 CDB 时都可以。
    let editable = match container(c)? {
        Container::None => None,
        Container::Pdb => Some(false),
        Container::Root => {
            def.scope = if scope == "current" { "current" } else { "all" }.into();
            Some(scope != "current")
        }
    };
    let own = |r: &Row, i: usize| editable.is_none_or(|e| yes(r, i) == e);

    let mut rows = c.query(
        "SELECT privilege, MAX(admin_option), common FROM dba_sys_privs WHERE grantee = :1 \
         GROUP BY privilege, common ORDER BY privilege",
        &[name],
    )?;
    if !def.role {
        rows.extend(admin_privileges(c, name));
    }
    for r in &rows {
        let p = text(r, 0);
        if !own(r, 2) {
            def.inherited.global.push(p);
            continue;
        }
        if yes(r, 1) {
            def.global_admin.push(p.clone());
        }
        def.global.push(p);
    }
    def.global.sort();

    for r in c.query(
        "SELECT granted_role, MAX(admin_option), MAX(default_role), common FROM dba_role_privs \
         WHERE grantee = :1 GROUP BY granted_role, common ORDER BY granted_role",
        &[name],
    )? {
        let role = RoleGrant {
            name: text(&r, 0),
            admin: yes(&r, 1),
            default: yes(&r, 2),
            ..RoleGrant::default()
        };
        if own(&r, 3) {
            def.roles.push(role);
        } else {
            def.inherited.roles.push(role);
        }
    }

    let mut sql = "SELECT type, owner, table_name, '' column_name, privilege, MAX(grantable), common \
         FROM dba_tab_privs WHERE grantee = :1 GROUP BY type, owner, table_name, privilege, common \
         UNION ALL SELECT 'COLUMN', owner, table_name, column_name, privilege, MAX(grantable), common \
         FROM dba_col_privs WHERE grantee = :2 GROUP BY owner, table_name, column_name, privilege, common"
        .to_string();
    if major >= 23 {
        sql += " UNION ALL SELECT 'SCHEMA', schema, '', '', privilege, MAX(admin_option), common \
                FROM dba_schema_privs WHERE grantee = :3 GROUP BY schema, privilege, common";
    }
    let binds = vec![name; if major >= 23 { 3 } else { 2 }];
    let mut found: BTreeMap<(GrantLevel, String, String, String), Grant> = BTreeMap::new();
    let q = |s: &str| DbKind::Oracle.quote_ident(s);
    for r in c.query(&sql, &binds)? {
        let (ty, owner, object, col) = (text(&r, 0), text(&r, 1), text(&r, 2), text(&r, 3));
        let (privilege, grantable) = (text(&r, 4), yes(&r, 5));
        let level = match ty.as_str() {
            "SCHEMA" => Some(GrantLevel::Database),
            "TABLE" | "VIEW" | "MATERIALIZED VIEW" => Some(GrantLevel::Table),
            "COLUMN" => Some(GrantLevel::Column),
            "SEQUENCE" => Some(GrantLevel::Sequence),
            "FUNCTION" => Some(GrantLevel::Function),
            "PROCEDURE" => Some(GrantLevel::Procedure),
            "PACKAGE" => Some(GrantLevel::Package),
            "TYPE" => Some(GrantLevel::Type),
            "DIRECTORY" => Some(GrantLevel::Directory),
            _ => None,
        };
        let on = match ty.as_str() {
            "SCHEMA" => format!("SCHEMA {}", q(&owner)),
            "USER" | "DIRECTORY" | "EDITION" => format!("{ty} {}", q(&object)),
            "MINING MODEL" | "JAVA SOURCE" | "JAVA RESOURCE" | "SQL TRANSLATION PROFILE" => {
                format!("{ty} {}.{}", q(&owner), q(&object))
            }
            _ => format!("{}.{}", q(&owner), q(&object)),
        };
        let what = if col.is_empty() {
            privilege.clone()
        } else {
            format!("{privilege} ({})", q(&col))
        };
        if !own(&r, 6) {
            def.inherited.grants.push(format!("{what} ON {on}"));
            continue;
        }
        let Some(level) = level else {
            let with = if grantable { " WITH GRANT OPTION" } else { "" };
            def.others
                .push(format!("GRANT {what} ON {on} TO {}{with}", q(name)));
            continue;
        };
        let owner = if level == GrantLevel::Directory {
            String::new()
        } else {
            owner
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
        if grantable {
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
    def.others.sort();
    def.inherited.grants.sort();
    Ok(Some(def))
}

/// 密码文件里的管理权限，列和 DBA_SYS_PRIVS 的查询一样。读不到时当作没有，这时界面也不能授予。
fn admin_privileges(c: &Conn, name: &str) -> Vec<Row> {
    let list = ADMIN_PRIVILEGES.map(str::to_lowercase).join(", ");
    // PDB 里能看到根容器的行（CON_ID 为 0），那些不能在这里撤销。
    let sql = format!(
        "SELECT {list}, CASE WHEN con_id = SYS_CONTEXT('USERENV', 'CON_ID') \
           AND SYS_CONTEXT('USERENV', 'CON_ID') <> '1' THEN 'NO' ELSE 'YES' END \
         FROM v$pwfile_users WHERE username = :1"
    );
    let rows = c.query(&sql, &[name]).unwrap_or_default();
    let mut out: Vec<Row> = Vec::new();
    for r in &rows {
        let common = r.last().cloned().flatten();
        for (i, p) in ADMIN_PRIVILEGES.iter().enumerate() {
            let row: Row = vec![Some(p.to_string()), Some("NO".into()), common.clone()];
            if text(r, i) == "TRUE" && !out.contains(&row) {
                out.push(row);
            }
        }
    }
    out
}

/// 从 `CREATE USER ...` 里取出带摘要的 IDENTIFIED 子句。
fn verifier(ddl: &str) -> Option<String> {
    let at = ddl.find("IDENTIFIED BY VALUES '")?;
    let rest = &ddl[at..];
    let open = rest.find('\'')?;
    let end = open + 1 + rest[open + 1..].find('\'')?;
    Some(format!(" {}", &rest[..=end]))
}

/// 导出用的认证子句。没有权限读密码的摘要时写成占位的密码。
fn identified(c: &Conn, def: &UserDef) -> Result<String> {
    let name = def.name.as_str();
    let (view, column, ty, external) = if def.role {
        ("dba_roles", "role", "ROLE", "NULL")
    } else {
        ("dba_users", "username", "USER", "external_name")
    };
    let rows = c.query(
        &format!("SELECT authentication_type, {external} FROM {view} WHERE {column} = :1"),
        &[name],
    )?;
    let Some(r) = rows.first() else {
        return Ok(String::new());
    };
    let external = match text(r, 1) {
        s if s.is_empty() => s,
        s => format!(" AS '{}'", s.replace('\'', "''")),
    };
    Ok(match text(r, 0).as_str() {
        "PASSWORD" => c
            .query(
                &format!("SELECT DBMS_METADATA.GET_DDL('{ty}', :1) FROM dual"),
                &[name],
            )
            .ok()
            .and_then(|r| verifier(&text(r.first()?, 0)))
            .unwrap_or_else(|| PASSWORD_PLACEHOLDER.into()),
        "EXTERNAL" => format!(" IDENTIFIED EXTERNALLY{external}"),
        "GLOBAL" => format!(" IDENTIFIED GLOBALLY{external}"),
        "NONE" if !def.role => " NO AUTHENTICATION".into(),
        _ => String::new(),
    })
}

/// 重新建出账户的语句。在根容器里包含两种范围的授权，在 PDB 里不包含根容器授予的。
pub fn script(c: &Conn, major: u32, name: &str) -> Result<Option<Vec<String>>> {
    let Some(def) = load(c, major, name, "all")? else {
        return Ok(None);
    };
    let info = info(c, major)?;
    let auth = identified(c, &def)?;
    let common = name == "PUBLIC"
        || container(c)? == Container::Pdb
            && !c
                .query(
                    "SELECT 1 FROM dba_users WHERE username = :1 AND common = 'YES' \
                     UNION ALL SELECT 1 FROM dba_roles WHERE role = :2 AND common = 'YES'",
                    &[name, name],
                )?
                .is_empty();
    let build = |d: &UserDef, create: bool| {
        oracle_script(&info, d, &auth, create).map_err(|m| Error {
            code: 0,
            message: m.text().to_string(),
            offset: 0,
        })
    };
    let mut out = build(&def, !common)?;
    if info.scopes {
        let local = load(c, major, name, "current")?.unwrap_or_default();
        out.extend(build(&local, false)?);
    }
    Ok(Some(out))
}

/// 用户拥有的对象，写成 `TABLE T1`；在根容器里包含各个打开的 PDB 里的，后面带上容器名。
pub fn owned(c: &Conn, name: &str) -> Result<Vec<String>> {
    let sql = if container(c)? == Container::Root {
        "SELECT o.object_type, o.object_name, p.name FROM cdb_objects o LEFT JOIN v$pdbs p ON p.con_id = o.con_id \
         WHERE o.owner = :1 AND o.subobject_name IS NULL ORDER BY 3 NULLS FIRST, 1, 2"
    } else {
        "SELECT object_type, object_name, NULL FROM dba_objects \
         WHERE owner = :1 AND subobject_name IS NULL ORDER BY 1, 2"
    };
    Ok(c.query(sql, &[name])?
        .iter()
        .map(|r| match text(r, 2) {
            p if p.is_empty() => format!("{} {}", text(r, 0), text(r, 1)),
            p => format!("{} {} ({p})", text(r, 0), text(r, 1)),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(size("-1"), "UNLIMITED");
        assert_eq!(size("10485760"), "10M");
        assert_eq!(size("1025"), "1025");
        assert_eq!(size("1536"), "1536");
        assert_eq!(
            verifier("CREATE USER \"A\" IDENTIFIED BY VALUES 'S:1;T:2'\n DEFAULT").as_deref(),
            Some(" IDENTIFIED BY VALUES 'S:1;T:2'")
        );
        assert_eq!(verifier("CREATE USER \"A\""), None);
    }
}
