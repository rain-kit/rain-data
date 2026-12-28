//! 达梦的会话列表、参数和状态，以及用户、角色和权限。

use rain_data::core::schema::Quota;

use super::dameng::{A, PASSWORD, Server, first, ok};
use super::oracle::tab_on;
use super::oracle_users::{column, drop_req, grant, req, role, same, save, strs};
use super::*;

const USER: &str = "RD_U";
const ROLE: &str = "RD_R";

/// admin 是 SYSDBA 的连接。
pub async fn run(f: &Fixture, admin: &str, server: &Server) {
    monitor(f, admin).await;
    users(f, admin, server).await;
    limited(f, server).await;
    auditor(f, server).await;
}

/// 标签所在会话的 SESS_ID。
async fn session_id(f: &Fixture, tab: &Tab) -> String {
    let v = first(f, tab, "SELECT SESSID").await;
    v[0].as_str().unwrap().to_string()
}

async fn monitor(f: &Fixture, id: &str) {
    for status in [false, true] {
        let list = f.pool.variables(id, status, false).await.unwrap();
        assert!(list.len() > 100, "{}", list.len());
        if !status {
            let v = list.iter().find(|v| v.name == "MAX_SESSIONS").unwrap();
            assert!(v.value.parse::<u64>().is_ok(), "{v:?}");
            assert!(!v.description.is_empty(), "{v:?}");
        }
    }

    let owner = tab_on(f, id, A).await;
    let waiter = tab_on(f, id, A).await;
    ok(f, &owner, "CREATE TABLE mon_t (id INT)").await;
    ok(f, &owner, "INSERT INTO mon_t VALUES (1)").await;
    ok(f, &owner, "SET TRANSACTION READ WRITE").await;
    ok(f, &owner, "UPDATE mon_t SET id = 2").await;
    let owner_id = session_id(f, &owner).await;
    let waiter_id = session_id(f, &waiter).await;

    let blocked = async {
        for _ in 0..60 {
            let g = f.pool.processes(id).await.unwrap();
            let col = |n: &str| g.columns.iter().position(|c| c == n).unwrap();
            let row = g
                .rows
                .iter()
                .find(|r| r[0].as_deref() == Some(&waiter_id))
                .unwrap();
            if let Some(by) = &row[col("BLOCKED_BY")] {
                assert_eq!(*by, owner_id);
                assert_eq!(row[col("USER_NAME")].as_deref(), Some("SYSDBA"));
                assert_eq!(row[col("CURR_SCH")].as_deref(), Some(A));
                let sql = row[col("SQL_TEXT")].as_deref().unwrap();
                assert!(sql.starts_with("UPDATE MON_T"), "{sql}");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        panic!("没有看到被阻塞的会话");
    };
    let (ev, ()) = tokio::join!(f.run(&waiter.id, "UPDATE MON_T SET ID = 3", 10), async {
        blocked.await;
        f.pool.kill(id, &waiter_id, true).await.unwrap();
    });
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    // 只中断了语句，会话还能用。
    assert_eq!(session_id(f, &waiter).await, waiter_id);

    f.pool.kill(id, &owner_id, false).await.unwrap();
    ok(f, &waiter, "UPDATE mon_t SET id = 4").await;
    let g = f.pool.processes(id).await.unwrap();
    assert!(
        !g.rows.iter().any(|r| r[0].as_deref() == Some(&owner_id)),
        "{g:?}"
    );
    ok(f, &waiter, "DROP TABLE mon_t").await;
    f.pool.tab_close(&owner.id);
    f.pool.tab_close(&waiter.id);
}

async fn cleanup(f: &Fixture, tab: &Tab) {
    for sql in [
        "DROP USER IF EXISTS RD_U CASCADE",
        "DROP ROLE IF EXISTS RD_R",
        "DROP PROFILE IF EXISTS RD_P",
        "DROP DIRECTORY IF EXISTS RD_D",
        "DROP TABLE IF EXISTS u_t",
        "DROP SEQUENCE IF EXISTS u_s",
        "DROP TYPE IF EXISTS u_ty",
        "DROP FUNCTION IF EXISTS u_f",
        "DROP PROCEDURE IF EXISTS u_p",
        "DROP PACKAGE IF EXISTS u_pkg",
    ] {
        ok(f, tab, sql).await;
    }
}

fn quota(limit: &str) -> Quota {
    Quota {
        tablespace: "MAIN".into(),
        limit: limit.into(),
        used: 0,
    }
}

async fn users(f: &Fixture, admin: &str, server: &Server) {
    let tab = tab_on(f, admin, A).await;
    cleanup(f, &tab).await;
    ok(
        f,
        &tab,
        "CREATE TABLE u_t (id INT PRIMARY KEY, a INT, \"b\" INT);\n\
         INSERT INTO u_t VALUES (1, 2, 3);\n\
         CREATE SEQUENCE u_s;\n\
         CREATE PROFILE RD_P LIMIT FAILED_LOGIN_ATTEMPS 9;\n\
         CREATE DIRECTORY RD_D AS '/tmp'",
    )
    .await;
    for sql in [
        "CREATE TYPE u_ty AS OBJECT (x INT);",
        "CREATE FUNCTION u_f RETURN INT IS BEGIN RETURN 7; END;",
        "CREATE PROCEDURE u_p IS BEGIN NULL; END;",
        "CREATE PACKAGE u_pkg IS PROCEDURE p; END;",
    ] {
        ok(f, &tab, sql).await;
    }

    let info = user::info(&f.pool, admin).await.unwrap();
    assert!(info.fixed_name && info.privilege_options && info.unlimited_quotas);
    assert!(!info.scopes && !info.expire_now && !info.role_password);
    assert_eq!(info.tablespaces, ["MAIN"]);
    assert!(info.profiles.iter().any(|t| t == "RD_P"));
    assert!(info.global.iter().any(|p| p.name == "SELECT ANY TABLE"));

    let r = UserDef {
        name: ROLE.into(),
        role: true,
        global: strs(&["CREATE VIEW"]),
        grants: vec![grant(GrantLevel::Table, "U_T", &["SELECT"], &[])],
        ..UserDef::default()
    };
    let r = save(f, admin, None, &r).await;

    let u = UserDef {
        name: USER.into(),
        password: PASSWORD.into(),
        default_tablespace: "MAIN".into(),
        profile: "RD_P".into(),
        quotas: vec![quota("10M")],
        global: strs(&["CREATE SESSION", "CREATE TABLE"]),
        global_admin: strs(&["CREATE TABLE"]),
        roles: vec![role("PUBLIC", false, false), role(ROLE, true, false)],
        grants: vec![
            grant(GrantLevel::Table, "U_T", &["DELETE", "INSERT"], &["INSERT"]),
            column("A", &["REFERENCES", "UPDATE"]),
            column("b", &["UPDATE"]),
            grant(GrantLevel::Sequence, "U_S", &["SELECT"], &[]),
            grant(GrantLevel::Function, "U_F", &["EXECUTE"], &["EXECUTE"]),
            grant(GrantLevel::Procedure, "U_P", &["EXECUTE"], &[]),
            grant(GrantLevel::Package, "U_PKG", &["EXECUTE"], &[]),
            grant(GrantLevel::Type, "U_TY", &["EXECUTE"], &[]),
            grant(GrantLevel::Directory, "RD_D", &["READ"], &["READ"]),
        ],
        ..UserDef::default()
    };
    let preview = user::statements(&f.pool, admin, &req(None, &u))
        .await
        .unwrap();
    assert!(
        preview[0].contains("IDENTIFIED BY \"******\""),
        "{preview:?}"
    );
    assert!(!preview.iter().any(|s| s.contains(PASSWORD)), "{preview:?}");
    let loaded = save(f, admin, None, &u).await;
    assert!(
        user::statements(&f.pool, admin, &req(Some(&loaded), &loaded))
            .await
            .unwrap()
            .is_empty()
    );
    let listed = user::list(&f.pool, admin).await.unwrap();
    let find = |n: &str| listed.iter().find(|x| x.name == n).unwrap();
    assert!(!find(USER).role && !find(USER).system && find(ROLE).role && !find(ROLE).system);
    assert!(find("SYSDBA").system && find("SYSDBA").current && find("PUBLIC").system);
    // 不能管理的另几类账户不列出。
    assert!(!listed.iter().any(|x| x.name == "SYSAUDITOR"), "{listed:?}");

    // 用新用户登录，权限都生效。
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
    ok(f, &t, "UPDATE rd_a.u_t SET a = 5, \"b\" = 6").await;
    let ev = f.run(&t.id, "UPDATE RD_A.U_T SET ID = 5", 10).await;
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    ok(f, &t, "CREATE TABLE mine (id INT)").await;
    f.pool.tab_close(&t.id);
    f.pool.close(&login);
    ok(f, &tab, "CREATE SCHEMA RD_U2 AUTHORIZATION RD_U").await;
    ok(f, &tab, "CREATE TABLE RD_U2.extra (id INT)").await;

    // 导出后删掉重建，除了密码都一样；界面上没有的限制也带上。
    ok(
        f,
        &tab,
        "ALTER USER RD_U ALLOW_IP \"127.0.0.1\", \"*.*.*.*\"",
    )
    .await;
    let script = user::script(&f.pool, admin, "", USER, "").await.unwrap();
    assert!(script[0].contains("\"<password>\""), "{script:?}");
    assert!(script.iter().any(|s| s.contains("ALLOW_IP")), "{script:?}");

    // 删除时先列出拥有的对象，不带 CASCADE 被拒绝。
    let plan = user::drop_plan(&f.pool, admin, &drop_req(&loaded, false))
        .await
        .unwrap();
    assert_eq!(
        plan.owned,
        ["SCHEMA RD_U2", "TABLE MINE", "TABLE RD_U2.EXTRA"]
    );
    assert!(
        user::drop(&f.pool, admin, &drop_req(&loaded, false))
            .await
            .is_err()
    );
    drop_when_idle(f, admin, &loaded).await;
    let gone = user::load(&f.pool, admin, "", USER, "").await.unwrap_err();
    assert_eq!(gone.code, 600009);
    let again = script.join(";\n").replace("<password>", "New_12345");
    super::oracle::ok(f, &tab, &again).await;
    let loaded = user::load(&f.pool, admin, "", USER, "").await.unwrap();
    same(&loaded, &u);

    // 修改：少一列、取消转授、去掉配额和概要文件、锁定。
    let mut changed = loaded.clone();
    changed.password = "Other_12\"34".into();
    changed.locked = true;
    changed.quotas = Vec::new();
    changed.profile = String::new();
    changed.global = strs(&["CREATE SESSION", "CREATE TABLE", "SELECT ANY TABLE"]);
    changed.global_admin = strs(&["CREATE SESSION"]);
    changed.roles = vec![role(ROLE, false, false), role("RESOURCE", false, false)];
    changed.grants = vec![
        grant(GrantLevel::Table, "U_T", &["INSERT", "SELECT"], &["SELECT"]),
        column("A", &["INSERT", "UPDATE"]),
        grant(GrantLevel::Function, "U_F", &["EXECUTE"], &[]),
        grant(
            GrantLevel::Directory,
            "RD_D",
            &["READ", "WRITE"],
            &["WRITE"],
        ),
    ];
    let now = save(f, admin, Some(&loaded), &changed).await;
    let mut fewer = now.clone();
    fewer.grants.retain(|g| g.level != GrantLevel::Column);
    fewer.locked = false;
    fewer.quotas = vec![quota("0")];
    fewer.global.clear();
    fewer.global_admin.clear();
    save(f, admin, Some(&now), &fewer).await;
    let login = f.save(server.conn(USER, "Other_12\"34"));
    assert!(f.pool.open(&login, None).await.is_err(), "没有登录权限");
    drop_when_idle(f, admin, &fewer).await;

    // 自动带有的权限不选时，建好后没有。
    let bare = UserDef {
        name: USER.into(),
        password: PASSWORD.into(),
        default_tablespace: "MAIN".into(),
        ..UserDef::default()
    };
    save(f, admin, None, &bare).await;
    drop_when_idle(f, admin, &bare).await;

    // PUBLIC 和数据库自带的角色可以授予，导出时没有 CREATE。
    let public = user::load(&f.pool, admin, "", "PUBLIC", "").await.unwrap();
    let mut more = public.clone();
    more.grants
        .push(grant(GrantLevel::Table, "U_T", &["SELECT"], &[]));
    let more = save(f, admin, Some(&public), &more).await;
    save(f, admin, Some(&more), &public).await;
    let script = user::script(&f.pool, admin, "", "PUBLIC", "")
        .await
        .unwrap();
    assert!(!script.iter().any(|s| s.starts_with("CREATE")));

    // 只读连接只能查看。
    let mut c = server.conn("SYSDBA", &super::dameng::admin_password());
    c.read_only = true;
    let ro = f.save(c);
    f.pool.open(&ro, None).await.unwrap();
    assert!(!user::list(&f.pool, &ro).await.unwrap().is_empty());
    assert!(!f.pool.processes(&ro).await.unwrap().rows.is_empty());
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
    cleanup(f, &tab).await;
    f.pool.tab_close(&tab.id);
}

/// 刚断开的会话还要一会儿才消失，这之前不能删除用户。
async fn drop_when_idle(f: &Fixture, admin: &str, u: &UserDef) {
    for i in 0.. {
        match user::drop(&f.pool, admin, &drop_req(u, true)).await {
            Ok(()) => return,
            Err(e) => assert!(i < 20, "{e:?}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// 看不到系统表和动态视图的用户，说明缺哪个权限。
async fn limited(f: &Fixture, server: &Server) {
    let id = f.save(server.conn("RD_LIMITED", PASSWORD));
    f.pool.open(&id, None).await.unwrap();
    let missing = [
        f.pool.processes(&id).await.err(),
        f.pool.variables(&id, false, false).await.err(),
        f.pool.variables(&id, true, false).await.err(),
        f.pool.kill(&id, "1", false).await.err(),
        user::list(&f.pool, &id).await.err(),
        user::info(&f.pool, &id).await.err(),
    ];
    for (i, e) in missing.into_iter().enumerate() {
        let e = e.unwrap();
        assert_eq!(e.msg.i18n, "err.privilegeRequired", "{i}: {e}");
    }
    f.pool.close(&id);
}

/// 审计员只能管理审计员这一类的账户。默认密码不能登录时跳过。
async fn auditor(f: &Fixture, server: &Server) {
    let id = f.save(server.conn("SYSAUDITOR", "SYSAUDITOR"));
    if f.pool.open(&id, None).await.is_err() {
        eprintln!("SYSAUDITOR 不能登录，跳过");
        return;
    }
    let info = user::info(&f.pool, &id).await.unwrap();
    assert!(info.levels.is_empty() && info.tablespaces.is_empty());
    let names: Vec<&str> = info.global.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["AUDIT DATABASE", "CREATE SESSION"]);
    let listed = user::list(&f.pool, &id).await.unwrap();
    assert!(
        listed.iter().any(|u| u.name == "SYSAUDITOR" && u.current),
        "{listed:?}"
    );
    assert!(!listed.iter().any(|u| u.name == "SYSDBA"), "{listed:?}");

    let name = "RD_AU";
    if user::load(&f.pool, &id, "", name, "").await.is_ok() {
        drop_when_idle(
            f,
            &id,
            &UserDef {
                name: name.into(),
                ..UserDef::default()
            },
        )
        .await;
    }
    let u = UserDef {
        name: name.into(),
        password: PASSWORD.into(),
        global: strs(&["AUDIT DATABASE", "CREATE SESSION"]),
        global_admin: strs(&["AUDIT DATABASE"]),
        roles: vec![
            role("DB_AUDIT_PUBLIC", false, false),
            role("DB_AUDIT_VTI", false, false),
        ],
        ..UserDef::default()
    };
    let loaded = save(f, &id, None, &u).await;
    let mut changed = loaded.clone();
    changed.locked = true;
    changed.global = strs(&["CREATE SESSION"]);
    changed.global_admin.clear();
    changed.roles.pop();
    let now = save(f, &id, Some(&loaded), &changed).await;
    let script = user::script(&f.pool, &id, "", name, "").await.unwrap();
    drop_when_idle(f, &id, &now).await;
    let tab = tab_on(f, &id, "").await;
    let sql = script.join(";\n").replace("<password>", "New_12345");
    super::oracle::ok(f, &tab, &sql).await;
    same(
        &user::load(&f.pool, &id, "", name, "").await.unwrap(),
        &changed,
    );
    f.pool.tab_close(&tab.id);
    drop_when_idle(f, &id, &now).await;
    f.pool.close(&id);
}
