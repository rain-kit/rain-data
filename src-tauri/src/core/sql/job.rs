//! 定时作业：模型，以及新建、修改和操作作业的语句。Oracle 是 `DBMS_SCHEDULER`，SQL Server 是代理作业。

mod agent;

use serde::{Deserialize, Serialize};

pub use agent::{AgentDef, AgentSchedule, AgentStep};

use super::dml::text_literal;
use crate::core::db::DbKind;
use crate::i18n::Msg;

type R<T> = Result<T, Msg>;

/// 列表里的一个作业。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobItem {
    pub owner: String,
    pub name: String,
    pub enabled: bool,
    /// 数据库给的状态，如 SCHEDULED、RUNNING、DISABLED。
    pub state: String,
    pub last_start: String,
    pub next_run: String,
    pub runs: u64,
    pub failures: u64,
    /// 数据库自带的模式里的作业。
    pub system: bool,
}

/// 作业的一个参数。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobArg {
    /// 从 1 开始。
    pub position: u32,
    /// 程序里声明的参数名，只用于显示。
    pub name: String,
    pub value: String,
    /// 值不是文本（ANYDATA），不修改时保持原样。
    pub opaque: bool,
}

/// 作业页编辑的作业。文本为空表示没有设置。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobDef {
    pub owner: String,
    pub name: String,
    pub enabled: bool,
    pub comments: String,
    /// PLSQL_BLOCK、STORED_PROCEDURE 等；使用程序时为空。
    pub job_type: String,
    pub action: String,
    /// 要运行的程序，写成 `模式.名称`；不为空时没有 job_type 和 action。
    pub program: String,
    pub args: Vec<JobArg>,
    /// 命名的计划、窗口或窗口组，写成 `模式.名称`；不为空时没有下面的时间和事件。
    pub schedule: String,
    /// 带时区的时间，格式是 `YYYY-MM-DD HH24:MI:SS TZR`。
    pub start: String,
    pub repeat: String,
    pub end: String,
    /// 由事件触发时的条件和队列（或文件监视器）。
    pub event_condition: String,
    pub event_queue: String,
    pub job_class: String,
    pub auto_drop: bool,
    pub restartable: bool,
    /// 1 到 5，1 最高。
    pub priority: u32,
    /// 0 表示不限制。
    pub max_runs: u64,
    pub max_failures: u64,
    /// 秒数，超过时发出事件；0 表示没有设置。
    pub max_duration: u64,
    /// OFF、FAILED RUNS、RUNS、FULL。
    pub logging: String,
    /// 运行外部程序和脚本用的凭据，写成 `模式.名称`。
    pub credential: String,
    /// SQL Server 代理作业的步骤和计划；不为空时只用上面的 owner、name、enabled 和 comments。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentDef>,
}

/// 作业页的状态信息，只用于显示。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub state: String,
    pub schedule_type: String,
    pub creator: String,
    pub last_start: String,
    pub last_duration: String,
    pub next_run: String,
    pub runs: u64,
    pub failures: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetail {
    pub def: JobDef,
    pub status: JobStatus,
}

/// 一次运行的记录。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRun {
    pub id: String,
    /// SUCCEEDED、FAILED、STOPPED；还在运行时是 RUNNING。
    pub status: String,
    pub error: i64,
    pub start: String,
    pub duration: String,
    pub cpu: String,
    pub info: String,
    pub output: String,
    /// SQL Server 代理作业的第几步，整个作业的记录为空。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub step: String,
}

/// 编辑作业时可以选的内容，名称都写成 `模式.名称`。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    /// 当前登录的用户，新建作业时默认的所有者。
    pub user: String,
    pub types: Vec<String>,
    pub programs: Vec<String>,
    pub schedules: Vec<String>,
    pub classes: Vec<String>,
    pub credentials: Vec<String>,
    /// SQL Server 代理：types 是步骤的类型，classes 是作业类别，credentials 是代理账户。
    pub agent: bool,
    /// 代理服务没有启动，作业不会运行。
    pub stopped: bool,
    pub owners: Vec<String>,
    pub databases: Vec<String>,
}

