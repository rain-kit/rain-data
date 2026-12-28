//! 达梦的视图、函数、存储过程、包、类型、触发器、序列和同义词：新建、修改、编译出错时恢复，以及执行。

use rain_data::core::schema::{RoutineMember, SequenceDef, ViewDef};
use rain_data::error::{ApiError, ApiResult};
use serde_json::json;

use super::dameng::{A, B, clear, first, ok, upper};
use super::oracle::{obj, object_op, tab_on};
use super::oracle_units::{load, sets};
use super::*;

async fn save(f: &Fixture, id: &str, original: Option<&ObjRef>, source: &str) -> ApiResult<ObjRef> {
    super::oracle_units::save(f, id, original, &upper(source)).await
}

/// 数据库只给出行号，出错的位置要落在有 word 的那一行。
fn check_line(e: &ApiError, source: &str, word: &str) {
    let source = upper(source);
    let at = e.position.unwrap_or_else(|| panic!("没有位置：{e}"));
    let units: Vec<u16> = source.encode_utf16().collect();
    let line = String::from_utf16_lossy(&units[..at]).matches('\n').count();
    let text = source.lines().nth(line).unwrap_or_default();
    assert!(text.contains(&word.to_uppercase()), "{e}\n{line}: {text}");
}

fn call(package: &str, m: &RoutineMember, values: &[(&str, &str)]) -> String {
    let req = CallReq {
        database: A.into(),
        schema: String::new(),
        kind: ObjectKind::Procedure,
        package: package.into(),
        name: m.name.clone(),
        pipelined: m.pipelined,
        params: m.params.clone(),
        values: m
            .params
            .iter()
            .map(|p| {
                values
                    .iter()
                    .find(|(n, _)| *n == p.name)
                    .map_or(String::new(), |(_, v)| v.to_string())
            })
            .collect(),
    };
    routine::call_sql(DbKind::Dameng, &req).unwrap()
}

pub async fn run(f: &Fixture, id: &str, readonly: &str) {
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    views(f, id, &tab).await;
    routines(f, id, &tab).await;
    calls(f, id, &tab).await;
    packages(f, id, &tab).await;
    triggers(f, id, &tab).await;
    types(f, id, &tab).await;
    sequences(f, id, &tab).await;
    synonyms(f, id, &tab).await;

    // 只读连接：能看，不能保存。
    f.pool.open(readonly, None).await.unwrap();
    let p = obj(ObjectKind::Package, "U_PK");
    let src = load(f, readonly, &p).await.source;
    for r in [
        save(f, readonly, Some(&p), &src.replace("ONE", "TWO"))
            .await
            .map(|_| ()),
        object_op(
            f,
            readonly,
            json!({ "type": "setTrigger", "name": "U_TRG", "enable": true }),
        )
        .await,
        object_op(
            f,
            readonly,
            json!({ "type": "createSequence", "def": { "name": "U_RO" } }),
        )
        .await,
        object_op(
            f,
            readonly,
            json!({ "type": "createSynonym", "name": "U_RO", "target": "U_T" }),
        )
        .await,
    ] {
        assert_eq!(r.unwrap_err().msg.i18n, "err.readOnly");
    }
    let ro = tab_on(f, readonly, A).await;
    let m = load(f, readonly, &p).await.members;
    let write = m.iter().find(|m| m.name == "WRITE").unwrap();
    let ev = f.run(&ro.id, &call("U_PK", write, &[]), 10).await;
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    f.pool.close(readonly);
    f.pool.tab_close(&tab.id);
    clear(f, id, A).await;
}

