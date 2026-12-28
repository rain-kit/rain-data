use super::oracle::{A, first, ok, tab_on};
use super::*;

/// 会话列表、参数和状态；一个会话等另一个会话的锁时，看得出被谁阻塞，可以只中断语句或结束会话。
pub async fn run(f: &Fixture, id: &str) {
    for status in [false, true] {
        let list = f.pool.variables(id, status, false).await.unwrap();
        let name = if status {
            "user commits"
        } else {
            "open_cursors"
        };
        let v = list.iter().find(|v| v.name == name).unwrap();
        assert!(v.value.parse::<u64>().is_ok(), "{v:?}");
        assert_eq!(v.description.is_empty(), status, "{v:?}");
    }

    let owner = tab_on(f, id, A).await;
    let waiter = tab_on(f, id, A).await;
    ok(f, &owner, "CREATE TABLE mon_t (id NUMBER)").await;
    ok(f, &owner, "INSERT INTO mon_t VALUES (1)").await;
    ok(f, &owner, "SET TRANSACTION READ WRITE").await;
    ok(f, &owner, "UPDATE mon_t SET id = 2").await;
    let owner_id = session_id(f, id, &owner).await;
    let waiter_id = session_id(f, id, &waiter).await;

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
                assert_eq!(row[col("USERNAME")].as_deref(), Some(A));
                assert_eq!(row[col("STATUS")].as_deref(), Some("ACTIVE"));
                let sql = row[col("SQL")].as_deref().unwrap();
                assert!(sql.starts_with("UPDATE mon_t"), "{sql}");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        panic!("没有看到被阻塞的会话");
    };
    let (ev, ()) = tokio::join!(f.run(&waiter.id, "UPDATE mon_t SET id = 3", 10), async {
        blocked.await;
        f.pool.kill(id, &waiter_id, true).await.unwrap();
    });
    let e = of_type(&ev, "error");
    assert!(
        e.len() == 1 && format!("{e:?}").contains("ORA-01013"),
        "{ev:?}"
    );
    // 只中断了语句，会话还能用。
    assert_eq!(session_id(f, id, &waiter).await, waiter_id);

    f.pool.kill(id, &owner_id, false).await.unwrap();
    ok(f, &waiter, "UPDATE mon_t SET id = 4").await;
    let g = f.pool.processes(id).await.unwrap();
    assert!(
        !g.rows
            .iter()
            .any(|r| r[0].as_deref() == Some(&owner_id) && r[2].as_deref() != Some("KILLED")),
        "{g:?}"
    );
    ok(f, &waiter, "DROP TABLE mon_t PURGE").await;
    f.pool.tab_close(&owner.id);
    f.pool.tab_close(&waiter.id);
}

/// 标签所在会话的 SID,SERIAL#。
async fn session_id(f: &Fixture, id: &str, tab: &Tab) -> String {
    let sid = first(f, tab, "SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual").await;
    let prefix = format!("{},", sid[0].as_str().unwrap());
    let g = f.pool.processes(id).await.unwrap();
    assert_eq!(g.columns[0], "SID,SERIAL#");
    g.rows
        .iter()
        .filter_map(|r| r[0].clone())
        .find(|v| v.starts_with(&prefix))
        .unwrap()
}
