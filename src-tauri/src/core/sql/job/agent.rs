//! SQL Server 代理的作业：步骤和计划，用 msdb 里的系统过程新建和修改。

use serde::{Deserialize, Serialize};

use super::{JobDef, JobOp, R};
use crate::core::db::DbKind;
use crate::core::sql::dml::text_literal;

/// 步骤结束之后做什么：1 以成功结束，2 以失败结束，3 下一步，4 转到指定的步骤。
const GO_TO: u32 = 4;

/// 代理作业特有的部分。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentDef {
    pub category: String,
    /// 从第几步开始，从 1 开始。
    pub start_step: u32,
    pub steps: Vec<AgentStep>,
    pub schedules: Vec<AgentSchedule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentStep {
    pub name: String,
    /// TSQL、CmdExec、PowerShell、SSIS 等。
    pub subsystem: String,
    pub command: String,
    /// TSQL 步骤在哪个数据库里执行，以哪个用户执行。
    pub database: String,
    pub database_user: String,
    /// 其他类型的步骤用的代理账户。
    pub proxy: String,
    pub on_success: u32,
    pub on_success_step: u32,
    pub on_fail: u32,
    pub on_fail_step: u32,
    pub retries: u32,
    /// 重试的间隔，分钟。
    pub retry_interval: u32,
    pub output_file: String,
    /// 输出文件和日志的选项，原样保留。
    pub flags: u32,
}

/// 计划。各个数字的含义和 `sp_add_schedule` 的参数一样。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSchedule {
    /// 已有计划的编号，新加的为 0。
    pub id: u32,
    pub name: String,
    pub enabled: bool,
    /// 1 一次，4 每天，8 每周，16 每月，32 每月的某个星期几，64 代理启动时，128 空闲时。
    pub freq_type: u32,
    pub freq_interval: u32,
    /// 一天之内：1 在指定的时间，2 每隔几秒，4 每隔几分钟，8 每隔几小时。
    pub subday_type: u32,
    pub subday_interval: u32,
    pub relative_interval: u32,
    pub recurrence: u32,
    /// YYYYMMDD。
    pub start_date: u32,
    pub end_date: u32,
    /// HHMMSS。
    pub start_time: u32,
    pub end_time: u32,
    /// 还有几个别的作业在用，只用于显示。
    pub shared: u32,
}

fn lit(s: &str) -> String {
    text_literal(DbKind::Mssql, s, false)
}

fn call(proc: &str, args: &[(&str, String)]) -> String {
    let args: Vec<String> = args.iter().map(|(k, v)| format!("@{k} = {v}")).collect();
    format!("EXEC msdb.dbo.{proc} {};", args.join(", "))
}

/// 几条语句放在一个事务里，任何一条出错就全部撤销。
fn script(lines: &[String]) -> String {
    format!(
        "SET XACT_ABORT ON;\nBEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        lines.join("\n")
    )
}

fn check(d: &JobDef, a: &AgentDef) -> R<()> {
    if d.name.trim().is_empty() {
        return Err(msg!("err.job.nameEmpty", "要填写作业的模式和名称"));
    }
    let count = a.steps.len() as u32;
    for s in &a.steps {
        if s.name.trim().is_empty() || s.command.trim().is_empty() {
            return Err(msg!("err.job.stepEmpty", "每个步骤都要填写名称和命令"));
        }
        let bad = |action: u32, step: u32| {
            !(1..=GO_TO).contains(&action) || (action == GO_TO && !(1..=count).contains(&step))
        };
        if bad(s.on_success, s.on_success_step) || bad(s.on_fail, s.on_fail_step) {
            return Err(msg!(
                "err.job.stepTarget",
                "步骤 {name} 要转到的步骤不存在",
                name = &s.name
            ));
        }
    }
    if count > 0 && !(1..=count).contains(&a.start_step) {
        return Err(msg!("err.job.startStep", "开始的步骤不存在"));
    }
    for s in &a.schedules {
        if s.name.trim().is_empty() {
            return Err(msg!("err.job.scheduleEmpty", "每个计划都要填写名称"));
        }
        let day = |v: u32| {
            chrono::NaiveDate::from_ymd_opt((v / 10000) as i32, v / 100 % 100, v % 100).is_some()
        };
        let time = |v: u32| v / 10000 < 24 && v / 100 % 100 < 60 && v % 100 < 60;
        let weekly = s.freq_type == 8 && s.freq_interval == 0;
        if !day(s.start_date)
            || !day(s.end_date)
            || !time(s.start_time)
            || !time(s.end_time)
            || weekly
        {
            return Err(msg!(
                "err.job.scheduleInvalid",
                "计划 {name} 的日期、时间或星期不对",
                name = &s.name
            ));
        }
    }
    Ok(())
}

