//! 登录名、服务器角色、数据库用户和角色。账户怎么分级见 `core/sql/user/mssql.rs`。

use super::meta::{lit, num, text, yes};
use super::*;
use crate::core::schema::{Grant, GrantLevel, LevelInfo, Privilege, RoleGrant};
use crate::core::sql::user::{MSSQL_AUTH, mssql_script};

/// 没有权限时说明缺哪个。
pub(super) fn need<T>(r: DbResult<T>, privilege: &str) -> DbResult<T> {
    r.map_err(|e| {
        if denied(&e) {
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

const TABLE: [&str; 10] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "REFERENCES",
    "ALTER",
    "CONTROL",
    "TAKE OWNERSHIP",
    "VIEW CHANGE TRACKING",
    "VIEW DEFINITION",
];
const SCHEMA: [&str; 12] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "EXECUTE",
    "REFERENCES",
    "ALTER",
    "CONTROL",
    "CREATE SEQUENCE",
    "TAKE OWNERSHIP",
    "VIEW CHANGE TRACKING",
    "VIEW DEFINITION",
];
const FUNCTION: [&str; 10] = [
    "EXECUTE",
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "REFERENCES",
    "ALTER",
    "CONTROL",
    "TAKE OWNERSHIP",
    "VIEW DEFINITION",
];
const PROCEDURE: [&str; 5] = [
    "EXECUTE",
    "ALTER",
    "CONTROL",
    "TAKE OWNERSHIP",
    "VIEW DEFINITION",
];
const SEQUENCE: [&str; 6] = [
    "UPDATE",
    "REFERENCES",
    "ALTER",
    "CONTROL",
    "TAKE OWNERSHIP",
    "VIEW DEFINITION",
];
const TYPE: [&str; 5] = [
    "EXECUTE",
    "REFERENCES",
    "CONTROL",
    "TAKE OWNERSHIP",
    "VIEW DEFINITION",
];

/// 登录名和用户的类型换成验证方式；`has_login` 是数据库用户能不能登录。
fn auth(ty: &str, has_login: bool) -> &'static str {
    match ty.trim() {
        "U" | "G" => MSSQL_AUTH[1],
        "E" | "X" => MSSQL_AUTH[2],
        _ if !has_login => MSSQL_AUTH[3],
        _ => MSSQL_AUTH[0],
    }
}

/// 一行授权加进去：state 是 G（授予）、W（可以转授）、D（拒绝）。
fn put(
    privs: &mut Vec<String>,
    grantable: &mut Vec<String>,
    denied: &mut Vec<String>,
    state: &str,
    name: String,
) {
    match state.trim() {
        "D" => denied.push(name),
        "W" => {
            privs.push(name.clone());
            grantable.push(name);
        }
        _ => privs.push(name),
    }
}

impl MssqlSession {
    /// 有服务器一级的登录名：不是 Azure SQL Database，或连到了它的 master。
    fn has_logins(&self) -> bool {
        !self.server.azure || self.client.database().eq_ignore_ascii_case("master")
    }

    pub(super) async fn load_user_info(&mut self) -> DbResult<UserInfo> {
        let logins = self.has_logins();
        let mut global = Vec::new();
        let mut database = Vec::new();
        for r in self
            .rows(
                "SELECT class_desc, permission_name FROM sys.fn_builtin_permissions(DEFAULT) \
                 WHERE class_desc IN (N'SERVER', N'DATABASE') ORDER BY class_desc, permission_name",
            )
            .await?
        {
            let name = text(&r, 1);
            if text(&r, 0) == "DATABASE" {
                database.push(name);
            } else if logins {
                global.push(Privilege {
                    name,
                    comment: String::new(),
                });
            }
        }
        let names: Vec<&str> = database.iter().map(String::as_str).collect();
        let databases = self.database_names().await?;
        Ok(UserInfo {
            plugins: MSSQL_AUTH.map(String::from).to_vec(),
            lock: logins,
            global,
            levels: vec![
                LevelInfo::new(GrantLevel::Database, &names, true),
                LevelInfo::new(GrantLevel::Schema, &SCHEMA, true),
                LevelInfo::new(GrantLevel::Table, &TABLE, true),
                LevelInfo::new(
                    GrantLevel::Column,
                    &["SELECT", "UPDATE", "REFERENCES"],
                    true,
                ),
                LevelInfo::new(GrantLevel::Function, &FUNCTION, true),
                LevelInfo::new(GrantLevel::Procedure, &PROCEDURE, true),
                LevelInfo::new(GrantLevel::Sequence, &SEQUENCE, true),
                LevelInfo::new(GrantLevel::Type, &TYPE, true),
            ],
            per_database: true,
            roles: true,
            role_host: true,
            privilege_options: true,
            deny: true,
            logins,
            account_databases: databases,
            password_policy: !self.server.azure,
            switch_database: !self.server.azure,
            ..Default::default()
        })
    }

    pub(super) async fn load_users(&mut self) -> DbResult<Vec<UserItem>> {
        let mut out = Vec::new();
        if self.has_logins() {
            // Azure SQL Database 没有 sys.server_role_members 之外的服务器角色信息，只列登录名。
            let sql = if self.server.azure {
                "SELECT name, 'S', 0, CASE WHEN sid = SUSER_SID() THEN 1 ELSE 0 END FROM sys.sql_logins ORDER BY name"
            } else {
                "SELECT name, type, CASE WHEN is_fixed_role = 1 OR principal_id = 2 OR name LIKE N'##%' OR name LIKE N'NT %' \
                 THEN 1 ELSE 0 END, CASE WHEN sid = SUSER_SID() THEN 1 ELSE 0 END FROM sys.server_principals \
                 WHERE type IN ('S', 'U', 'G', 'E', 'X', 'R') ORDER BY name"
            };
            for r in self.rows(sql).await? {
                out.push(UserItem {
                    name: text(&r, 0),
                    host: String::new(),
                    role: text(&r, 1).trim() == "R",
                    system: yes(&r, 2),
                    current: yes(&r, 3),
                });
            }
        }
        // 各个库里的角色，以及没有对应登录名的用户；Azure SQL Database 只能看当前的库。
        let current = self.client.database().to_string();
        let databases = if self.server.azure {
            vec![current]
        } else {
            self.database_names().await?
        };
        let logins = if self.server.azure {
            ""
        } else {
            " AND (p.type = 'R' OR p.sid IS NULL OR NOT EXISTS (SELECT 1 FROM sys.server_principals s WHERE s.sid = p.sid))"
        };
        for db in databases {
            let rows = self
                .rows(&format!(
                    "SELECT p.name, p.type, CASE WHEN p.is_fixed_role = 1 OR p.principal_id = 0 THEN 1 ELSE 0 END \
                     FROM {}.sys.database_principals p WHERE p.type IN ('S', 'U', 'G', 'E', 'X', 'R') \
                     AND (p.type = 'R' OR p.principal_id > 4){logins} ORDER BY p.name",
                    K.quote_ident(&db)
                ))
                .await;
            let rows = match rows {
                Ok(r) => r,
                Err(e) if e.connection_lost => return Err(e),
                // 正在还原或没有权限的库跳过。
                Err(_) => continue,
            };
            out.extend(rows.iter().map(|r| UserItem {
                name: text(r, 0),
                host: db.clone(),
                role: text(r, 1).trim() == "R",
                current: false,
                system: yes(r, 2),
            }));
        }
        Ok(out)
    }

    pub(super) async fn load_user(&mut self, name: &str, host: &str) -> DbResult<Option<UserDef>> {
        let database = self.client.database().to_string();
        let mut def = UserDef {
            name: name.into(),
            host: host.into(),
            database,
            ..Default::default()
        };
        if host.is_empty() {
            if !self.server_side(name, &mut def).await? {
                return Ok(None);
            }
            if def.role {
                return Ok(Some(def));
            }
            // 登录名在这个库里对应的用户。
            self.database_side(&format!("p.sid = SUSER_SID({})", lit(name)), &mut def)
                .await?;
            return Ok(Some(def));
        }
        let found = self
            .database_side(&format!("p.name = {}", lit(name)), &mut def)
            .await?;
        def.db_user.clear();
        Ok(found.then_some(def))
    }

    /// 登录名或服务器角色本身，以及服务器一级的角色和权限。
    async fn server_side(&mut self, name: &str, def: &mut UserDef) -> DbResult<bool> {
        let n = lit(name);
        if self.server.azure {
            let rows = self
                .rows(&format!(
                    "SELECT is_disabled, default_database_name FROM sys.sql_logins WHERE name = {n}"
                ))
                .await?;
            let Some(r) = rows.first() else {
                return Ok(false);
            };
            def.plugin = MSSQL_AUTH[0].into();
            def.locked = yes(r, 0);
            def.check_policy = true;
            return Ok(true);
        }
        let rows = self
            .rows(&format!(
                "SELECT p.type, p.is_disabled, p.default_database_name, l.is_policy_checked, l.is_expiration_checked, \
                 CAST(LOGINPROPERTY(p.name, 'IsMustChange') AS int), p.principal_id FROM sys.server_principals p \
                 LEFT JOIN sys.sql_logins l ON l.principal_id = p.principal_id WHERE p.name = {n}"
            ))
            .await?;
        let Some(r) = rows.first() else {
            return Ok(false);
        };
        let ty = text(r, 0);
        def.role = ty.trim() == "R";
        if !def.role {
            def.plugin = auth(&ty, true).into();
            def.locked = yes(r, 1);
            def.default_database = text(r, 2);
            def.check_policy = yes(r, 3);
            def.check_expiration = yes(r, 4);
            def.must_change = num(r, 5) == Some(1);
        }
        let id = text(r, 6);
        def.roles = self
            .rows(&format!(
                "SELECT r.name FROM sys.server_role_members m JOIN sys.server_principals r \
                 ON r.principal_id = m.role_principal_id WHERE m.member_principal_id = {id} ORDER BY r.name"
            ))
            .await?
            .iter()
            .map(|r| RoleGrant {
                name: text(r, 0),
                ..Default::default()
            })
            .collect();
        let to = K.quote_ident(name);
        for r in self
            .rows(&format!(
                "SELECT p.class, p.state, p.permission_name, p.class_desc, CASE p.class WHEN 101 THEN SUSER_NAME(p.major_id) \
                 WHEN 105 THEN (SELECT e.name FROM sys.endpoints e WHERE e.endpoint_id = p.major_id) END \
                 FROM sys.server_permissions p WHERE p.grantee_principal_id = {id} ORDER BY p.permission_name"
            ))
            .await?
        {
            let (state, permission) = (text(&r, 1), text(&r, 2));
            if num(&r, 0) == Some(100) {
                put(
                    &mut def.global,
                    &mut def.global_admin,
                    &mut def.global_denied,
                    &state,
                    permission,
                );
            } else {
                let class = if num(&r, 0) == Some(101) {
                    "LOGIN"
                } else {
                    "ENDPOINT"
                };
                def.others.push(other(
                    &state,
                    &permission,
                    &format!("{class}::{}", K.quote_ident(&text(&r, 4))),
                    &to,
                ));
            }
        }
        Ok(true)
    }

    /// 数据库用户或角色本身，以及当前库里的角色和权限。没有时返回 false。
    async fn database_side(&mut self, filter: &str, def: &mut UserDef) -> DbResult<bool> {
        let rows = self
            .rows(&format!(
                "SELECT p.principal_id, p.name, p.type, p.default_schema_name, p.authentication_type \
                 FROM sys.database_principals p WHERE {filter} AND p.type IN ('S', 'U', 'G', 'E', 'X', 'R')"
            ))
            .await?;
        let Some(r) = rows.first() else {
            return Ok(false);
        };
        let id = text(r, 0);
        def.db_user = text(r, 1);
        def.default_schema = text(r, 3);
        if !def.host.is_empty() {
            let ty = text(r, 2);
            def.role = ty.trim() == "R";
            if !def.role {
                def.plugin = auth(&ty, num(r, 4).is_some_and(|n| n > 0)).into();
            }
        }
        let database = self.client.database().to_string();
        let roles = self
            .rows(&format!(
                "SELECT r.name FROM sys.database_role_members m JOIN sys.database_principals r \
                 ON r.principal_id = m.role_principal_id WHERE m.member_principal_id = {id} ORDER BY r.name"
            ))
            .await?;
        def.roles.extend(roles.iter().map(|r| RoleGrant {
            name: text(r, 0),
            host: database.clone(),
            ..Default::default()
        }));
        self.database_grants(&id, &database, def).await
    }

    async fn database_grants(
        &mut self,
        id: &str,
        database: &str,
        def: &mut UserDef,
    ) -> DbResult<bool> {
        let rows = self
            .rows(&format!(
                "SELECT p.class, p.state, p.permission_name, \
                 CASE p.class WHEN 1 THEN SCHEMA_NAME(o.schema_id) WHEN 3 THEN SCHEMA_NAME(p.major_id) \
                 WHEN 6 THEN SCHEMA_NAME(t.schema_id) END, \
                 CASE p.class WHEN 1 THEN o.name WHEN 6 THEN t.name WHEN 4 THEN USER_NAME(p.major_id) \
                 WHEN 5 THEN a.name WHEN 24 THEN k.name WHEN 25 THEN c.name WHEN 26 THEN s.name END, \
                 CASE WHEN p.class = 1 AND p.minor_id > 0 THEN COL_NAME(p.major_id, p.minor_id) END, o.type, p.class_desc, u.type \
                 FROM sys.database_permissions p \
                 LEFT JOIN sys.all_objects o ON p.class = 1 AND o.object_id = p.major_id \
                 LEFT JOIN sys.types t ON p.class = 6 AND t.user_type_id = p.major_id \
                 LEFT JOIN sys.database_principals u ON p.class = 4 AND u.principal_id = p.major_id \
                 LEFT JOIN sys.assemblies a ON p.class = 5 AND a.assembly_id = p.major_id \
                 LEFT JOIN sys.symmetric_keys k ON p.class = 24 AND k.symmetric_key_id = p.major_id \
                 LEFT JOIN sys.certificates c ON p.class = 25 AND c.certificate_id = p.major_id \
                 LEFT JOIN sys.asymmetric_keys s ON p.class = 26 AND s.asymmetric_key_id = p.major_id \
                 WHERE p.grantee_principal_id = {id} ORDER BY p.class, 4, 5, p.minor_id, p.permission_name"
            ))
            .await?;
        let to = K.quote_ident(if def.host.is_empty() {
            &def.db_user
        } else {
            &def.name
        });
        for r in &rows {
            let class = num(r, 0).unwrap_or(0);
            let (state, permission) = (text(r, 1), text(r, 2));
            let (schema, name, column) = (text(r, 3), text(r, 4), text(r, 5));
            let level = match (class, text(r, 6).trim()) {
                (0, _) => Some(GrantLevel::Database),
                (3, _) => Some(GrantLevel::Schema),
                (6, _) => Some(GrantLevel::Type),
                // 看不到名称的对象。
                (1, _) if name.is_empty() => continue,
                (1, _) if !column.is_empty() => Some(GrantLevel::Column),
                (1, "U" | "V" | "S" | "IT") => Some(GrantLevel::Table),
                (1, "FN" | "IF" | "TF" | "FS" | "FT" | "AF") => Some(GrantLevel::Function),
                (1, "P" | "PC" | "X") => Some(GrantLevel::Procedure),
                (1, "SO") => Some(GrantLevel::Sequence),
                _ => None,
            };
            let Some(level) = level else {
                let kind = match class {
                    1 => "OBJECT".to_string(),
                    4 if text(r, 8).trim() == "R" => "ROLE".into(),
                    4 => "USER".into(),
                    _ => text(r, 7).replace('_', " "),
                };
                let on = match class {
                    1 => format!("{kind}::{}", K.qualified("", &schema, &name)),
                    _ => format!("{kind}::{}", K.quote_ident(&name)),
                };
                def.others.push(other(&state, &permission, &on, &to));
                continue;
            };
            let same = |g: &Grant| {
                g.level == level && g.schema == schema && g.name == name && g.column == column
            };
            if !def.grants.last().is_some_and(same) {
                def.grants.push(Grant {
                    level,
                    database: database.into(),
                    schema: schema.clone(),
                    name: name.clone(),
                    column: column.clone(),
                    ..Default::default()
                });
            }
            if let Some(g) = def.grants.last_mut() {
                put(
                    &mut g.privileges,
                    &mut g.grantable,
                    &mut g.denied,
                    &state,
                    permission,
                );
            }
        }
        Ok(true)
    }

    /// 重新建出账户的语句。登录名带上密码的散列和 SID，换到别的服务器后密码和各库里的用户仍然对得上。
    pub(super) async fn load_user_script(
        &mut self,
        name: &str,
        host: &str,
    ) -> DbResult<Option<Vec<String>>> {
        let Some(def) = self.load_user(name, host).await? else {
            return Ok(None);
        };
        let mut identified = String::new();
        let mut create = true;
        if host.is_empty() && !self.server.azure {
            let rows = self
                .rows(&format!(
                    "SELECT CONVERT(nvarchar(600), l.password_hash, 1), CONVERT(nvarchar(200), p.sid, 1), p.is_fixed_role, \
                     p.principal_id FROM sys.server_principals p LEFT JOIN sys.sql_logins l \
                     ON l.principal_id = p.principal_id WHERE p.name = {}",
                    lit(name)
                ))
                .await?;
            if let Some(r) = rows.first() {
                // sa 和 public 的编号是 1 和 2。
                create = !yes(r, 2) && num(r, 3).is_some_and(|n| n > 2);
                if !text(r, 0).is_empty() {
                    identified = format!("PASSWORD = {} HASHED, SID = {}", text(r, 0), text(r, 1));
                }
            }
        } else if !host.is_empty() {
            let rows = self
                .rows(&format!(
                    "SELECT is_fixed_role, principal_id FROM sys.database_principals WHERE name = {}",
                    lit(name)
                ))
                .await?;
            create = rows
                .first()
                .is_some_and(|r| !yes(r, 0) && num(r, 1).is_some_and(|n| n > 0));
        }
        let info = UserInfo {
            password_policy: !self.server.azure,
            switch_database: !self.server.azure,
            ..Default::default()
        };
        mssql_script(&info, &def, &identified, create)
            .map(Some)
            .map_err(|m| DbError::new(m.text()))
    }
}

fn other(state: &str, permission: &str, on: &str, to: &str) -> String {
    match state.trim() {
        "D" => format!("DENY {permission} ON {on} TO {to}"),
        "W" => format!("GRANT {permission} ON {on} TO {to} WITH GRANT OPTION"),
        _ => format!("GRANT {permission} ON {on} TO {to}"),
    }
}