/// 对作业的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobOp {
    Enable,
    Disable,
    /// 在后台立即执行一次，不影响原来的计划。
    Run,
    Stop,
    /// 直接结束执行作业的进程，要 MANAGE SCHEDULER 权限。
    ForceStop,
    /// 删除，正在运行时先停止。
    Drop,
}

/// 时间的格式，读取和写入都用它。
pub const TIME_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS TZR";

fn lit(s: &str) -> String {
    text_literal(DbKind::Oracle, s, false)
}

/// 作业名参数：`'"模式"."名称"'`。
fn target(owner: &str, name: &str) -> R<String> {
    if owner.trim().is_empty() || name.trim().is_empty() {
        return Err(msg!("err.job.nameEmpty", "要填写作业的模式和名称"));
    }
    if name.contains('"') || owner.contains('"') {
        return Err(msg!("err.job.nameInvalid", "作业名不能包含双引号"));
    }
    Ok(lit(&DbKind::Oracle.qualified(
        owner.trim(),
        "",
        name.trim(),
    )))
}

/// `模式.名称` 的引用：已经带引号的原样使用，否则按点分开加上引号。
fn reference(s: &str) -> String {
    let s = s.trim();
    if s.contains('"') {
        return s.to_string();
    }
    let q = |x: &str| DbKind::Oracle.quote_ident(x);
    match s.split_once('.') {
        Some((o, n)) => format!("{}.{}", q(o), q(n)),
        None => q(s),
    }
}

/// 操作作业的语句。
pub fn op(kind: DbKind, owner: &str, name: &str, op: JobOp) -> R<String> {
    if kind == DbKind::Mssql {
        return agent::op(name, op);
    }
    let job = target(owner, name)?;
    let call = match op {
        JobOp::Enable => format!("ENABLE({job})"),
        JobOp::Disable => format!("DISABLE({job})"),
        JobOp::Run => format!("RUN_JOB({job}, use_current_session => FALSE)"),
        JobOp::Stop => format!("STOP_JOB({job})"),
        JobOp::ForceStop => format!("STOP_JOB({job}, force => TRUE)"),
        JobOp::Drop => format!("DROP_JOB({job}, force => TRUE)"),
    };
    Ok(format!("BEGIN\n  DBMS_SCHEDULER.{call};\nEND;"))
}

fn check(d: &JobDef) -> R<()> {
    if d.program.trim().is_empty() && (d.job_type.trim().is_empty() || d.action.trim().is_empty()) {
        return Err(msg!("err.job.actionEmpty", "要填写作业执行的内容"));
    }
    if d.args
        .iter()
        .enumerate()
        .any(|(i, a)| a.position as usize != i + 1)
    {
        return Err(msg!("err.job.argsInvalid", "作业的参数要从 1 开始连续编号"));
    }
    if !(1..=5).contains(&d.priority) {
        return Err(msg!("err.job.priorityInvalid", "优先级要在 1 到 5 之间"));
    }
    Ok(())
}

fn time(s: &str) -> String {
    format!("TO_TIMESTAMP_TZ({}, '{TIME_FORMAT}')", lit(s.trim()))
}

fn boolean(b: bool) -> String {
    if b { "TRUE" } else { "FALSE" }.into()
}

fn logging(s: &str) -> R<String> {
    Ok(format!(
        "DBMS_SCHEDULER.LOGGING_{}",
        match s {
            "OFF" => "OFF",
            "FAILED RUNS" => "FAILED_RUNS",
            "RUNS" | "" => "RUNS",
            "FULL" => "FULL",
            _ => {
                return Err(msg!(
                    "err.user.optionInvalid",
                    "选项无效：{value}",
                    value = s
                ));
            }
        }
    ))
}

