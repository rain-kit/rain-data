use rain_data::core::sql::job::{JobArg, JobDef, JobDetail, JobOp, JobRun};
use rain_data::service::job::{self, JobReq};

use super::oracle::{A, Server, USER_PASSWORD, first, ok, tab_on};
use super::*;

fn req(old: Option<&JobDef>, new: &JobDef) -> JobReq {
    JobReq {
        original: old.cloned(),
        job: new.clone(),
    }
}

fn arg(position: u32, name: &str, value: &str) -> JobArg {
    JobArg {
        position,
        name: name.into(),
        value: value.into(),
        opaque: false,
    }
}

async fn save(f: &Fixture, id: &str, old: Option<&JobDef>, new: &JobDef) -> JobDef {
    let r = req(old, new);
    if let Err(e) = job::save(&f.pool, id, &r).await {
        panic!("{e:?}\n{}", job::statement(&r).unwrap().sql);
    }
    let got = load(f, id, &new.name).await.def;
    assert_eq!(got, *new, "{}", job::statement(&r).unwrap().sql);
    got
}

async fn load(f: &Fixture, id: &str, name: &str) -> JobDetail {
    job::load(&f.pool, id, A, name).await.unwrap()
}

async fn op(f: &Fixture, id: &str, name: &str, o: JobOp) {
    job::run_op(&f.pool, id, A, name, o)
        .await
        .unwrap_or_else(|e| panic!("{o:?} {e:?}"));
}