async fn views(f: &Fixture, id: &str, tab: &Tab) {
    ok(
        f,
        tab,
        "CREATE TABLE w_t (id INT PRIMARY KEY, name VARCHAR(20));\nINSERT INTO w_t VALUES (1, 'a')",
    )
    .await;
    let req = |original: Option<ViewDef>, view: ViewDef| ViewReq {
        database: A.into(),
        schema: String::new(),
        original,
        view,
    };
    let v = ViewDef {
        name: "W_V".into(),
        definition: "SELECT ID, NAME FROM W_T WHERE ID > 0".into(),
        ..Default::default()
    };
    view::save(&f.pool, id, &req(None, v)).await.unwrap();
    let old = view::load(&f.pool, id, A, "", "W_V").await.unwrap();
    assert!(old.definition.contains("W_T"), "{old:?}");
    let mut new = old.clone();
    new.definition = "SELECT ID, UPPER(NAME) AS NAME, 1 AS X FROM W_T WHERE ID > 0".into();
    new.check_option = "CASCADED".into();
    view::save(&f.pool, id, &req(Some(old), new)).await.unwrap();
    assert_eq!(
        first(f, tab, "SELECT * FROM w_v").await,
        json!(["1", "A", "1"])
    );
    let old = view::load(&f.pool, id, A, "", "W_V").await.unwrap();
    assert!(!old.check_option.is_empty(), "{old:?}");
    // 写错时原来的视图还在。
    let mut bad = old.clone();
    bad.definition = "SELECT NOSUCH FROM W_T".into();
    assert!(
        view::save(&f.pool, id, &req(Some(old.clone()), bad))
            .await
            .is_err()
    );
    assert_eq!(
        first(f, tab, "SELECT COUNT(*) FROM w_v").await,
        json!(["1"])
    );
    // 视图不能直接改名：建新的，再删除原来的。
    let mut renamed = old.clone();
    renamed.name = "W_V2".into();
    view::save(&f.pool, id, &req(Some(old), renamed))
        .await
        .unwrap();
    let list = f.pool.objects(id, A, "").await.unwrap();
    assert!(list.iter().any(|o| o.name == "W_V2") && !list.iter().any(|o| o.name == "W_V"));
}

async fn routines(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Dameng, A, "", ObjectKind::Function, "").unwrap();
    let o = save(f, id, None, &source).await.unwrap();
    assert_eq!(
        (o.kind, o.name.as_str()),
        (ObjectKind::Function, "NEW_FUNCTION")
    );
    let def = load(f, id, &o).await;
    let names: Vec<_> = def
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.mode.as_str()))
        .collect();
    assert_eq!(names, [("", "RETURN"), ("P1", "IN")]);

    // 已经有同名的，新建时不覆盖。
    let e = save(f, id, None, &source).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.exists");

    let edited = def
        .source
        .replace("RETURN P1;", "/* 中文 */ RETURN P1 + 1;");
    assert_ne!(edited, def.source);
    assert_eq!(save(f, id, Some(&o), &edited).await.unwrap(), o);
    assert_eq!(first(f, tab, "SELECT new_function(1)").await, json!(["2"]));

    // 编译出错：指出位置，原来的定义还能用。
    let broken = edited.replace("RETURN P1 + 1;", "RETURN NOSUCH + 1;");
    let e = save(f, id, Some(&o), &broken).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    check_line(&e, &broken, "nosuch");
    assert_eq!(first(f, tab, "SELECT new_function(1)").await, json!(["2"]));
    assert_eq!(load(f, id, &o).await.source.trim(), edited.trim());

    // 改名：新的建好后删除原来的；编译出错时原来的不动。
    let renamed = edited.replace("NEW_FUNCTION", "u Fn");
    let e = save(f, id, Some(&o), &renamed.replace("P1 + 1", "NOPE"))
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.notCreated", "{e}");
    let moved = save(f, id, Some(&o), &renamed).await.unwrap();
    assert_eq!(moved.name, "u Fn");
    let list = f.pool.objects(id, A, "").await.unwrap();
    assert!(!list.iter().any(|x| x.name == "NEW_FUNCTION"));
    assert!(list.iter().any(|x| x.name == "u Fn" && !x.invalid));

    // 新建时编译出错，不留下对象。
    let bad = "CREATE OR REPLACE PROCEDURE u_bad IS\nBEGIN\n  nosuch_proc;\nEND;\n/";
    let e = save(f, id, None, bad).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.notCreated", "{e}");
    check_line(&e, bad, "nosuch_proc");
    // 语法错误、别的模式、别的语句。
    let e = save(
        f,
        id,
        None,
        "CREATE PROCEDURE u_bad IS\nBEGIN\n  x := ;\nEND;",
    )
    .await
    .unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.notCreated", "{e}");
    let e = save(
        f,
        id,
        None,
        &format!("CREATE PROCEDURE {B}.u_bad IS BEGIN NULL; END;"),
    )
    .await
    .unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.schema");
    let e = save(f, id, None, "DROP TABLE u_t").await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.parse");
    let list = f.pool.objects(id, A, "").await.unwrap();
    assert!(!list.iter().any(|x| x.name == "U_BAD"));
    object_op(f, id, json!({ "type": "drop", "obj": moved }))
        .await
        .unwrap();
}