/// 新建作业时不在 CREATE_JOB 里、要另外设置的属性，和修改时共用。空的值用 SET_ATTRIBUTE_NULL。
fn extras(d: &JobDef) -> R<Vec<(&'static str, Option<String>)>> {
    let number = |n: u64| (n > 0).then(|| n.to_string());
    Ok(vec![
        ("restartable", Some(boolean(d.restartable))),
        ("job_priority", Some(d.priority.to_string())),
        ("max_runs", number(d.max_runs)),
        ("max_failures", number(d.max_failures)),
        (
            "max_run_duration",
            (d.max_duration > 0).then(|| format!("NUMTODSINTERVAL({}, 'SECOND')", d.max_duration)),
        ),
        ("logging_level", Some(logging(&d.logging)?)),
        (
            "credential_name",
            (!d.credential.trim().is_empty()).then(|| lit(&reference(&d.credential))),
        ),
    ])
}

fn set(job: &str, name: &str, value: Option<&str>) -> String {
    match value {
        Some(v) => format!("DBMS_SCHEDULER.SET_ATTRIBUTE({job}, '{name}', {v});"),
        None => format!("DBMS_SCHEDULER.SET_ATTRIBUTE_NULL({job}, '{name}');"),
    }
}

/// 设置参数的语句。optional 表示参数由程序声明，空的用程序里的默认值。
fn arguments(
    job: &str,
    old: &[JobArg],
    new: &[JobArg],
    reset: bool,
    optional: bool,
) -> Vec<String> {
    new.iter()
        .filter(|a| {
            let same = old
                .iter()
                .find(|o| o.position == a.position)
                .is_some_and(|o| o.value == a.value && o.opaque == a.opaque);
            // 不是文本的值写不回去。
            !a.opaque && (reset || !same) && !(optional && a.value.is_empty())
        })
        .map(|a| {
            format!(
                "DBMS_SCHEDULER.SET_JOB_ARGUMENT_VALUE({job}, {}, {});",
                a.position,
                lit(&a.value)
            )
        })
        .collect()
}

/// 清掉不再使用的参数值。换动作、改参数个数时 Oracle 会留着原来的值，之后换成程序就会盖住程序的默认值。
fn clear_arguments(
    job: &str,
    old: &[JobArg],
    new: &[JobArg],
    reset: bool,
    optional: bool,
) -> Vec<String> {
    old.iter()
        .filter(|o| {
            new.iter()
                .find(|a| a.position == o.position)
                .is_none_or(|a| optional && !a.opaque && a.value.is_empty())
        })
        .filter_map(|o| {
            let call = format!(
                "DBMS_SCHEDULER.RESET_JOB_ARGUMENT_VALUE({job}, {});",
                o.position
            );
            if !o.value.is_empty() || o.opaque {
                Some(call)
            } else if reset {
                // 空的可能是没有设置，也可能设成了 NULL，没有设置时重置会报 ORA-27473。
                Some(format!(
                    "BEGIN {call} EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -27473 THEN RAISE; END IF; END;"
                ))
            } else {
                None
            }
        })
        .collect()
}

fn block(lines: &[String]) -> String {
    let mut out = String::from("BEGIN\n");
    for l in lines {
        // 作业内容的字面量可能有多行，只缩进第一行。
        out.push_str("  ");
        out.push_str(l);
        out.push('\n');
    }
    out + "END;"
}

