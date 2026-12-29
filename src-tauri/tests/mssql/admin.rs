//! SQL Server 的加密连接、进程、配置、登录名和权限、代理作业。

use rain_data::core::schema::{Grant, RoleGrant};
use rain_data::core::sql::job::{AgentDef, AgentSchedule, AgentStep, JobDef, JobOp, JobRun};
use rain_data::service::job::{self, JobReq};
use serde_json::json;

use super::mssql::{A, DBO, PASSWORD, Server, admin_password};
use super::oracle::{first, ok, tab_on};
use super::oracle_users::strs;
use super::*;

const LOGIN: &str = "rd_login";
const ROLE: &str = "rd_role";
const JOB: &str = "rd_job 中'1";

pub async fn run(f: &Fixture, id: &str, server: &Server) {
    monitor(f, id).await;
    users(f, id, server).await;
    jobs(f, id, server).await;
}

/// 各种加密方式和 SSH 隧道。证书由容器自己的 CA 签给 localhost 和 mssql。
pub async fn encrypted(c: &Containers) {
    let f = Fixture::new();
    std::fs::create_dir_all(&f.dir).unwrap();
    let ca = f.dir.join("mssql-ca.crt").display().to_string();
    let out = c
        .compose(&["cp", "mssql:/certs/ca.crt", &ca])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ssh = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    let direct = Server::new(&format!("localhost:{}", c.port("mssql", "1433")));
    // (校验方式, CA 证书, 严格加密, 经隧道, 能不能连上)
    for (mode, with_ca, strict, tunnel, good) in [
        (SslMode::Disable, false, false, false, true),
        (SslMode::Prefer, false, false, false, true),
        (SslMode::Require, false, false, false, true),
        (SslMode::VerifyCa, true, false, false, true),
        (SslMode::VerifyFull, true, false, false, true),
        (SslMode::VerifyFull, false, false, false, false),
        (SslMode::VerifyFull, true, true, false, true),
        (SslMode::Require, false, true, false, false),
        (SslMode::Require, false, false, true, true),
        (SslMode::VerifyFull, true, false, true, true),
    ] {
        let mut conn = direct.conn("sa", PASSWORD);
        conn.ssl.mode = mode;
        conn.mssql.strict = strict;
        if with_ca {
            conn.ssl.ca_file = ca.clone();
        }
        if tunnel {
            conn.host = "mssql".into();
            conn.port = 1433;
            conn.ssh_id = ssh.clone();
        }
        let label = format!("{mode:?} ca={with_ca} strict={strict} tunnel={tunnel}");
        let id = f.save(conn);
        let r = f.pool.open(&id, None).await;
        // SQL Server 2022 的 Linux / Docker 镜像即使配了证书也不接受 TDS 8.0。
        // 证书本身有问题时也是这个错误，由前面同样校验证书、不用严格加密的一项检查。
        let refused = |e: &rain_data::error::ApiError| e.msg.i18n == "err.mssql.tls";
        if strict && good && r.as_ref().is_err_and(refused) {
            eprintln!("跳过 {label}：当前服务器不接受严格加密（TDS 8.0）");
            f.pool.close(&id);
            continue;
        }
        assert_eq!(r.is_ok(), good, "{label}: {:?}", r.err());
        if good {
            let tab = tab_on(&f, &id, "master").await;
            let long = "加密x".repeat(20_000);
            assert_eq!(
                query_one(&f, &tab, &format!("SELECT N'{long}'"), 0).await,
                long,
                "{label}"
            );
            let on = first(
                &f,
                &tab,
                "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID",
            )
            .await;
            assert_eq!(on[0] == "TRUE", mode != SslMode::Disable, "{label}: {on}");
        }
        f.pool.close(&id);
    }
}