async fn calls(f: &Fixture, id: &str, tab: &Tab) {
    let kinds = "n IN INT, s IN OUT VARCHAR, c OUT CHAR(10), b OUT BOOLEAN, d OUT DATE, r OUT VARBINARY(20), \
         l OUT CLOB, o OUT u_obj, no OUT u_obj, t OUT u_list, cur OUT SYS_REFCURSOR, unopened OUT SYS_REFCURSOR, \
         ts IN OUT TIMESTAMP WITH TIME ZONE, i IN OUT INTERVAL DAY TO SECOND, x OUT rec, \
         \"lower\" IN VARCHAR DEFAULT 'dflt'";
    ok(
        f,
        tab,
        &format!(
            "CREATE TYPE u_obj AS OBJECT (a INT, b VARCHAR(10));\n/\n\
             CREATE TYPE u_list AS TABLE OF INT;\n/\n\
             CREATE PACKAGE u_call AS\n  TYPE rec IS RECORD (a INT);\n  PROCEDURE all_kinds({kinds});\n  \
               FUNCTION pick(v INT) RETURN VARCHAR;\n  FUNCTION pick(v DATE) RETURN VARCHAR;\n  \
               FUNCTION flag(v BOOLEAN DEFAULT TRUE) RETURN BOOLEAN;\n  \
               FUNCTION cur(n INT) RETURN SYS_REFCURSOR;\n  PROCEDURE none;\nEND;\n/\n\
             CREATE PACKAGE BODY u_call AS\n  PROCEDURE all_kinds({kinds}) IS\n  \
               BEGIN\n    s := RPAD(s, 5000, 'x'); c := 'ch'; b := n > 1; d := DATE '2024-01-02'; r := 0x00FF;\n    \
                 l := \"lower\"; o := NEW u_obj(n, 'b'); t := u_list(7, 8); x.a := 1;\n    \
                 OPEN cur FOR SELECT n AS k, 'v''中' AS \"v 1\", 1.5 AS z, 0x01 AS y, CAST(NULL AS INT) AS e FROM DUAL;\n    \
                 DBMS_OUTPUT.PUT_LINE('输出');\n  END;\n  \
               FUNCTION pick(v INT) RETURN VARCHAR IS BEGIN RETURN 'number'; END;\n  \
               FUNCTION pick(v DATE) RETURN VARCHAR IS BEGIN RETURN 'date'; END;\n  \
               FUNCTION flag(v BOOLEAN DEFAULT TRUE) RETURN BOOLEAN IS BEGIN RETURN v; END;\n  \
               FUNCTION cur(n INT) RETURN SYS_REFCURSOR IS c SYS_REFCURSOR;\n  \
               BEGIN OPEN c FOR SELECT LEVEL AS n FROM DUAL CONNECT BY LEVEL <= n; RETURN c; END;\n  \
               PROCEDURE none IS BEGIN NULL; END;\nEND;\n/\n\
             CREATE FUNCTION u_piped(n INT) RETURN u_list PIPELINED IS BEGIN FOR i IN 1..n LOOP PIPE ROW (i); END LOOP; END;\n/"
        ),
    )
    .await;
    let def = load(f, id, &obj(ObjectKind::Package, "U_CALL")).await;
    let names: Vec<_> = def.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["ALL_KINDS", "PICK", "PICK", "FLAG", "CUR", "NONE"]);

    let sql = call(
        "U_CALL",
        &def.members[0],
        &[
            ("N", "2"),
            ("S", "'s'"),
            ("TS", "'2024-01-02 03:04:05 +08:00'"),
            ("I", "INTERVAL '9' DAY"),
        ],
    );
    let r = sets(f, tab, &sql).await;
    assert_eq!(r.len(), 4, "{sql}\n{r:?}");
    let (names, rows) = &r[0];
    let get = |n: &str| &rows[0][names.iter().position(|x| x == n).unwrap()];
    assert_eq!(get("S").as_str().unwrap().len(), 5000);
    assert_eq!(get("C"), "ch");
    assert_eq!(get("B"), "TRUE");
    assert_eq!(get("D"), "2024-01-02");
    assert_eq!(get("L"), "dflt");
    assert!(
        get("TS")
            .as_str()
            .unwrap()
            .starts_with("2024-01-02 03:04:05"),
        "{:?}",
        get("TS")
    );
    assert!(get("I").as_str().unwrap().contains('9'), "{:?}", get("I"));
    assert!(
        !names
            .iter()
            .any(|n| ["X", "T", "CUR", "O"].contains(&n.as_str())),
        "{names:?}"
    );
    let has = |v: Value| r[1..].iter().any(|(_, rows)| json!(rows) == v);
    assert!(has(json!([["2", "b"]])), "{r:?}");
    assert!(has(json!([["7"], ["8"]])), "{r:?}");
    let (names, rows) = r.last().unwrap();
    assert_eq!(names, &["K", "v 1", "Z", "Y", "E"]);
    assert_eq!(
        (&rows[0][0], &rows[0][1], &rows[0][2], &rows[0][4]),
        (&json!("2"), &json!("v'中"), &json!("1.5"), &Value::Null)
    );

    // 重载按参数类型分开选；布尔参数、默认值、返回游标的函数、没有参数的过程、逐行返回的函数。
    let one = async |i: usize, values: &[(&str, &str)]| {
        sets(f, tab, &call("U_CALL", &def.members[i], values)).await
    };
    assert_eq!(one(1, &[("V", "1")]).await[0].1, [json!(["number"])]);
    assert_eq!(
        one(2, &[("V", "'2024-01-01'")]).await[0].1,
        [json!(["date"])]
    );
    assert_eq!(one(3, &[]).await[0].1, [json!(["TRUE"])]);
    assert_eq!(one(3, &[("V", "FALSE")]).await[0].1, [json!(["FALSE"])]);
    assert_eq!(one(3, &[("V", "NULL")]).await[0].1, [json!([null])]);
    assert_eq!(one(4, &[("N", "300")]).await[0].1.len(), 300);
    assert!(one(4, &[("N", "0")]).await[0].1.len() <= 1);
    assert!(one(5, &[]).await.is_empty());
    let def = load(f, id, &obj(ObjectKind::Function, "U_PIPED")).await;
    let m = RoutineMember {
        name: "U_PIPED".into(),
        params: def.params,
        returns: def.returns,
        pipelined: def.pipelined,
    };
    assert!(m.pipelined);
    assert_eq!(
        sets(f, tab, &call("", &m, &[("N", "3")])).await[0].1.len(),
        3
    );
    ok(f, tab, "DROP PACKAGE u_call; DROP FUNCTION u_piped").await;
}