/// 新建作业的语句。
pub fn create(d: &JobDef) -> R<String> {
    if let Some(a) = &d.agent {
        return agent::create(d, a);
    }
    check(d)?;
    let job = target(&d.owner, &d.name)?;
    let mut p = vec![("job_name", job.clone())];
    if d.program.trim().is_empty() {
        p.push(("job_type", lit(d.job_type.trim())));
        p.push(("job_action", lit(&d.action)));
        if !d.args.is_empty() {
            p.push(("number_of_arguments", d.args.len().to_string()));
        }
    } else {
        p.push(("program_name", lit(&reference(&d.program))));
    }
    if d.schedule.trim().is_empty() {
        if !d.start.trim().is_empty() {
            p.push(("start_date", time(&d.start)));
        }
        if !d.event_queue.trim().is_empty() {
            p.push(("event_condition", lit(&d.event_condition)));
            p.push(("queue_spec", lit(d.event_queue.trim())));
        } else if !d.repeat.trim().is_empty() {
            p.push(("repeat_interval", lit(d.repeat.trim())));
        }
        if !d.end.trim().is_empty() {
            p.push(("end_date", time(&d.end)));
        }
    } else {
        p.push(("schedule_name", lit(&reference(&d.schedule))));
    }
    if !d.job_class.trim().is_empty() {
        p.push(("job_class", lit(&reference(&d.job_class))));
    }
    p.push(("enabled", "FALSE".into()));
    p.push(("auto_drop", boolean(d.auto_drop)));
    if !d.comments.is_empty() {
        p.push(("comments", lit(&d.comments)));
    }
    let params: Vec<String> = p.iter().map(|(k, v)| format!("    {k} => {v}")).collect();
    let mut lines = vec![format!(
        "DBMS_SCHEDULER.CREATE_JOB(\n{});",
        params.join(",\n")
    )];

    // 和刚建好的作业一样的属性不用再设置。
    let defaults = extras(&JobDef {
        priority: 3,
        ..JobDef::default()
    })?;
    let mut rest: Vec<String> = extras(d)?
        .iter()
        .zip(&defaults)
        .filter(|(a, b)| a != b)
        .map(|((k, v), _)| set(&job, k, v.as_deref()))
        .collect();
    let optional = !d.program.trim().is_empty();
    rest.extend(arguments(&job, &[], &d.args, true, optional));
    if d.enabled {
        rest.push(format!("DBMS_SCHEDULER.ENABLE({job});"));
    }
    if !rest.is_empty() {
        // 后面的设置出错时不留下一个没建完的作业。
        lines.push("BEGIN".into());
        lines.extend(rest.into_iter().map(|l| format!("  {l}")));
        lines.push("EXCEPTION WHEN OTHERS THEN".into());
        lines.push(format!("  DBMS_SCHEDULER.DROP_JOB({job}, force => TRUE);"));
        lines.push("  RAISE;".into());
        lines.push("END;".into());
    }
    Ok(block(&lines))
}

