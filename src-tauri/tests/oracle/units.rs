//! Oracle 的函数、存储过程、包、类型、触发器、序列和同义词：新建、修改、编译出错时恢复，以及执行。

use rain_data::core::schema::{RoutineDef, RoutineMember};
use rain_data::error::{ApiError, ApiResult};
use serde_json::json;

use super::oracle::{A, B, first, obj, object_op, ok, tab_on};
use super::*;

fn req(original: Option<&ObjRef>, source: &str) -> RoutineReq {
    RoutineReq {
        database: A.into(),
        schema: String::new(),
        original: original.cloned(),
        source: source.into(),
    }
}

pub async fn save(
    f: &Fixture,
    id: &str,
    original: Option<&ObjRef>,
    source: &str,
) -> ApiResult<ObjRef> {
    routine::save(&f.pool, id, &req(original, source))
        .await
        .map(|r| r.obj)
}

pub async fn load(f: &Fixture, id: &str, o: &ObjRef) -> RoutineDef {
    routine::load(&f.pool, id, A, "", o)
        .await
        .unwrap_or_else(|e| panic!("{o:?}: {e}"))
}

/// 出错的位置要正好落在 word 上。
fn check_position(e: &ApiError, source: &str, word: &str) {
    let at = e.position.unwrap_or_else(|| panic!("没有位置：{e}"));
    let rest: String =
        String::from_utf16_lossy(&source.encode_utf16().skip(at).collect::<Vec<_>>());
    assert!(rest.starts_with(word), "{e}\n{rest}");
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
    routine::call_sql(DbKind::Oracle, &req).unwrap()
}

/// 每个结果集的列名和行。
pub async fn sets(f: &Fixture, tab: &Tab, sql: &str) -> Vec<(Vec<String>, Vec<Value>)> {
    let mut out: Vec<(Vec<String>, Vec<Value>)> = Vec::new();
    for e in ok(f, tab, sql).await {
        if e["type"] == "columns" {
            let names = e["columns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["name"].as_str().unwrap().to_string())
                .collect();
            out.push((names, Vec::new()));
        } else if e["type"] == "rows" {
            let rows = e["rows"].as_array().unwrap().clone();
            out.last_mut().unwrap().1.extend(rows);
        }
    }
    out
}

pub async fn run(f: &Fixture, id: &str, readonly: &str) {
    let tab = tab_on(f, id, A).await;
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
        save(f, readonly, Some(&p), &src.replace("one", "two"))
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

    ok(
        f,
        &tab,
        "DROP PACKAGE u_pk;\nDROP TABLE u_t PURGE;\nDROP TABLE u_typed PURGE;\nDROP TYPE u_list;\nDROP TYPE u_obj;",
    )
    .await;
    f.pool.tab_close(&tab.id);
}

async fn routines(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Oracle, A, "", ObjectKind::Function, "").unwrap();
    let o = save(f, id, None, &source).await.unwrap();
    assert_eq!(
        (o.kind, o.name.as_str()),
        (ObjectKind::Function, "NEW_FUNCTION")
    );
    let def = load(f, id, &o).await;
    assert_eq!(def.returns, "NUMBER");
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
        .replace("RETURN p1;", "/* 中文 */ RETURN p1 + 1;");
    assert_eq!(save(f, id, Some(&o), &edited).await.unwrap(), o);
    assert_eq!(
        first(f, tab, "SELECT new_function(1) FROM dual").await,
        json!(["2"])
    );

    // 编译出错：指出位置，原来的定义还能用。
    let broken = edited.replace("RETURN p1 + 1;", "RETURN nosuch + 1;");
    let e = save(f, id, Some(&o), &broken).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    check_position(&e, &broken, "nosuch");
    assert!(e.to_string().contains("PLS-00201"), "{e}");
    assert_eq!(
        first(f, tab, "SELECT new_function(1) FROM dual").await,
        json!(["2"])
    );
    assert_eq!(load(f, id, &o).await.source.trim(), edited.trim());

    // 改名：新的建好后删除原来的；编译出错时原来的不动。
    let renamed = edited.replace("NEW_FUNCTION", "u Fn");
    let e = save(f, id, Some(&o), &renamed.replace("p1 + 1", "nope"))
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
    check_position(&e, bad, "nosuch_proc");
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

    // NONEDITIONABLE 的例程保存后还是。
    ok(
        f,
        tab,
        "CREATE OR REPLACE NONEDITIONABLE PROCEDURE u_ne IS BEGIN NULL; END;\n/",
    )
    .await;
    let o = obj(ObjectKind::Procedure, "U_NE");
    let src = load(f, id, &o).await.source;
    save(f, id, Some(&o), &src.replace("NULL;", "NULL; NULL;"))
        .await
        .unwrap();
    for o in [&moved, &o] {
        object_op(f, id, json!({ "type": "drop", "obj": o }))
            .await
            .unwrap();
    }
}