async fn packages(f: &Fixture, id: &str, tab: &Tab) {
    ok(f, tab, "CREATE TABLE u_t (id INT, name VARCHAR(20))").await;
    let spec = upper(
        "CREATE OR REPLACE PACKAGE u_pk AS\n  FUNCTION one RETURN INT;\n  PROCEDURE write;\nEND;\n/\n",
    );
    let body = upper(
        "CREATE OR REPLACE PACKAGE BODY u_pk AS\n  FUNCTION one RETURN INT IS\n  BEGIN\n    RETURN 1;\n  END;\n  \
         PROCEDURE write IS\n  BEGIN\n    INSERT INTO u_t (id) VALUES (1);\n  END;\nEND;\n/\n",
    );
    // 只有包头也能保存和打开。
    let o = save(f, id, None, &spec).await.unwrap();
    assert_eq!(o.kind, ObjectKind::Package);
    let def = load(f, id, &o).await;
    assert!(!def.source.contains("BODY"), "{}", def.source);
    assert_eq!(def.members.len(), 2);
    // 加上包体；包体出错时不留下。
    let bad = format!("{spec}\n{}", body.replace("RETURN 1", "RETURN NOPE"));
    let e = save(f, id, Some(&o), &bad).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    check_line(&e, &bad, "nope");
    assert!(!load(f, id, &o).await.source.contains("BODY"));
    save(f, id, Some(&o), &format!("{spec}\n{body}"))
        .await
        .unwrap();
    let one = "SELECT u_pk.one";
    assert_eq!(first(f, tab, one).await, json!(["1"]));

    let source = load(f, id, &o).await.source;
    let list = f.pool.objects(id, A, "").await.unwrap();
    assert!(list.iter().any(|x| x.name == "U_PK" && !x.invalid));
    // 只改包体。
    let edited = source.replace("RETURN 1;", "RETURN 11;");
    save(f, id, Some(&o), &edited).await.unwrap();
    assert_eq!(first(f, tab, one).await, json!(["11"]));
    // 只改包头，加了包体里没有的过程：包体编译不过，恢复包头。
    let head = edited.replacen("PROCEDURE WRITE;", "PROCEDURE WRITE;\n  PROCEDURE MORE;", 1);
    let e = save(f, id, Some(&o), &head).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    assert_eq!(first(f, tab, one).await, json!(["11"]));
    assert_eq!(load(f, id, &o).await.members.len(), 2);
    // 两部分一起改。
    let both = head.replace(
        "RETURN 11;\n  END;",
        "RETURN 12;\n  END;\n  PROCEDURE MORE IS BEGIN NULL; END;",
    );
    save(f, id, Some(&o), &both).await.unwrap();
    assert_eq!(first(f, tab, one).await, json!(["12"]));
    assert_eq!(load(f, id, &o).await.members.len(), 3);
    // 去掉包体不会默默保留或删除。
    let e = save(f, id, Some(&o), &spec).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.bodyMissing");
}