async fn monitor(f: &Fixture, id: &str) {
    for status in [false, true] {
        let list = f.pool.variables(id, status, false).await.unwrap();
        assert!(!list.is_empty());
        if !status {
            assert!(
                list.iter()
                    .any(|v| v.name.contains("max server memory") && !v.value.is_empty()),
                "{list:?}"
            );
        }
    }
    let owner = tab_on(f, id, A).await;
    let waiter = tab_on(f, id, A).await;
    ok(
        f,
        &owner,
        "CREATE TABLE mon_t (id INT); INSERT INTO mon_t VALUES (1)",
    )
    .await;
    f.run_with(&owner.id, "UPDATE mon_t SET id = 2", true, 10)
        .await;
    let spid = |v: Value| v[0].as_str().unwrap().to_string();
    let owner_id = spid(first(f, &owner, "SELECT @@SPID").await);
    let waiter_id = spid(first(f, &waiter, "SELECT @@SPID").await);
    let blocked = async {
        for _ in 0..60 {
            let g = f.pool.processes(id).await.unwrap();
            let row = g
                .rows
                .iter()
                .find(|r| r[0].as_deref() == Some(&waiter_id))
                .unwrap();
            if row.iter().skip(1).any(|c| c.as_deref() == Some(&owner_id)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("没有看到被阻塞的会话");
    };
    let (ev, ()) = tokio::join!(f.run(&waiter.id, "UPDATE mon_t SET id = 3", 10), async {
        blocked.await;
        f.pool.kill(id, &owner_id, false).await.unwrap();
    });
    // 占着锁的会话结束后，等待的语句继续执行。
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    ok(f, &waiter, "DROP TABLE mon_t").await;
    f.pool.tab_close(&owner.id);
    f.pool.tab_close(&waiter.id);
}

fn grant(
    level: GrantLevel,
    name: &str,
    privileges: &[&str],
    grantable: &[&str],
    denied: &[&str],
) -> Grant {
    Grant {
        level,
        database: A.into(),
        schema: if level == GrantLevel::Database {
            ""
        } else {
            DBO
        }
        .into(),
        name: name.into(),
        privileges: strs(privileges),
        grantable: strs(grantable),
        denied: strs(denied),
        ..Grant::default()
    }
}

fn role(name: &str, host: &str) -> RoleGrant {
    RoleGrant {
        name: name.into(),
        host: host.into(),
        ..RoleGrant::default()
    }
}

fn req(old: Option<&UserDef>, new: &UserDef) -> UserReq {
    UserReq {
        database: A.into(),
        original: old.cloned(),
        user: new.clone(),
    }
}

/// 保存后重新读取，能编辑的内容都一样。
async fn save(f: &Fixture, id: &str, old: Option<&UserDef>, new: &UserDef) -> UserDef {
    let r = req(old, new);
    if let Err(e) = user::save(&f.pool, id, &r).await {
        let sql = user::statements(&f.pool, id, &r).await;
        panic!("{e}\n{sql:#?}");
    }
    let got = user::load(&f.pool, id, A, &new.name, &new.host)
        .await
        .unwrap();
    let clean = |u: &UserDef| {
        let mut g = u.grants.clone();
        g.retain(|g| !(g.privileges.is_empty() && g.denied.is_empty()));
        // 建用户时自动带有连接权限。
        for x in &mut g {
            x.privileges.retain(|p| p != "CONNECT");
        }
        g.retain(|g| !(g.privileges.is_empty() && g.denied.is_empty()));
        g.sort_by(|a, b| (a.level, &a.name, &a.column).cmp(&(b.level, &b.name, &b.column)));
        let mut roles: Vec<String> = u
            .roles
            .iter()
            .map(|r| format!("{}@{}", r.name, r.host))
            .collect();
        roles.sort();
        let global: Vec<String> = u
            .global
            .iter()
            .filter(|p| *p != "CONNECT SQL")
            .cloned()
            .collect();
        (g, roles, global, u.global_denied.clone(), u.locked)
    };
    assert_eq!(clean(&got), clean(new));
    got
}

async fn drop_user(f: &Fixture, id: &str, u: &UserDef) {
    let r = DropReq {
        user: u.clone(),
        release: true,
        reassign: String::new(),
        cascade: false,
    };
    user::drop(&f.pool, id, &r).await.unwrap();
}

async fn users(f: &Fixture, id: &str, server: &Server) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "IF USER_ID('rd_login') IS NOT NULL DROP USER rd_login;\n\
         IF SUSER_ID('rd_login') IS NOT NULL DROP LOGIN rd_login;\n\
         CREATE TABLE u_t (id INT PRIMARY KEY, a INT, b INT); INSERT INTO u_t VALUES (1, 2, 3);\nGO\n\
         CREATE FUNCTION u_f() RETURNS INT AS BEGIN RETURN 7; END;",
    )
    .await;
    let info = user::info(&f.pool, id).await.unwrap();
    assert!(info.deny && info.logins && info.password_policy);

    let r = UserDef {
        name: ROLE.into(),
        host: A.into(),
        role: true,
        grants: vec![grant(GrantLevel::Table, "u_t", &["SELECT"], &[], &[])],
        ..UserDef::default()
    };
    let r = save(f, id, None, &r).await;

    let column = |c: &str, p: &[&str], d: &[&str]| Grant {
        column: c.into(),
        ..grant(GrantLevel::Column, "u_t", p, &[], d)
    };
    let u = UserDef {
        name: LOGIN.into(),
        plugin: "SQL".into(),
        password: PASSWORD.into(),
        database: A.into(),
        db_user: LOGIN.into(),
        default_schema: DBO.into(),
        check_policy: true,
        global: strs(&["VIEW SERVER STATE"]),
        roles: vec![role(ROLE, A)],
        grants: vec![
            grant(
                GrantLevel::Table,
                "u_t",
                &["INSERT"],
                &["INSERT"],
                &["DELETE"],
            ),
            column("a", &["UPDATE"], &[]),
            grant(GrantLevel::Function, "u_f", &["EXECUTE"], &[], &[]),
        ],
        ..UserDef::default()
    };
    let preview = user::statements(&f.pool, id, &req(None, &u)).await.unwrap();
    assert!(!preview.iter().any(|s| s.contains(PASSWORD)), "{preview:?}");
    let loaded = save(f, id, None, &u).await;
    assert!(
        user::statements(&f.pool, id, &req(Some(&loaded), &loaded))
            .await
            .unwrap()
            .is_empty()
    );
    let listed = user::list(&f.pool, id).await.unwrap();
    assert!(listed.iter().any(|x| x.name == LOGIN && x.host.is_empty()));
    assert!(
        listed
            .iter()
            .any(|x| x.name == ROLE && x.host == A && x.role)
    );
    assert!(listed.iter().any(|x| x.name == "sa" && x.current));

    // 用新登录名连接，授权和拒绝都生效。
    let login = f.save(server.conn(LOGIN, PASSWORD));
    let t = tab_on(f, &login, A).await;
    assert_eq!(
        first(f, &t, "SELECT a, dbo.u_f() FROM u_t").await,
        json!(["2", "7"])
    );
    ok(f, &t, "UPDATE u_t SET a = 5").await;
    for sql in ["UPDATE u_t SET b = 5", "DELETE FROM u_t"] {
        let ev = f.run(&t.id, sql, 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{sql}: {ev:?}");
    }
    f.pool.tab_close(&t.id);
    f.pool.close(&login);

    // 修改：换成拒绝、去掉列权限、停用。
    let mut changed = loaded.clone();
    changed.locked = true;
    changed.global.clear();
    changed.global_denied = strs(&["VIEW SERVER STATE"]);
    changed.roles = vec![role("db_datareader", A)];
    changed.grants = vec![grant(
        GrantLevel::Table,
        "u_t",
        &["DELETE"],
        &[],
        &["INSERT"],
    )];
    let now = save(f, id, Some(&loaded), &changed).await;
    let login = f.save(server.conn(LOGIN, PASSWORD));
    assert!(f.pool.open(&login, None).await.is_err(), "登录名已经停用");

    // 导出后删掉重建。
    let script = user::script(&f.pool, id, A, LOGIN, "").await.unwrap();
    drop_user(f, id, &now).await;
    assert_eq!(
        first(f, &tab, "SELECT USER_ID('rd_login')").await,
        json!([null]),
        "数据库里的用户也删掉"
    );
    ok(f, &tab, &format!("{};\nUSE rd_a", script.join(";\n"))).await;
    let again = user::load(&f.pool, id, A, LOGIN, "").await.unwrap();
    assert!(again.locked && again.db_user == LOGIN, "{again:?}");
    drop_user(f, id, &again).await;

    // 只属于数据库的用户。
    let bare = UserDef {
        name: "rd_bare".into(),
        host: A.into(),
        plugin: "WITHOUT LOGIN".into(),
        grants: vec![grant(GrantLevel::Schema, "", &["SELECT"], &[], &[])],
        ..UserDef::default()
    };
    let bare = save(f, id, None, &bare).await;
    drop_user(f, id, &bare).await;
    drop_user(f, id, &r).await;

    let mut c = server.conn("sa", &admin_password());
    c.read_only = true;
    let ro = f.save(c);
    f.pool.open(&ro, None).await.unwrap();
    let e = user::save(&f.pool, &ro, &req(None, &u)).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.readOnly");
    f.pool.close(&ro);
    ok(f, &tab, "DROP TABLE u_t; DROP FUNCTION u_f").await;
    f.pool.tab_close(&tab.id);
}

/// 等到整个作业最近一次的运行记录符合条件。
async fn wait(f: &Fixture, id: &str, ok: impl Fn(&JobRun) -> bool) {
    let mut last = Vec::new();
    for _ in 0..80 {
        last = job::runs(&f.pool, id, "sa", JOB).await.unwrap();
        if last.iter().any(&ok) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{last:?}");
}

async fn jobs(f: &Fixture, id: &str, server: &Server) {
    let info = f.pool.open(id, None).await.unwrap();
    if !info.caps.jobs {
        eprintln!("没有代理，跳过作业测试");
        return;
    }
    let info = job::info(&f.pool, id).await.unwrap();
    assert!(info.agent, "{info:?}");
    if info.stopped {
        eprintln!("代理没有启动，跳过作业测试");
        return;
    }
    let step = |name: &str, command: &str| AgentStep {
        name: name.into(),
        subsystem: "TSQL".into(),
        command: command.into(),
        database: A.into(),
        on_success: 3,
        on_fail: 2,
        ..AgentStep::default()
    };
    let schedule = |name: &str, freq_type: u32, freq_interval: u32| AgentSchedule {
        name: name.into(),
        enabled: true,
        freq_type,
        freq_interval,
        subday_type: 1,
        recurrence: if freq_type >= 8 { 1 } else { 0 },
        relative_interval: if freq_type == 32 { 16 } else { 0 },
        start_date: 20350102,
        end_date: 99991231,
        start_time: 30405,
        end_time: 235959,
        ..AgentSchedule::default()
    };
    let j = JobDef {
        owner: "sa".into(),
        name: JOB.into(),
        enabled: true,
        comments: "it's".into(),
        agent: Some(AgentDef {
            category: "[Uncategorized (Local)]".into(),
            start_step: 1,
            steps: vec![
                step("one", "INSERT INTO job_log VALUES (N'it''s 中')"),
                step("two", "INSERT INTO job_log VALUES (N'two')"),
            ],
            schedules: vec![
                schedule("每天", 4, 1),
                schedule("每周", 8, 0b0010_0010),
                schedule("月末", 32, 9),
            ],
        }),
        ..JobDef::default()
    };
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, "CREATE TABLE job_log (v NVARCHAR(100))").await;
    if job::load(&f.pool, id, "sa", JOB).await.is_ok() {
        job::run_op(&f.pool, id, "sa", JOB, JobOp::Drop)
            .await
            .unwrap();
    }
    let req = |old: Option<&JobDef>, new: &JobDef| JobReq {
        original: old.cloned(),
        job: new.clone(),
    };
    job::save(&f.pool, id, &req(None, &j)).await.unwrap();
    let load = || async { job::load(&f.pool, id, "sa", JOB).await.unwrap() };
    let d = load().await;
    let agent = d.def.agent.clone().unwrap();
    assert_eq!((agent.steps.len(), agent.schedules.len()), (2, 3), "{d:?}");
    assert_eq!(
        agent.steps[0].command,
        "INSERT INTO job_log VALUES (N'it''s 中')"
    );
    assert!(!job::statement(&req(Some(&d.def), &d.def)).unwrap().edited);

    let op = |o: JobOp| job::run_op(&f.pool, id, "sa", JOB, o);
    op(JobOp::Run).await.unwrap();
    wait(f, id, |r| r.step.is_empty() && r.status == "SUCCEEDED").await;
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM job_log").await,
        json!(["2"])
    );

    // 换步骤的顺序、转到指定的步骤、去掉一个计划。
    let mut changed = d.def.clone();
    let a = changed.agent.as_mut().unwrap();
    a.steps.swap(0, 1);
    a.steps[0].on_success = 3;
    a.steps[1].on_success = 1;
    a.steps.push(step("fix", "SELECT 1"));
    a.steps[0].on_fail = 4;
    a.steps[0].on_fail_step = 3;
    a.schedules.remove(1);
    a.schedules[0].start_time = 40000;
    job::save(&f.pool, id, &req(Some(&d.def), &changed))
        .await
        .unwrap();
    let now = load().await.def;
    let agent = now.agent.clone().unwrap();
    let names: Vec<&str> = agent.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["two", "one", "fix"]);
    assert_eq!(
        (agent.steps[0].on_fail, agent.steps[0].on_fail_step),
        (4, 3)
    );
    assert_eq!(agent.schedules.len(), 2, "{agent:?}");

    op(JobOp::Disable).await.unwrap();
    assert!(!load().await.def.enabled);
    op(JobOp::Enable).await.unwrap();

    // 运行中时停止。
    let cur = load().await.def;
    let mut slow = cur.clone();
    let a = slow.agent.as_mut().unwrap();
    a.steps = vec![step("slow", "WAITFOR DELAY '00:02:00'")];
    a.start_step = 1;
    job::save(&f.pool, id, &req(Some(&cur), &slow))
        .await
        .unwrap();
    op(JobOp::Run).await.unwrap();
    wait(f, id, |r| r.status == "RUNNING").await;
    op(JobOp::Stop).await.unwrap();
    wait(f, id, |r| r.status == "STOPPED").await;

    let mut c = server.conn("sa", &admin_password());
    c.read_only = true;
    let ro = f.save(c);
    f.pool.open(&ro, None).await.unwrap();
    let e = job::run_op(&f.pool, &ro, "sa", JOB, JobOp::Run)
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.readOnly");
    f.pool.close(&ro);

    op(JobOp::Drop).await.unwrap();
    let e = job::load(&f.pool, id, "sa", JOB).await.unwrap_err();
    assert_eq!(e.code, 600010);
    ok(f, &tab, "DROP TABLE job_log").await;
    f.pool.tab_close(&tab.id);
}