async fn calls(f: &Fixture, id: &str, tab: &Tab) {
    ok(
        f,
        tab,
        "CREATE TYPE u_obj AS OBJECT (a NUMBER, b VARCHAR2(10));\n/\n\
         CREATE TYPE u_list AS TABLE OF NUMBER;\n/\n\
         CREATE PACKAGE u_call AS\n  \
           TYPE rec IS RECORD (a NUMBER);\n  \
           TYPE strong IS REF CURSOR RETURN dual%ROWTYPE;\n  \
           PROCEDURE all_kinds(n IN NUMBER, s IN OUT VARCHAR2, c OUT CHAR, b OUT BOOLEAN, d OUT DATE, r OUT RAW, \
             l OUT CLOB, o OUT u_obj, t OUT u_list, cur OUT SYS_REFCURSOR, st OUT strong, unopened OUT SYS_REFCURSOR, \
             ts IN OUT TIMESTAMP WITH TIME ZONE, i IN OUT INTERVAL DAY TO SECOND, x OUT rec, nv OUT NVARCHAR2, \
             \"lower\" IN VARCHAR2 DEFAULT 'dflt');\n  \
           FUNCTION pick(v NUMBER) RETURN VARCHAR2;\n  \
           FUNCTION pick(v DATE) RETURN VARCHAR2;\n  \
           FUNCTION flag(v BOOLEAN DEFAULT TRUE) RETURN BOOLEAN;\n  \
           FUNCTION piped(n NUMBER) RETURN u_list PIPELINED;\n  \
           PROCEDURE none;\n\
         END;\n/\n\
         CREATE PACKAGE BODY u_call AS\n  \
           PROCEDURE all_kinds(n IN NUMBER, s IN OUT VARCHAR2, c OUT CHAR, b OUT BOOLEAN, d OUT DATE, r OUT RAW, \
             l OUT CLOB, o OUT u_obj, t OUT u_list, cur OUT SYS_REFCURSOR, st OUT strong, unopened OUT SYS_REFCURSOR, \
             ts IN OUT TIMESTAMP WITH TIME ZONE, i IN OUT INTERVAL DAY TO SECOND, x OUT rec, nv OUT NVARCHAR2, \
             \"lower\" IN VARCHAR2 DEFAULT 'dflt') IS\n  \
           BEGIN\n    s := RPAD(s, 10000, 'x'); c := 'ch'; b := n > 1; d := DATE '2024-01-02'; r := HEXTORAW('00FF');\n    \
             l := \"lower\"; o := u_obj(n, 'b'); t := u_list(7, 8); x.a := 1; nv := N'中文';\n    \
             OPEN cur FOR SELECT n AS k, 'v' AS v FROM dual; OPEN st FOR SELECT * FROM dual;\n    \
             DBMS_OUTPUT.PUT_LINE('输出');\n  END;\n  \
           FUNCTION pick(v NUMBER) RETURN VARCHAR2 IS BEGIN RETURN 'number'; END;\n  \
           FUNCTION pick(v DATE) RETURN VARCHAR2 IS BEGIN RETURN 'date'; END;\n  \
           FUNCTION flag(v BOOLEAN DEFAULT TRUE) RETURN BOOLEAN IS BEGIN RETURN v; END;\n  \
           FUNCTION piped(n NUMBER) RETURN u_list PIPELINED IS BEGIN FOR i IN 1..n LOOP PIPE ROW (i); END LOOP; RETURN; END;\n  \
           PROCEDURE none IS BEGIN NULL; END;\n\
         END;\n/",
    )
    .await;
    let def = load(f, id, &obj(ObjectKind::Package, "U_CALL")).await;
    let names: Vec<_> = def.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        ["ALL_KINDS", "PICK", "PICK", "FLAG", "PIPED", "NONE"]
    );

    let sql = call(
        "U_CALL",
        &def.members[0],
        &[
            ("N", "2"),
            ("S", "'s'"),
            ("TS", "TIMESTAMP '2024-01-02 03:04:05 +08:00'"),
            ("I", "'99 00:00:00'"),
        ],
    );
    let r = sets(f, tab, &sql).await;
    assert_eq!(r.len(), 4, "{sql}\n{r:?}");
    let (names, rows) = &r[0];
    let get = |n: &str| &rows[0][names.iter().position(|x| x == n).unwrap()];
    assert_eq!(get("S").as_str().unwrap().len(), 10000);
    assert_eq!(get("C"), "ch");
    assert_eq!(get("B"), "TRUE");
    assert_eq!(get("D"), "2024-01-02 00:00:00");
    assert_eq!(get("L"), "dflt");
    assert_eq!(get("NV"), "中文");
    assert!(
        get("O").as_str().unwrap().contains("<A>2</A>"),
        "{:?}",
        get("O")
    );
    assert!(
        get("TS")
            .as_str()
            .unwrap()
            .starts_with("2024-01-02 03:04:05"),
        "{:?}",
        get("TS")
    );
    assert!(get("I").as_str().unwrap().contains("99"), "{:?}", get("I"));
    assert!(
        !names
            .iter()
            .any(|n| ["X", "T", "CUR"].contains(&n.as_str())),
        "{names:?}"
    );
    let has = |v: Value| r[1..].iter().any(|(_, rows)| json!(rows) == v);
    assert!(has(json!([["7"], ["8"]])), "{r:?}");
    assert!(has(json!([["2", "v"]])), "{r:?}");
    assert!(has(json!([["X"]])), "{r:?}");

    // 重载按参数类型分开选；布尔参数、默认值、没有参数的过程、逐行返回的函数。
    let one = async |i: usize, values: &[(&str, &str)]| {
        sets(f, tab, &call("U_CALL", &def.members[i], values)).await
    };
    assert_eq!(one(1, &[("V", "1")]).await[0].1, [json!(["number"])]);
    assert_eq!(
        one(2, &[("V", "'2024-01-01'")]).await[0].1,
        [json!(["date"])]
    );
    assert_eq!(one(1, &[]).await[0].1, [json!(["number"])]);
    assert_eq!(one(3, &[]).await[0].1, [json!(["TRUE"])]);
    assert_eq!(one(3, &[("V", "FALSE")]).await[0].1, [json!(["FALSE"])]);
    assert_eq!(one(3, &[("V", "NULL")]).await[0].1, [json!([null])]);
    assert_eq!(one(4, &[("N", "3")]).await[0].1.len(), 3);
    assert!(one(5, &[]).await.is_empty());
    ok(f, tab, "DROP PACKAGE u_call").await;
}

