use rain_data::core::schema::Quota;

use super::oracle::{A, Server, USER_PASSWORD, first, ok, tab_on};
use super::*;

const USER: &str = "RD_U";
const ROLE: &str = "RD_R";
const PASSWORD: &str = "Pw'it_1234";

pub fn req(old: Option<&UserDef>, new: &UserDef) -> UserReq {
    UserReq {
        database: String::new(),
        original: old.cloned(),
        user: new.clone(),
    }
}

pub fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn grant(level: GrantLevel, name: &str, privileges: &[&str], grantable: &[&str]) -> Grant {
    Grant {
        level,
        database: if level == GrantLevel::Directory {
            ""
        } else {
            A
        }
        .into(),
        name: name.into(),
        privileges: strs(privileges),
        grantable: strs(grantable),
        ..Grant::default()
    }
}

pub fn column(name: &str, privileges: &[&str]) -> Grant {
    Grant {
        column: name.into(),
        ..grant(GrantLevel::Column, "U_T", privileges, &[])
    }
}

pub fn role(name: &str, admin: bool, default: bool) -> RoleGrant {
    RoleGrant {
        name: name.into(),
        admin,
        default,
        ..RoleGrant::default()
    }
}

pub fn drop_req(user: &UserDef, cascade: bool) -> DropReq {
    DropReq {
        user: user.clone(),
        release: false,
        reassign: String::new(),
        cascade,
    }
}

/// 只比较能编辑的内容。
pub fn same(a: &UserDef, b: &UserDef) {
    let clean = |u: &UserDef| {
        let mut u = u.clone();
        u.password.clear();
        u.quotas.iter_mut().for_each(|q| q.used = 0);
        u.global.sort();
        u.global_admin.sort();
        u.grants.sort_by(|a, b| {
            (a.level, &a.database, &a.name, &a.column).cmp(&(
                b.level,
                &b.database,
                &b.name,
                &b.column,
            ))
        });
        u
    };
    assert_eq!(clean(a), clean(b));
}

pub async fn save(f: &Fixture, id: &str, old: Option<&UserDef>, new: &UserDef) -> UserDef {
    let r = req(old, new);
    if let Err(e) = user::save(&f.pool, id, &r).await {
        let sql = user::statements(&f.pool, id, &r).await;
        panic!("{e}\n{sql:#?}");
    }
    let got = user::load(&f.pool, id, &new.scope, &new.name, "")
        .await
        .unwrap();
    same(&got, new);
    got
}