fn step_args(job: &str, id: usize, s: &AgentStep, last: bool) -> Vec<(&'static str, String)> {
    let tsql = s.subsystem.eq_ignore_ascii_case("TSQL");
    // 最后一步没有下一步，写成以成功结束。
    let next = |action: u32| if last && action == 3 { 1 } else { action };
    let step = |action: u32, step: u32| if action == GO_TO { step } else { 0 };
    let mut v = vec![
        ("job_name", job.to_string()),
        ("step_id", id.to_string()),
        ("step_name", lit(s.name.trim())),
        ("subsystem", lit(&s.subsystem)),
        ("command", lit(&s.command)),
        ("on_success_action", next(s.on_success).to_string()),
        (
            "on_success_step_id",
            step(s.on_success, s.on_success_step).to_string(),
        ),
        ("on_fail_action", s.on_fail.to_string()),
        (
            "on_fail_step_id",
            step(s.on_fail, s.on_fail_step).to_string(),
        ),
        ("retry_attempts", s.retries.to_string()),
        ("retry_interval", s.retry_interval.to_string()),
        ("output_file_name", lit(s.output_file.trim())),
        ("flags", s.flags.to_string()),
    ];
    if tsql {
        v.push(("database_name", lit(s.database.trim())));
        v.push(("database_user_name", lit(s.database_user.trim())));
    } else {
        v.push(("proxy_name", lit(s.proxy.trim())));
    }
    v
}

fn schedule_args(s: &AgentSchedule) -> Vec<(&'static str, String)> {
    [
        ("enabled", s.enabled as u32),
        ("freq_type", s.freq_type),
        ("freq_interval", s.freq_interval),
        ("freq_subday_type", s.subday_type),
        ("freq_subday_interval", s.subday_interval),
        ("freq_relative_interval", s.relative_interval),
        ("freq_recurrence_factor", s.recurrence),
        ("active_start_date", s.start_date),
        ("active_end_date", s.end_date),
        ("active_start_time", s.start_time),
        ("active_end_time", s.end_time),
    ]
    .into_iter()
    .map(|(k, v)| (k, v.to_string()))
    .collect()
}

fn add_step(job: &str, id: usize, s: &AgentStep, last: bool) -> String {
    call("sp_add_jobstep", &non_empty(step_args(job, id, s, last)))
}

/// 新建时没有填的参数不写，用默认值。
fn non_empty(args: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
    args.into_iter().filter(|(_, v)| v != "N''").collect()
}

fn add_schedule(job: &str, s: &AgentSchedule) -> String {
    let mut args = vec![("job_name", job.to_string()), ("name", lit(s.name.trim()))];
    args.extend(schedule_args(s));
    call("sp_add_jobschedule", &args)
}

pub(super) fn create(d: &JobDef, a: &AgentDef) -> R<String> {
    check(d, a)?;
    let job = lit(d.name.trim());
    let mut out = vec![call(
        "sp_add_job",
        &non_empty(vec![
            ("job_name", job.clone()),
            ("enabled", (d.enabled as u32).to_string()),
            ("description", lit(&d.comments)),
            ("category_name", lit(a.category.trim())),
            ("owner_login_name", lit(d.owner.trim())),
        ]),
    )];
    for (i, s) in a.steps.iter().enumerate() {
        out.push(add_step(&job, i + 1, s, i + 1 == a.steps.len()));
    }
    if a.start_step > 1 {
        out.push(call(
            "sp_update_job",
            &[
                ("job_name", job.clone()),
                ("start_step_id", a.start_step.to_string()),
            ],
        ));
    }
    out.extend(a.schedules.iter().map(|s| add_schedule(&job, s)));
    // 不指定服务器时作业不会运行。
    out.push(call(
        "sp_add_jobserver",
        &[("job_name", job), ("server_name", lit("(local)"))],
    ));
    Ok(script(&out))
}