async fn packages(f: &Fixture, id: &str, tab: &Tab) {
    ok(f, tab, "CREATE TABLE u_t (id NUMBER, name VARCHAR2(20))").await;
    let spec = "CREATE OR REPLACE PACKAGE u_pk AS\n  FUNCTION one RETURN NUMBER;\n  PROCEDURE write;\nEND;\n/\n";
    let body = "CREATE OR REPLACE PACKAGE BODY u_pk AS\n  FUNCTION one RETURN NUMBER IS BEGIN RETURN 1; END;\n  \
                PROCEDURE write IS BEGIN INSERT INTO u_t (id) VALUES (1); END;\nEND;\n/\n";
    // 只有包头也能保存和打开。
    let o = save(f, id, None, spec).await.unwrap();
    assert_eq!(o.kind, ObjectKind::Package);
    let def = load(f, id, &o).await;
    assert!(!def.source.contains("BODY"), "{}", def.source);
    assert_eq!(def.members.len(), 2);
    // 加上包体；包体出错时不留下。
    let bad = format!("{spec}\n{}", body.replace("RETURN 1", "RETURN nope"));
    let e = save(f, id, Some(&o), &bad).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    check_position(&e, &bad, "nope");
    assert!(!load(f, id, &o).await.source.contains("BODY"));
    save(f, id, Some(&o), &format!("{spec}\n{body}"))
        .await
        .unwrap();
    let one = "SELECT u_pk.one FROM dual";
    assert_eq!(first(f, tab, one).await, json!(["1"]));

    let source = load(f, id, &o).await.source;
    let list = f.pool.objects(id, A, "").await.unwrap();
    assert!(list.iter().any(|x| x.name == "U_PK" && !x.invalid));
    // 只改包体。
    let edited = source.replace("RETURN 1;", "RETURN 11;");
    save(f, id, Some(&o), &edited).await.unwrap();
    assert_eq!(first(f, tab, one).await, json!(["11"]));
    // 只改包头，加了包体里没有的过程：包体编译不过，恢复包头。
    let head = edited.replacen("PROCEDURE write;", "PROCEDURE write;\n  PROCEDURE more;", 1);
    let e = save(f, id, Some(&o), &head).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.routine.restored", "{e}");
    assert_eq!(first(f, tab, one).await, json!(["11"]));
    assert_eq!(load(f, id, &o).await.members.len(), 2);
    // 两部分一起改。
    let both = head.replace(
        "RETURN 11; END;",
        "RETURN 12; END;\n  PROCEDURE more IS BEGIN NULL; END;",
    );
    save(f, id, Some(&o), &both).await.unwrap();
    assert_eq!(first(f, tab, one).await, json!(["12"]));
    assert_eq!(load(f, id, &o).await.members.len(), 3);
    // 去掉包体不会默默保留或删除。
    let e = save(f, id, Some(&o), spec).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.unit.bodyMissing");
    let ddl = f.pool.ddl(id, A, "", &o).await.unwrap();
    assert!(
        ddl.contains("PACKAGE BODY") && !ddl.contains("\"RD_A\""),
        "{ddl}"
    );
}