/// 用户、角色和权限；admin 是 PDB 里的 SYSTEM。
pub async fn run(f: &Fixture, admin: &str, server: &Server, password: &str) {
    let tab = tab_on(f, admin, A).await;
    cleanup(f, &tab).await;
    ok(
        f,
        &tab,
        "CREATE TABLE u_t (id NUMBER PRIMARY KEY, a NUMBER, \"b\" NUMBER);\n\
         INSERT INTO u_t VALUES (1, 2, 3);\n\
         CREATE SEQUENCE u_s;\n\
         CREATE TYPE u_ty AS OBJECT (x NUMBER) NOT FINAL;",
    )
    .await;
    for sql in [
        "CREATE FUNCTION u_f RETURN NUMBER IS BEGIN RETURN 7; END;",
        "CREATE PROCEDURE u_p IS BEGIN NULL; END;",
        "CREATE PACKAGE u_pkg IS PROCEDURE p; END;",
    ] {
        ok(f, &tab, sql).await;
    }

    let info = user::info(&f.pool, admin).await.unwrap();
    assert!(info.fixed_name && info.privilege_options && !info.scopes);
    assert!(info.tablespaces.iter().any(|t| t == "USERS"), "{info:?}");
    assert!(info.temp_tablespaces.iter().any(|t| t == "TEMP"));
    assert!(info.profiles.iter().any(|t| t == "DEFAULT"));
    let schemas = info.levels.iter().any(|l| l.level == GrantLevel::Database);

    // 带密码的角色，取消密码。
    let mut r = UserDef {
        name: ROLE.into(),
        role: true,
        password: "x".into(),
        password_set: true,
        global: strs(&["CREATE VIEW"]),
        ..UserDef::default()
    };
    r.grants = vec![grant(GrantLevel::Table, "U_T", &["SELECT"], &[])];
    let old = save(f, admin, None, &r).await;
    let r = save(
        f,
        admin,
        Some(&old),
        &UserDef {
            password_set: false,
            ..old.clone()
        },
    )
    .await;

    let mut u = UserDef {
        name: USER.into(),
        password: PASSWORD.into(),
        default_tablespace: "USERS".into(),
        temp_tablespace: "TEMP".into(),
        profile: "DEFAULT".into(),
        quotas: vec![Quota {
            tablespace: "USERS".into(),
            limit: "10M".into(),
            used: 0,
        }],
        global: strs(&["CREATE SESSION", "CREATE TABLE"]),
        global_admin: strs(&["CREATE TABLE"]),
        roles: vec![
            role(ROLE, true, true),
            role("SELECT_CATALOG_ROLE", false, false),
        ],
        grants: vec![
            grant(GrantLevel::Table, "U_T", &["DELETE", "INSERT"], &["INSERT"]),
            column("A", &["REFERENCES", "UPDATE"]),
            column("b", &["UPDATE"]),
            grant(GrantLevel::Sequence, "U_S", &["SELECT"], &[]),
            grant(GrantLevel::Function, "U_F", &["EXECUTE"], &["EXECUTE"]),
            grant(GrantLevel::Procedure, "U_P", &["DEBUG", "EXECUTE"], &[]),
            grant(GrantLevel::Package, "U_PKG", &["EXECUTE"], &[]),
            grant(GrantLevel::Type, "U_TY", &["EXECUTE", "UNDER"], &[]),
            grant(GrantLevel::Directory, "DATA_PUMP_DIR", &["READ"], &["READ"]),
        ],
        ..UserDef::default()
    };
    if schemas {
        u.grants.push(grant(
            GrantLevel::Database,
            "",
            &["EXECUTE ANY PROCEDURE", "SELECT ANY TABLE"],
            &["SELECT ANY TABLE"],
        ));
    }
    let preview = user::statements(&f.pool, admin, &req(None, &u))
        .await
        .unwrap();
    assert!(
        preview[0].contains("IDENTIFIED BY \"******\""),
        "{preview:?}"
    );
    assert!(!preview.iter().any(|s| s.contains("Pw'")), "{preview:?}");
    let loaded = save(f, admin, None, &u).await;
    assert!(
        user::statements(&f.pool, admin, &req(Some(&loaded), &loaded))
            .await
            .unwrap()
            .is_empty()
    );
    let listed = user::list(&f.pool, admin).await.unwrap();
    let find = |n: &str| listed.iter().find(|x| x.name == n).unwrap();
    assert!(!find(USER).role && !find(USER).system && find(ROLE).role);
    assert!(find("SYS").system && find("PUBLIC").system && find("SYSTEM").current);

    // 用新用户登录，权限和默认启用的角色都生效。
    let login = f.save(server.conn(USER, PASSWORD));
    let t = tab_on(f, &login, USER).await;
    assert_eq!(
        first(
            f,
            &t,
            "SELECT a, rd_a.u_f(), rd_a.u_s.NEXTVAL FROM rd_a.u_t"
        )
        .await,
        json!(["2", "7", "1"])
    );
    ok(f, &t, "UPDATE rd_a.u_t SET a = 5, \"b\" = 6; COMMIT").await;
    if !schemas {
        let ev = f.run(&t.id, "UPDATE rd_a.u_t SET id = 5", 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    }
    let roles = "SELECT COUNT(*) FROM session_roles WHERE role IN ('RD_R', 'SELECT_CATALOG_ROLE')";
    assert_eq!(first(f, &t, roles).await, json!(["1"]));
    ok(f, &t, "CREATE TABLE mine (id NUMBER)").await;
    // 没有权限的用户看不到账户列表时说明缺什么。
    f.pool.tab_close(&t.id);
    f.pool.close(&login);

    // 导出后删掉重建，除了密码都一样。
    let script = user::script(&f.pool, admin, "", USER, "").await.unwrap();
    assert!(
        script[0].contains("IDENTIFIED BY VALUES '") || script[0].contains("<password>"),
        "{script:?}"
    );

    // 删除时先列出拥有的对象，不带 CASCADE 被拒绝。
    let plan = user::drop_plan(&f.pool, admin, &drop_req(&loaded, false))
        .await
        .unwrap();
    assert_eq!(
        (&plan.owned[..], plan.owned_total),
        (&strs(&["TABLE MINE"])[..], 1)
    );
    // 刚断开的会话还要一会儿才消失，这之前报的是用户正在连接。
    for i in 0.. {
        let e = user::drop(&f.pool, admin, &drop_req(&loaded, false))
            .await
            .unwrap_err();
        let text = format!("{e:?}");
        if text.contains("ORA-01922") {
            break;
        }
        assert!(i < 20 && text.contains("ORA-01940"), "{text}");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    user::drop(&f.pool, admin, &drop_req(&loaded, true))
        .await
        .unwrap();
    let gone = user::load(&f.pool, admin, "", USER, "").await.unwrap_err();
    assert_eq!(gone.code, 600009);
    let again = script.join(";\n").replace("<password>", "New_1234");
    ok(f, &tab, &again).await;
    let loaded = user::load(&f.pool, admin, "", USER, "").await.unwrap();
    same(&loaded, &u);

    // 修改：少一列、取消转授、换配额、锁定、换默认角色。
    let mut changed = loaded.clone();
    changed.password = "Other_123".into();
    changed.locked = true;
    changed.expired = true;
    changed.quotas = vec![Quota {
        tablespace: "SYSAUX".into(),
        limit: "UNLIMITED".into(),
        used: 0,
    }];
    changed.global = strs(&["CREATE SESSION", "CREATE TABLE", "UNLIMITED TABLESPACE"]);
    changed.global_admin = strs(&["CREATE SESSION"]);
    changed.roles = vec![
        role(ROLE, false, false),
        role("SELECT_CATALOG_ROLE", false, true),
    ];
    changed.grants = vec![
        grant(GrantLevel::Table, "U_T", &["INSERT", "SELECT"], &["SELECT"]),
        column("A", &["INSERT", "UPDATE"]),
        grant(GrantLevel::Function, "U_F", &["EXECUTE"], &[]),
        grant(
            GrantLevel::Directory,
            "DATA_PUMP_DIR",
            &["READ", "WRITE"],
            &["READ"],
        ),
    ];
    let now = save(f, admin, Some(&loaded), &changed).await;
    // 列上的 INSERT 也只能整表撤销。
    let mut fewer = now.clone();
    fewer.grants.retain(|g| g.level != GrantLevel::Column);
    fewer.locked = false;
    fewer.password = "Other_124".into();
    fewer.expired = false;
    let now = save(f, admin, Some(&now), &fewer).await;

    // 没有密码、不能登录的用户。
    if info.no_authentication {
        user::drop(&f.pool, admin, &drop_req(&now, false))
            .await
            .unwrap();
        let schema = UserDef {
            name: USER.into(),
            default_tablespace: "USERS".into(),
            temp_tablespace: "TEMP".into(),
            profile: "DEFAULT".into(),
            ..UserDef::default()
        };
        save(f, admin, None, &schema).await;
        let script = user::script(&f.pool, admin, "", USER, "").await.unwrap();
        assert!(script[0].contains("NO AUTHENTICATION"), "{script:?}");
    }

    // 只读连接只能查看。
    let mut c = server.conn("system", password);
    c.read_only = true;
    let ro = f.save(c);
    f.pool.open(&ro, None).await.unwrap();
    assert!(!user::list(&f.pool, &ro).await.unwrap().is_empty());
    let denied = [
        user::save(&f.pool, &ro, &req(None, &u)).await.err(),
        user::drop(&f.pool, &ro, &drop_req(&u, true)).await.err(),
    ];
    for e in denied {
        assert_eq!(e.unwrap().msg.i18n, "err.readOnly");
    }
    f.pool.close(&ro);

    user::drop(&f.pool, admin, &drop_req(&r, false))
        .await
        .unwrap();
    root(f, admin, &tab, server, password).await;
    cleanup(f, &tab).await;
    f.pool.tab_close(&tab.id);

    // 看不到数据字典的用户，说明缺哪个权限。
    let limited = f.save(server.conn("RD_LIMITED", USER_PASSWORD));
    f.pool.open(&limited, None).await.unwrap();
    let e = user::list(&f.pool, &limited).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.privilegeRequired", "{e}");
    f.pool.close(&limited);
}

/// 根容器：公用用户的授权分两种范围，对话框列出 PDB 并按服务名打开。
async fn root(f: &Fixture, admin: &str, tab: &Tab, server: &Server, password: &str) {
    let name = first(
        f,
        tab,
        "SELECT SYS_CONTEXT('USERENV', 'CDB_NAME') FROM dual",
    )
    .await;
    let Some(cdb) = name[0].as_str() else { return };
    let here = f.pool.containers(admin).await.unwrap();
    assert!(here.len() == 1 && here[0].current, "{here:?}");

    let mut c = server.conn("system", password);
    c.name = "root".into();
    c.oracle.service = cdb.into();
    let id = f.save(c);
    let t = tab_on(f, &id, "").await;
    let user = "C##RD_U";
    let drop = "BEGIN EXECUTE IMMEDIATE 'DROP USER C##RD_U CASCADE'; \
                EXCEPTION WHEN OTHERS THEN IF SQLCODE != -1918 THEN RAISE; END IF; END;";
    ok(f, &t, drop).await;

    let info = user::info(&f.pool, &id).await.unwrap();
    assert!(info.scopes);
    let all = UserDef {
        name: user.into(),
        scope: "all".into(),
        password: PASSWORD.into(),
        default_tablespace: "USERS".into(),
        temp_tablespace: "TEMP".into(),
        profile: "DEFAULT".into(),
        global: strs(&["CREATE SESSION"]),
        roles: vec![role("SELECT_CATALOG_ROLE", false, true)],
        ..UserDef::default()
    };
    let all = save(f, &id, None, &all).await;
    let local = user::load(&f.pool, &id, "current", user, "").await.unwrap();
    assert!(
        local.global.is_empty() && local.scope == "current",
        "{local:?}"
    );
    assert_eq!(local.inherited.global, ["CREATE SESSION"]);
    assert_eq!(
        local.inherited.roles,
        [role("SELECT_CATALOG_ROLE", false, true)]
    );
    let mut changed = local.clone();
    changed.global = strs(&["CREATE TABLE"]);
    changed.roles = vec![role("RESOURCE", false, false)];
    changed.locked = true;
    let changed = save(f, &id, Some(&local), &changed).await;
    let after = user::load(&f.pool, &id, "all", user, "").await.unwrap();
    assert!(after.locked && after.global == all.global, "{after:?}");
    assert_eq!(after.roles, all.roles);
    assert_eq!(after.inherited.global, ["CREATE TABLE"]);

    // 在 PDB 里能看到公用用户，根容器授予的不能改。
    let pdb = user::load(&f.pool, admin, "", user, "").await.unwrap();
    assert!(pdb.global.is_empty() && pdb.scope.is_empty(), "{pdb:?}");
    assert_eq!(pdb.inherited.global, ["CREATE SESSION"]);

    let script = user::script(&f.pool, &id, "", user, "").await.unwrap();
    ok(f, &t, drop).await;
    let sql = script.join(";\n").replace("<password>", "New_1234");
    ok(f, &t, &sql).await;
    let back = user::load(&f.pool, &id, "current", user, "").await.unwrap();
    same(&back, &changed);
    ok(f, &t, drop).await;
    f.pool.tab_close(&t.id);

    let list = f.pool.containers(&id).await.unwrap();
    let p = list.iter().find(|p| p.name == here[0].name).unwrap();
    assert!(!p.current && p.open_mode == "READ WRITE", "{list:?}");
    // 已经有配置相同的连接时直接用它；生产环境的标记不同，算另一个连接。
    let found = f.conns.for_service(&id, &p.services[0], &p.name).unwrap();
    assert_eq!(found.conn.id, admin);
    let mut c = f.conns.get(&id).unwrap().conn;
    c.id = String::new();
    c.name = "prod".into();
    c.production = true;
    c.password = password.into();
    let prod = f.save(c);
    let view = f.conns.for_service(&prod, &p.services[0], &p.name).unwrap();
    assert_eq!(view.conn.name, format!("prod · {}", p.name));
    assert!(view.conn.production);
    let again = f.conns.for_service(&prod, &p.services[0], &p.name).unwrap();
    assert_eq!(again.conn.id, view.conn.id);
    let opened = tab_on(f, &view.conn.id, "").await;
    assert_eq!(
        first(
            f,
            &opened,
            "SELECT SYS_CONTEXT('USERENV', 'CON_NAME') FROM dual"
        )
        .await,
        json!([p.name])
    );
    f.pool.tab_close(&opened.id);
    f.pool.close(&view.conn.id);
    f.pool.close(&id);
}

async fn cleanup(f: &Fixture, tab: &Tab) {
    for (sql, code) in [
        ("DROP USER RD_U CASCADE", 1918),
        ("DROP ROLE RD_R", 1919),
        ("DROP TABLE u_t PURGE", 942),
        ("DROP SEQUENCE u_s", 2289),
        ("DROP TYPE u_ty", 4043),
        ("DROP FUNCTION u_f", 4043),
        ("DROP PROCEDURE u_p", 4043),
        ("DROP PACKAGE u_pkg", 4043),
    ] {
        let sql = format!(
            "BEGIN EXECUTE IMMEDIATE '{sql}'; \
             EXCEPTION WHEN OTHERS THEN IF SQLCODE != -{code} THEN RAISE; END IF; END;"
        );
        ok(f, tab, &sql).await;
    }
}