pub(super) fn alter(old: (&JobDef, &AgentDef), new: (&JobDef, &AgentDef)) -> R<Option<String>> {
    let ((od, oa), (nd, na)) = (old, new);
    if od == nd {
        return Ok(None);
    }
    check(nd, na)?;
    let mut out = Vec::new();
    let mut job = lit(od.name.trim());
    let mut args = Vec::new();
    if od.name.trim() != nd.name.trim() {
        args.push(("new_name", lit(nd.name.trim())));
    }
    if od.enabled != nd.enabled {
        args.push(("enabled", (nd.enabled as u32).to_string()));
    }
    if od.comments != nd.comments {
        args.push(("description", lit(&nd.comments)));
    }
    if oa.category != na.category && !na.category.trim().is_empty() {
        args.push(("category_name", lit(na.category.trim())));
    }
    if od.owner.trim() != nd.owner.trim() && !nd.owner.trim().is_empty() {
        args.push(("owner_login_name", lit(nd.owner.trim())));
    }
    if !args.is_empty() {
        args.insert(0, ("job_name", job.clone()));
        out.push(call("sp_update_job", &args));
        job = lit(nd.name.trim());
    }

    // 按位置逐步比较：多出来的从后往前删，变了的改，新的加在后面。
    let (n, m) = (oa.steps.len(), na.steps.len());
    for id in (m + 1..=n).rev() {
        out.push(call(
            "sp_delete_jobstep",
            &[("job_name", job.clone()), ("step_id", id.to_string())],
        ));
    }
    // 同一个作业里步骤不能重名：新名称还被后面的步骤占着时（如交换顺序），先把那一步改成临时的名称。
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let used = |name: &str| {
        let mut steps = oa.steps.iter().chain(&na.steps);
        steps.any(|s| same(&s.name, name))
    };
    for (i, (o, s)) in oa.steps.iter().zip(&na.steps).enumerate() {
        // 自己的名称没有变时是真的重名，留给数据库报错。
        if !same(&o.name, &s.name) && na.steps[..i].iter().any(|s| same(&s.name, &o.name)) {
            let mut name = format!("rd_step_{}", i + 1);
            while used(&name) {
                name.push('_');
            }
            out.push(call(
                "sp_update_jobstep",
                &[
                    ("job_name", job.clone()),
                    ("step_id", (i + 1).to_string()),
                    ("step_name", lit(&name)),
                ],
            ));
        }
    }
    for (i, s) in na.steps.iter().enumerate() {
        let last = i + 1 == m;
        match oa.steps.get(i) {
            // 删除步骤时，转到它的步骤会被数据库改掉；最后一步变了，原来写成结束的动作要跟着变。
            Some(o)
                if o == s
                    && (n == m
                        || (s.on_success != GO_TO
                            && s.on_fail != GO_TO
                            && !last
                            && i + 1 != n)) => {}
            Some(_) => out.push(call("sp_update_jobstep", &step_args(&job, i + 1, s, last))),
            None => out.push(add_step(&job, i + 1, s, last)),
        }
    }
    if m > 0 && oa.start_step != na.start_step {
        out.push(call(
            "sp_update_job",
            &[
                ("job_name", job.clone()),
                ("start_step_id", na.start_step.to_string()),
            ],
        ));
    }

    for o in &oa.schedules {
        match na.schedules.iter().find(|s| s.id == o.id) {
            None => out.push(call(
                "sp_detach_schedule",
                &[
                    ("job_name", job.clone()),
                    ("schedule_id", o.id.to_string()),
                    ("delete_unused_schedule", "1".into()),
                ],
            )),
            Some(s) if s != o => {
                let mut args = vec![("schedule_id", o.id.to_string())];
                if s.name.trim() != o.name.trim() {
                    args.push(("new_name", lit(s.name.trim())));
                }
                args.extend(schedule_args(s));
                out.push(call("sp_update_schedule", &args));
            }
            Some(_) => {}
        }
    }
    out.extend(
        na.schedules
            .iter()
            .filter(|s| !oa.schedules.iter().any(|o| o.id == s.id))
            .map(|s| add_schedule(&job, s)),
    );
    Ok((!out.is_empty()).then(|| script(&out)))
}