async fn triggers(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Oracle, A, "", ObjectKind::Trigger, "U_T").unwrap();
    let source = source
        .replace("NEW_TRIGGER", "U_TRG")
        .replace("NULL;", ":NEW.name := 'trg';");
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
    let broken = edited.replace("'trg2'", "nosuch");
    let e = save(f, id, Some(&o), &broken).await.unwrap_err();
    check_position(&e, &broken, "nosuch");
    assert_eq!(state().await, (true, false));
    toggle(true).await;
    ok(f, tab, "INSERT INTO u_t (id) VALUES (6)").await;
    assert_eq!(
        first(f, tab, "SELECT name FROM u_t WHERE id = 6").await,
        json!(["trg2"])
    );
    // 依赖的列没有了，标成无效。
    ok(f, tab, "ALTER TABLE u_t RENAME COLUMN name TO name2").await;
    assert_eq!(state().await, (false, true));
    ok(f, tab, "ALTER TABLE u_t RENAME COLUMN name2 TO name").await;
}

async fn types(f: &Fixture, id: &str, tab: &Tab) {
    let source = routine::template(DbKind::Oracle, A, "", ObjectKind::Type, "").unwrap();
    let o = save(f, id, None, &source).await.unwrap();
    assert_eq!(o.kind, ObjectKind::Type);
    let q = "SELECT new_type(3).label() FROM dual";
    assert_eq!(first(f, tab, q).await, json!(["3"]));
    let source = load(f, id, &o).await.source;
    save(
        f,
        id,
        Some(&o),
        &source.replace("TO_CHAR(id)", "'#' || TO_CHAR(id)"),
    )
    .await
    .unwrap();
    assert_eq!(first(f, tab, q).await, json!(["#3"]));
    object_op(f, id, json!({ "type": "drop", "obj": o }))
        .await
        .unwrap();

    // 有表在用的类型：数据库拒绝，原来的不变。
    ok(f, tab, "CREATE TABLE u_typed (id NUMBER, o u_obj)").await;
    let o = obj(ObjectKind::Type, "U_OBJ");
    let source = load(f, id, &o).await.source;
    let e = save(
        f,
        id,
        Some(&o),
        &source.replace("VARCHAR2(10)", "VARCHAR2(20)"),
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("ORA-02303"), "{e}");
    assert!(
        object_op(f, id, json!({ "type": "drop", "obj": o }))
            .await
            .is_err()
    );
    assert_eq!(load(f, id, &o).await.source, source);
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
        first(f, tab, "SELECT \"u Seq\".NEXTVAL FROM dual").await,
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
    let op = |d: &rain_data::core::schema::SequenceDef| json!({ "type": "alterSequence", "name": "u Seq", "def": d });
    let stmts = async |d: &rain_data::core::schema::SequenceDef| {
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
    assert_eq!(stmts(&d).await.len(), 1);
    object_op(f, id, op(&d)).await.unwrap();
    let now = load().await;
    assert_eq!(
        (now.increment.as_str(), now.cache.as_str(), now.order),
        ("1", "20", false)
    );
    assert!(now.max.len() > 20, "{now:?}");
    if d.restartable {
        assert_eq!(
            first(f, tab, "SELECT \"u Seq\".NEXTVAL FROM dual").await,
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
    for (name, public, link) in [
        ("U_SYN", false, ""),
        ("RD_A_U_PUB", true, ""),
        ("U_REMOTE", false, "nolink"),
    ] {
        object_op(
            f,
            id,
            json!({ "type": "createSynonym", "name": name, "public": public, "owner": A, "target": "U_T", "link": link }),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        first(f, tab, "SELECT COUNT(*) FROM u_syn").await,
        json!(["2"])
    );
    let list = f.pool.objects(id, A, "").await.unwrap();
    let get = |n: &str| {
        let o = list
            .iter()
            .find(|o| o.name == n)
            .unwrap_or_else(|| panic!("{n}: {list:?}"));
        assert_eq!(o.kind, ObjectKind::Synonym);
        (o.table.clone(), o.args.clone())
    };
    assert_eq!(get("U_SYN"), ("RD_A.U_T".into(), String::new()));
    assert_eq!(get("RD_A_U_PUB"), ("RD_A.U_T".into(), "PUBLIC".into()));
    assert!(
        get("U_REMOTE").0.starts_with("RD_A.U_T@NOLINK"),
        "{:?}",
        get("U_REMOTE")
    );
    for o in list.iter().filter(|o| o.kind == ObjectKind::Synonym) {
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