async fn triggers(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Dameng, A, "", ObjectKind::Trigger, "U_T").unwrap();
    let source = source
        .replace("NEW_TRIGGER", "U_TRG")
        .replace("NULL;", ":NEW.NAME := 'trg';");
    let o = save(f, id, None, &source).await.unwrap();
    let state = async || {
        let list = f.pool.objects(id, A, "").await.unwrap();
        let t = list.iter().find(|x| x.name == "U_TRG").unwrap();
        assert_eq!((t.kind, t.table.as_str()), (ObjectKind::Trigger, "U_T"));
        (t.disabled, t.invalid)
    };
    assert_eq!(state().await, (false, false));
    ok(f, tab, "INSERT INTO u_t (id) VALUES (5)").await;
    assert_eq!(
        first(f, tab, "SELECT name FROM u_t WHERE id = 5").await,
        json!(["trg"])
    );
    let toggle = async |enable: bool| {
        object_op(
            f,
            id,
            json!({ "type": "setTrigger", "name": "U_TRG", "enable": enable }),
        )
        .await
        .unwrap()
    };
    toggle(false).await;
    assert_eq!(state().await, (true, false));
    // 停用的触发器保存后仍是停用的，出错恢复后也是。
    let source = load(f, id, &o).await.source;
    let edited = source.replace("'trg'", "'trg2'");
    save(f, id, Some(&o), &edited).await.unwrap();
    assert_eq!(state().await, (true, false));
    let broken = edited.replace("'trg2'", "NOSUCH");
    let e = save(f, id, Some(&o), &broken).await.unwrap_err();
    check_line(&e, &broken, "nosuch");
    assert_eq!(state().await, (true, false));
    toggle(true).await;
    ok(f, tab, "INSERT INTO u_t (id) VALUES (6)").await;
    assert_eq!(
        first(f, tab, "SELECT name FROM u_t WHERE id = 6").await,
        json!(["trg2"])
    );
}