pub(super) fn op(name: &str, op: JobOp) -> R<String> {
    if name.trim().is_empty() {
        return Err(msg!("err.job.nameEmpty", "要填写作业的模式和名称"));
    }
    let job = ("job_name", lit(name.trim()));
    let enabled = |v: &str| call("sp_update_job", &[job.clone(), ("enabled", v.to_string())]);
    Ok(match op {
        JobOp::Enable => enabled("1"),
        JobOp::Disable => enabled("0"),
        JobOp::Run => call("sp_start_job", &[job]),
        JobOp::Stop | JobOp::ForceStop => call("sp_stop_job", &[job]),
        JobOp::Drop => call("sp_delete_job", &[job]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str) -> AgentStep {
        AgentStep {
            name: name.into(),
            subsystem: "TSQL".into(),
            command: "SELECT 'a'".into(),
            database: "master".into(),
            on_success: 3,
            on_fail: 2,
            ..Default::default()
        }
    }

    fn job() -> JobDef {
        JobDef {
            name: "nightly".into(),
            enabled: true,
            agent: Some(AgentDef {
                start_step: 1,
                steps: vec![step("one"), step("two")],
                schedules: vec![AgentSchedule {
                    id: 7,
                    name: "daily".into(),
                    enabled: true,
                    freq_type: 4,
                    freq_interval: 1,
                    subday_type: 1,
                    start_date: 20260101,
                    end_date: 99991231,
                    start_time: 20000,
                    end_time: 235959,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn create_job() {
        let sql = super::super::create(&job()).unwrap();
        assert!(sql.starts_with("SET XACT_ABORT ON;\nBEGIN TRANSACTION;\nEXEC msdb.dbo.sp_add_job @job_name = N'nightly', @enabled = 1;\n"));
        assert!(sql.contains("@step_id = 1, @step_name = N'one', @subsystem = N'TSQL', @command = N'SELECT ''a''', @on_success_action = 3"));
        // 最后一步没有下一步。
        assert!(sql.contains("@step_id = 2, @step_name = N'two', @subsystem = N'TSQL', @command = N'SELECT ''a''', @on_success_action = 1"));
        assert!(sql.contains("sp_add_jobschedule") && sql.contains("sp_add_jobserver"));
        assert!(sql.ends_with("COMMIT TRANSACTION;"));
    }

    #[test]
    fn alter_job() {
        let old = job();
        assert_eq!(super::super::alter(&old, &old).unwrap(), None);
        let mut new = old.clone();
        new.name = "daily".into();
        let a = new.agent.as_mut().unwrap();
        a.steps[1].command = "SELECT 2".into();
        a.schedules[0].start_time = 30000;
        let sql = super::super::alter(&old, &new).unwrap().unwrap();
        let lines: Vec<&str> = sql.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(
            lines[2],
            "EXEC msdb.dbo.sp_update_job @job_name = N'nightly', @new_name = N'daily';"
        );
        assert!(lines[3].contains("sp_update_jobstep @job_name = N'daily', @step_id = 2"));
        assert!(lines[4].contains("sp_update_schedule @schedule_id = 7"));

        let mut new = old.clone();
        new.agent.as_mut().unwrap().steps.pop();
        let sql = super::super::alter(&old, &new).unwrap().unwrap();
        // 剩下的一步变成了最后一步。
        assert!(sql.contains("sp_delete_jobstep @job_name = N'nightly', @step_id = 2;"));
        assert!(sql.contains("sp_update_jobstep @job_name = N'nightly', @step_id = 1"));
    }

    #[test]
    fn invalid() {
        let mut j = job();
        j.agent.as_mut().unwrap().steps[0].on_fail = GO_TO;
        assert_eq!(
            super::super::create(&j).unwrap_err().i18n,
            "err.job.stepTarget"
        );
        let mut j = job();
        j.agent.as_mut().unwrap().schedules[0].start_date = 20260231;
        assert_eq!(
            super::super::create(&j).unwrap_err().i18n,
            "err.job.scheduleInvalid"
        );
        assert_eq!(
            op("a'b", JobOp::Run).unwrap(),
            "EXEC msdb.dbo.sp_start_job @job_name = N'a''b';"
        );
    }
}