/// 修改作业的语句，没有修改时为 None。先停用再改，全部改好后才启用，中途出错时作业保持停用。
pub fn alter(old: &JobDef, new: &JobDef) -> R<Option<String>> {
    if let (Some(oa), Some(na)) = (&old.agent, &new.agent) {
        return agent::alter((old, oa), (new, na));
    }
    if (old.owner.trim(), old.name.trim()) != (new.owner.trim(), new.name.trim()) {
        return Err(msg!("err.job.rename", "作业不能改名，也不能换模式"));
    }
    if old == new {
        return Ok(None);
    }
    check(new)?;
    let was_opaque = |p: u32| old.args.iter().any(|o| o.position == p && o.opaque);
    if let Some(a) = new
        .args
        .iter()
        .find(|a| a.opaque && !was_opaque(a.position))
    {
        return Err(msg!(
            "err.job.argMoved",
            "第 {position} 个参数不是文本，不能换位置",
            position = a.position
        ));
    }
    let job = target(&new.owner, &new.name)?;
    let mut lines: Vec<String> = Vec::new();
    let mut put = |name: &str, value: Option<String>| lines.push(set(&job, name, value.as_deref()));

    let changed = |a: &str, b: &str| a.trim() != b.trim();
    let mut reset = false;
    // 自己的内容和程序、自己的时间和命名的计划、重复间隔和事件都只能有一种，
    // 换成另一种之前要先清掉原来的，不清会报 ORA-27488。
    if new.program.trim().is_empty() {
        let was_program = !old.program.trim().is_empty();
        let typed = changed(&old.job_type, &new.job_type) || was_program;
        if was_program {
            put("program_name", None);
        }
        if typed {
            put("job_type", Some(lit(new.job_type.trim())));
        }
        if typed || old.action != new.action {
            put("job_action", Some(lit(&new.action)));
        }
        if typed || old.args.len() != new.args.len() {
            put("number_of_arguments", Some(new.args.len().to_string()));
            reset = true;
        }
    } else if changed(&old.program, &new.program) {
        if old.program.trim().is_empty() {
            for name in ["number_of_arguments", "job_action", "job_type"] {
                put(name, None);
            }
        }
        put("program_name", Some(lit(&reference(&new.program))));
        reset = true;
    }

    let was_event = !old.event_queue.trim().is_empty();
    if !new.schedule.trim().is_empty() {
        if changed(&old.schedule, &new.schedule) {
            if old.schedule.trim().is_empty() {
                for (name, set) in [
                    ("event_spec", was_event),
                    (
                        "repeat_interval",
                        !was_event && !old.repeat.trim().is_empty(),
                    ),
                    ("start_date", !old.start.trim().is_empty()),
                    ("end_date", !old.end.trim().is_empty()),
                ] {
                    if set {
                        put(name, None);
                    }
                }
            }
            put("schedule_name", Some(lit(&reference(&new.schedule))));
        }
    } else {
        // 从命名的计划换过来时，时间要全部重新设置。
        let all = !old.schedule.trim().is_empty();
        let event = !new.event_queue.trim().is_empty();
        if all {
            put("schedule_name", None);
        } else if was_event && !event {
            put("event_spec", None);
        } else if event && !was_event && !old.repeat.trim().is_empty() {
            put("repeat_interval", None);
        }
        if event {
            if all
                || !was_event
                || changed(&old.event_queue, &new.event_queue)
                || old.event_condition != new.event_condition
            {
                put(
                    "event_spec",
                    Some(format!(
                        "{}, {}",
                        lit(&new.event_condition),
                        lit(new.event_queue.trim())
                    )),
                );
            }
        } else if all || was_event || changed(&old.repeat, &new.repeat) {
            let v = new.repeat.trim();
            put("repeat_interval", (!v.is_empty()).then(|| lit(v)));
        }
        for (name, a, b) in [
            ("start_date", &old.start, &new.start),
            ("end_date", &old.end, &new.end),
        ] {
            if changed(a, b) || all && !b.trim().is_empty() {
                put(name, (!b.trim().is_empty()).then(|| time(b)));
            }
        }
    }

    if changed(&old.job_class, &new.job_class) && !new.job_class.trim().is_empty() {
        put("job_class", Some(lit(&reference(&new.job_class))));
    }
    if old.auto_drop != new.auto_drop {
        put("auto_drop", Some(boolean(new.auto_drop)));
    }
    if old.comments != new.comments {
        let v = &new.comments;
        put("comments", (!v.is_empty()).then(|| lit(v)));
    }
    for (a, b) in extras(old)?.iter().zip(extras(new)?) {
        if *a != b {
            put(b.0, b.1);
        }
    }
    let optional = !new.program.trim().is_empty();
    lines.extend(arguments(&job, &old.args, &new.args, reset, optional));
    let clear = clear_arguments(&job, &old.args, &new.args, reset, optional);
    lines.splice(0..0, clear);

    if !lines.is_empty() && old.enabled {
        lines.insert(0, format!("DBMS_SCHEDULER.DISABLE({job});"));
    }
    if new.enabled && (!lines.is_empty() || !old.enabled) {
        lines.push(format!("DBMS_SCHEDULER.ENABLE({job});"));
    } else if lines.is_empty() && old.enabled {
        lines.push(format!("DBMS_SCHEDULER.DISABLE({job});"));
    }
    Ok((!lines.is_empty()).then(|| block(&lines)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> JobDef {
        JobDef {
            owner: "S".into(),
            name: "J".into(),
            enabled: true,
            job_type: "PLSQL_BLOCK".into(),
            action: "BEGIN\n  p('it''s');\nEND;".into(),
            repeat: "FREQ=DAILY".into(),
            priority: 3,
            logging: "RUNS".into(),
            ..Default::default()
        }
    }

    #[test]
    fn creates() {
        assert_eq!(
            create(&job()).unwrap(),
            "BEGIN\n  DBMS_SCHEDULER.CREATE_JOB(\n    job_name => '\"S\".\"J\"',\n    job_type => 'PLSQL_BLOCK',\n    \
             job_action => 'BEGIN\n  p(''it''''s'');\nEND;',\n    repeat_interval => 'FREQ=DAILY',\n    enabled => FALSE,\n    \
             auto_drop => FALSE);\n  BEGIN\n    DBMS_SCHEDULER.ENABLE('\"S\".\"J\"');\n  EXCEPTION WHEN OTHERS THEN\n    \
             DBMS_SCHEDULER.DROP_JOB('\"S\".\"J\"', force => TRUE);\n    RAISE;\n  END;\nEND;"
        );
        let d = JobDef {
            program: "S.p".into(),
            schedule: "\"S\".\"x.y\"".into(),
            max_runs: 5,
            max_duration: 60,
            args: vec![JobArg {
                position: 1,
                value: "a'b".into(),
                ..Default::default()
            }],
            enabled: false,
            ..job()
        };
        let sql = create(&d).unwrap();
        for s in [
            "program_name => '\"S\".\"p\"'",
            "schedule_name => '\"S\".\"x.y\"'",
            "'max_runs', 5)",
            "'max_run_duration', NUMTODSINTERVAL(60, 'SECOND'))",
            "SET_JOB_ARGUMENT_VALUE('\"S\".\"J\"', 1, 'a''b')",
        ] {
            assert!(sql.contains(s), "{s}\n{sql}");
        }
        assert!(!sql.contains("job_action") && !sql.contains("ENABLE("));
        for bad in [
            JobDef {
                name: " ".into(),
                ..job()
            },
            JobDef {
                action: String::new(),
                ..job()
            },
            JobDef {
                priority: 9,
                ..job()
            },
            JobDef {
                logging: "x".into(),
                ..job()
            },
        ] {
            assert!(create(&bad).is_err());
        }
    }

    #[test]
    fn alters() {
        let old = job();
        assert_eq!(alter(&old, &old).unwrap(), None);
        let off = JobDef {
            enabled: false,
            ..old.clone()
        };
        let one = |call: &str| {
            Some(format!(
                "BEGIN\n  DBMS_SCHEDULER.{call}('\"S\".\"J\"');\nEND;"
            ))
        };
        assert_eq!(alter(&old, &off).unwrap(), one("DISABLE"));
        assert_eq!(alter(&off, &old).unwrap(), one("ENABLE"));
        let new = JobDef {
            repeat: String::new(),
            start: "2030-01-01 00:00:00 +08:00".into(),
            comments: "x".into(),
            max_failures: 2,
            ..old.clone()
        };
        assert_eq!(
            alter(&old, &new).unwrap().unwrap(),
            "BEGIN\n  DBMS_SCHEDULER.DISABLE('\"S\".\"J\"');\n  \
             DBMS_SCHEDULER.SET_ATTRIBUTE_NULL('\"S\".\"J\"', 'repeat_interval');\n  \
             DBMS_SCHEDULER.SET_ATTRIBUTE('\"S\".\"J\"', 'start_date', TO_TIMESTAMP_TZ('2030-01-01 00:00:00 +08:00', 'YYYY-MM-DD HH24:MI:SS TZR'));\n  \
             DBMS_SCHEDULER.SET_ATTRIBUTE('\"S\".\"J\"', 'comments', 'x');\n  \
             DBMS_SCHEDULER.SET_ATTRIBUTE('\"S\".\"J\"', 'max_failures', 2);\n  \
             DBMS_SCHEDULER.ENABLE('\"S\".\"J\"');\nEND;"
        );
        // 换成程序和命名的计划，再换回来，都要先清掉另一种。
        let named = JobDef {
            job_type: String::new(),
            action: String::new(),
            repeat: String::new(),
            program: "S.P".into(),
            schedule: "S.C".into(),
            ..old.clone()
        };
        let names = |a: &JobDef, b: &JobDef| -> Vec<String> {
            let sql = alter(a, b).unwrap().unwrap();
            sql.lines()
                .filter_map(|l| {
                    let null = l.contains("SET_ATTRIBUTE_NULL");
                    let name = l.split("'\"S\".\"J\"', '").nth(1)?.split('\'').next()?;
                    Some(format!("{}{name}", if null { "-" } else { "" }))
                })
                .collect()
        };
        assert_eq!(
            names(&old, &named),
            [
                "-number_of_arguments",
                "-job_action",
                "-job_type",
                "program_name",
                "-repeat_interval",
                "schedule_name",
            ]
        );
        assert_eq!(
            names(&named, &old),
            [
                "-program_name",
                "job_type",
                "job_action",
                "number_of_arguments",
                "-schedule_name",
                "repeat_interval",
            ]
        );
        // 不再使用的参数值要清掉，空的不确定有没有设置过。
        let arg = |position, value: &str| JobArg {
            position,
            value: value.into(),
            ..Default::default()
        };
        let called = JobDef {
            args: vec![arg(1, "a"), arg(2, "b"), arg(3, "")],
            ..old.clone()
        };
        let sql = alter(
            &called,
            &JobDef {
                args: vec![arg(1, "a"), arg(2, "")],
                ..named.clone()
            },
        )
        .unwrap()
        .unwrap();
        let args: Vec<&str> = sql
            .lines()
            .filter(|l| l.contains("ARGUMENT_VALUE"))
            .collect();
        assert_eq!(
            args,
            [
                "  DBMS_SCHEDULER.RESET_JOB_ARGUMENT_VALUE('\"S\".\"J\"', 2);",
                "  BEGIN DBMS_SCHEDULER.RESET_JOB_ARGUMENT_VALUE('\"S\".\"J\"', 3); \
                 EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -27473 THEN RAISE; END IF; END;",
                "  DBMS_SCHEDULER.SET_JOB_ARGUMENT_VALUE('\"S\".\"J\"', 1, 'a');",
            ]
        );
        // 不是文本的参数留在原来的位置，换了位置时不能保存。
        let number = JobArg {
            opaque: true,
            ..arg(2, "")
        };
        let typed = JobDef {
            args: vec![arg(1, "a"), number.clone()],
            ..old.clone()
        };
        let sql = alter(
            &typed,
            &JobDef {
                args: vec![arg(1, "a"), number.clone(), arg(3, "c")],
                ..old.clone()
            },
        )
        .unwrap()
        .unwrap();
        assert!(!sql.contains("', 2, ") && !sql.contains("RESET_"), "{sql}");
        assert!(
            alter(
                &typed,
                &JobDef {
                    args: vec![JobArg {
                        position: 1,
                        ..number
                    }],
                    ..old.clone()
                }
            )
            .is_err()
        );
        let event = JobDef {
            repeat: String::new(),
            event_queue: "S.Q".into(),
            event_condition: "1 = 1".into(),
            ..old.clone()
        };
        assert_eq!(names(&old, &event), ["-repeat_interval", "event_spec"]);
        assert_eq!(names(&event, &old), ["-event_spec", "repeat_interval"]);
        assert!(
            alter(
                &old,
                &JobDef {
                    name: "K".into(),
                    ..old.clone()
                }
            )
            .is_err()
        );
        assert!(
            op(DbKind::Oracle, "S", "J", JobOp::Run)
                .unwrap()
                .contains("RUN_JOB('\"S\".\"J\"', use_current_session => FALSE)")
        );
    }
}