/// 等到最近一条运行记录符合条件。
async fn wait(f: &Fixture, id: &str, name: &str, ok: impl Fn(&JobRun) -> bool) -> JobRun {
    let mut last = Vec::new();
    for _ in 0..60 {
        last = job::runs(&f.pool, id, A, name).await.unwrap();
        if let Some(r) = last.first().filter(|r| ok(r)) {
            return r.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!("{last:?}");
}

/// 作业的新建、修改、执行、启停、停止和删除。
pub async fn run(f: &Fixture, id: &str, server: &Server) {
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, "CREATE TABLE job_log (v VARCHAR2(100))").await;
    ok(
        f,
        &tab,
        "CREATE PROCEDURE job_p (a VARCHAR2, b VARCHAR2 DEFAULT 'def') IS \
         BEGIN INSERT INTO job_log VALUES (a || '-' || b); COMMIT; END;",
    )
    .await;
    ok(
        f,
        &tab,
        "BEGIN
           DBMS_SCHEDULER.CREATE_PROGRAM('job_prog', 'STORED_PROCEDURE', 'RD_A.JOB_P', 2, FALSE);
           DBMS_SCHEDULER.DEFINE_PROGRAM_ARGUMENT('job_prog', 1, 'a', 'VARCHAR2');
           DBMS_SCHEDULER.DEFINE_PROGRAM_ARGUMENT('job_prog', 2, 'b', 'VARCHAR2', 'prog');
           DBMS_SCHEDULER.ENABLE('job_prog');
           DBMS_SCHEDULER.CREATE_SCHEDULE('job_sch', NULL, 'FREQ=YEARLY');
         END;",
    )
    .await;

    let info = job::info(&f.pool, id).await.unwrap();
    assert_eq!(info.user, A);
    assert!(
        info.programs.iter().any(|p| p == "RD_A.JOB_PROG"),
        "{info:?}"
    );
    assert!(
        info.schedules.iter().any(|p| p == "RD_A.JOB_SCH"),
        "{info:?}"
    );
    assert!(info.classes.iter().any(|p| p == "SYS.DEFAULT_JOB_CLASS"));

    // PL/SQL 块，内容有引号和多行。名称区分大小写。
    let name = "job \u{4e2d}'1";
    let j = JobDef {
        owner: A.into(),
        name: name.into(),
        enabled: true,
        comments: "it's".into(),
        job_type: "PLSQL_BLOCK".into(),
        action: "BEGIN\n  INSERT INTO job_log VALUES ('it''s 中');\n  COMMIT;\nEND;".into(),
        start: "2035-01-02 03:04:05 +08:00".into(),
        repeat: "FREQ=DAILY;BYHOUR=3".into(),
        end: "2036-01-01 00:00:00 +08:00".into(),
        job_class: "SYS.DEFAULT_JOB_CLASS".into(),
        restartable: true,
        priority: 2,
        max_runs: 10,
        max_failures: 3,
        max_duration: 90061,
        logging: "FULL".into(),
        ..JobDef::default()
    };
    let j = save(f, id, None, &j).await;
    let d = load(f, id, name).await;
    assert_eq!(d.status.state, "SCHEDULED", "{d:?}");
    assert!(d.status.next_run.starts_with("2035-01-02"), "{d:?}");
    let same = job::statement(&req(Some(&j), &j)).unwrap();
    assert!(!same.edited && same.sql.contains("CREATE_JOB"));

    op(f, id, name, JobOp::Run).await;
    let r = wait(f, id, name, |r| r.status == "SUCCEEDED").await;
    assert!(
        r.error == 0 && !r.start.is_empty() && !r.duration.is_empty(),
        "{r:?}"
    );
    assert_eq!(
        first(f, &tab, "SELECT v FROM job_log").await,
        json!(["it's 中"])
    );
    let listed = job::list(&f.pool, id).await.unwrap();
    let item = listed.iter().find(|x| x.name == name).unwrap();
    assert!(
        item.enabled && !item.system && !item.next_run.is_empty(),
        "{item:?}"
    );
    assert!(listed.iter().any(|x| x.system));

    // 停用、启用，清掉各项设置。
    op(f, id, name, JobOp::Disable).await;
    assert!(!load(f, id, name).await.def.enabled);
    op(f, id, name, JobOp::Enable).await;
    let plain = JobDef {
        comments: String::new(),
        action: "BEGIN raise_application_error(-20001, 'boom'); END;".into(),
        start: String::new(),
        repeat: String::new(),
        end: String::new(),
        restartable: false,
        priority: 3,
        max_runs: 0,
        max_failures: 0,
        max_duration: 0,
        logging: "RUNS".into(),
        enabled: false,
        ..j.clone()
    };
    let j = save(f, id, Some(&j), &plain).await;
    op(f, id, name, JobOp::Run).await;
    let r = wait(f, id, name, |r| r.status == "FAILED").await;
    assert!(r.error == 20001 && r.info.contains("boom"), "{r:?}");

    // 换成存储过程、程序和命名的计划，再换回来。
    let proc = JobDef {
        job_type: "STORED_PROCEDURE".into(),
        action: "RD_A.JOB_P".into(),
        args: vec![arg(1, "", "x'y"), arg(2, "", "z")],
        ..j.clone()
    };
    let j = save(f, id, Some(&j), &proc).await;
    let one = JobDef {
        args: vec![arg(1, "", "x'y"), arg(2, "", "w")],
        ..j.clone()
    };
    let j = save(f, id, Some(&j), &one).await;
    ok(f, &tab, "DELETE FROM job_log; COMMIT").await;
    op(f, id, name, JobOp::Run).await;
    wait(f, id, name, |r| r.status == "SUCCEEDED").await;
    assert_eq!(
        first(f, &tab, "SELECT v FROM job_log").await,
        json!(["x'y-w"])
    );

    let program = JobDef {
        job_type: String::new(),
        action: String::new(),
        program: "RD_A.JOB_PROG".into(),
        schedule: "RD_A.JOB_SCH".into(),
        args: vec![arg(1, "A", "p"), arg(2, "B", "")],
        enabled: true,
        ..j.clone()
    };
    let sql = job::statement(&req(Some(&j), &program)).unwrap().sql;
    if let Err(e) = job::save(&f.pool, id, &req(Some(&j), &program)).await {
        panic!("{e:?}\n{sql}");
    }
    let j = load(f, id, name).await.def;
    assert_eq!(
        (&j.program, &j.schedule),
        (&program.program, &program.schedule),
        "{j:?}"
    );
    assert!(
        j.enabled && j.job_type.is_empty() && j.args.len() == 2,
        "{j:?}"
    );
    assert_eq!(j.args[0].value, "p");
    ok(f, &tab, "DELETE FROM job_log; COMMIT").await;
    op(f, id, name, JobOp::Run).await;
    wait(f, id, name, |r| r.status == "SUCCEEDED").await;
    assert_eq!(
        first(f, &tab, "SELECT v FROM job_log").await,
        json!(["p-prog"])
    );

    // 换回 PL/SQL 块和自己的时间，运行中时停止。
    let slow = JobDef {
        job_type: "PLSQL_BLOCK".into(),
        action: "BEGIN DBMS_SESSION.SLEEP(120); END;".into(),
        program: String::new(),
        schedule: String::new(),
        args: Vec::new(),
        repeat: "FREQ=YEARLY".into(),
        start: "2035-01-02 03:04:05 UTC".into(),
        ..j.clone()
    };
    save(f, id, Some(&j), &slow).await;
    op(f, id, name, JobOp::Run).await;
    wait(f, id, name, |r| r.status == "RUNNING").await;
    op(f, id, name, JobOp::Stop).await;
    wait(f, id, name, |r| r.status == "STOPPED").await;
    op(f, id, name, JobOp::Run).await;
    wait(f, id, name, |r| r.status == "RUNNING").await;
    op(f, id, name, JobOp::ForceStop).await;

    // 只读连接能看，不能改。
    let mut c = server.conn(A, USER_PASSWORD);
    c.read_only = true;
    let ro = f.save(c);
    f.pool.open(&ro, None).await.unwrap();
    assert!(!job::runs(&f.pool, &ro, A, name).await.unwrap().is_empty());
    let denied = [
        job::save(&f.pool, &ro, &req(None, &slow)).await.err(),
        job::run_op(&f.pool, &ro, A, name, JobOp::Run).await.err(),
        job::run_op(&f.pool, &ro, A, name, JobOp::Drop).await.err(),
    ];
    for e in denied {
        assert_eq!(e.unwrap().msg.i18n, "err.readOnly");
    }
    f.pool.close(&ro);

    op(f, id, name, JobOp::Drop).await;
    let e = job::load(&f.pool, id, A, name).await.unwrap_err();
    assert_eq!(e.code, 600010);

    // 后面的设置出错时，不留下没建完的作业。
    let bad = JobDef {
        name: "BAD".into(),
        credential: "RD_A.NOSUCH".into(),
        ..slow
    };
    assert!(job::save(&f.pool, id, &req(None, &bad)).await.is_err());
    assert!(job::load(&f.pool, id, A, "BAD").await.is_err());

    ok(
        f,
        &tab,
        "BEGIN DBMS_SCHEDULER.DROP_PROGRAM('job_prog'); DBMS_SCHEDULER.DROP_SCHEDULE('job_sch'); END;",
    )
    .await;
    ok(f, &tab, "DROP PROCEDURE job_p; DROP TABLE job_log PURGE").await;
    f.pool.tab_close(&tab.id);
}