async fn types(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Dameng, A, "", ObjectKind::Type, "").unwrap();
    let o = save(f, id, None, &source).await.unwrap();
    assert_eq!(o.kind, ObjectKind::Type);
    let q = "SELECT new_type(3).label()";
    assert_eq!(first(f, tab, q).await, json!(["3"]));
    let source = load(f, id, &o).await.source;
    let edited = source.replace("TO_CHAR(ID)", "'#' || TO_CHAR(ID)");
    assert_ne!(edited, source);
    save(f, id, Some(&o), &edited).await.unwrap();
    assert_eq!(first(f, tab, q).await, json!(["#3"]));
    object_op(f, id, json!({ "type": "drop", "obj": o }))
        .await
        .unwrap();
}

async fn sequences(f: &Fixture, id: &str, tab: &Tab) {
    let load = async || object::sequence(&f.pool, id, A, "", "u Seq").await.unwrap();
    object_op(
        f,
        id,
        json!({ "type": "createSequence", "def": {
            "name": "u Seq", "start": "10", "increment": "5", "max": "1000", "cache": "0", "order": true } }),
    )
    .await
    .unwrap();
    assert_eq!(
        first(f, tab, "SELECT \"u Seq\".NEXTVAL").await,
        json!(["10"])
    );
    let mut d = load().await;
    assert_eq!(
        (
            d.increment.as_str(),
            d.max.as_str(),
            d.cache.as_str(),
            d.cycle,
            d.order
        ),
        ("5", "1000", "0", false, true)
    );
    // 没有修改时没有语句。
    let op = |d: &SequenceDef| json!({ "type": "alterSequence", "name": "u Seq", "def": d });
    let stmts = async |d: &SequenceDef| {
        let req: ObjectReq = serde_json::from_value(json!({ "database": A, "op": op(d) })).unwrap();
        object::statements(&f.pool, id, &req).await.unwrap()
    };
    assert!(stmts(&d).await.is_empty());
    d.increment = "1".into();
    d.max = String::new();
    d.cache = "20".into();
    d.order = false;
    d.cycle = false;
    if d.restartable {
        d.start = "500".into();
    }
    assert!(!stmts(&d).await.is_empty());
    object_op(f, id, op(&d)).await.unwrap();
    let now = load().await;
    assert_eq!(
        (now.increment.as_str(), now.cache.as_str(), now.order),
        ("1", "20", false)
    );
    assert!(now.max.len() > 15, "{now:?}");
    if d.restartable {
        assert_eq!(
            first(f, tab, "SELECT \"u Seq\".NEXTVAL").await,
            json!(["500"])
        );
    }
    let bad = json!({ "type": "createSequence", "def": { "name": "X", "start": "1 CYCLE" } });
    assert!(object_op(f, id, bad).await.is_err());
    object_op(
        f,
        id,
        json!({ "type": "drop", "obj": { "kind": "sequence", "name": "u Seq" } }),
    )
    .await
    .unwrap();
}

async fn synonyms(f: &Fixture, id: &str, tab: &Tab) {
    for (name, public) in [("U_SYN", false), ("RD_A_U_PUB", true)] {
        object_op(
            f,
            id,
            json!({ "type": "createSynonym", "name": name, "public": public, "owner": A, "target": "U_T", "link": "" }),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        first(f, tab, "SELECT COUNT(*) FROM u_syn").await,
        json!(["2"])
    );
    let list = f.pool.objects(id, A, "").await.unwrap();
    for (name, args) in [("U_SYN", ""), ("RD_A_U_PUB", "PUBLIC")] {
        let o = list
            .iter()
            .find(|o| o.name == name)
            .unwrap_or_else(|| panic!("{name}: {list:?}"));
        assert_eq!(
            (o.kind, o.table.as_str(), o.args.as_str()),
            (ObjectKind::Synonym, "RD_A.U_T", args)
        );
        let r = ObjRef {
            kind: o.kind,
            name: o.name.clone(),
            table: o.table.clone(),
            args: o.args.clone(),
        };
        let ddl = f.pool.ddl(id, A, "", &r).await.unwrap();
        assert!(ddl.contains("SYNONYM") && ddl.contains(&o.name), "{ddl}");
        object_op(f, id, json!({ "type": "drop", "obj": r }))
            .await
            .unwrap();
    }
}
