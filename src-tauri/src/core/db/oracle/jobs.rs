//! `DBMS_SCHEDULER` 作业。能查数据字典时列出全部作业（包括 SYS 的），否则只有自己的和有权限的。

use super::SYSTEM_SCHEMAS;
use super::client::{Conn, Result};
use super::meta::{num, text, yes};
use crate::core::db::DbKind;
use crate::core::sql::job::{
    JobArg, JobDef, JobDetail, JobInfo, JobItem, JobRun, JobStatus, TIME_FORMAT,
};

/// 运行记录最多读多少条。
const MAX_RUNS: u32 = 200;

/// `模式.名称`，有小写或特殊字符时加引号。
fn joined(owner: &str, name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let plain = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_uppercase())
            && s.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_$#".contains(&b))
    };
    if owner.is_empty() {
        name.into()
    } else if plain(owner) && plain(name) {
        format!("{owner}.{name}")
    } else {
        DbKind::Oracle.qualified(owner, "", name)
    }
}

pub fn info(c: &Conn) -> Result<JobInfo> {
    let user = c.query(
        "SELECT SYS_CONTEXT('USERENV', 'SESSION_USER') FROM dual",
        &[],
    )?;
    let names = |sql: &str| -> Result<Vec<String>> {
        Ok(c.query(sql, &[])?
            .iter()
            .map(|r| joined(&text(r, 0), &text(r, 1)))
            .collect())
    };
    Ok(JobInfo {
        user: user.first().map(|r| text(r, 0)).unwrap_or_default(),
        types: [
            "PLSQL_BLOCK",
            "STORED_PROCEDURE",
            "SQL_SCRIPT",
            "EXTERNAL_SCRIPT",
            "BACKUP_SCRIPT",
            "EXECUTABLE",
            "CHAIN",
        ]
        .map(String::from)
        .to_vec(),
        programs: names(
            "SELECT owner, program_name FROM all_scheduler_programs ORDER BY owner, program_name",
        )?,
        schedules: names(
            "SELECT owner, schedule_name FROM all_scheduler_schedules \
             UNION ALL SELECT 'SYS', window_name FROM all_scheduler_windows \
             UNION ALL SELECT 'SYS', window_group_name FROM all_scheduler_window_groups ORDER BY 1, 2",
        )?,
        classes: names("SELECT 'SYS', job_class_name FROM all_scheduler_job_classes ORDER BY 2")?,
        credentials: names(
            "SELECT owner, credential_name FROM all_credentials ORDER BY owner, credential_name",
        )?,
        ..Default::default()
    })
}

/// 作业视图的前缀：能读 DBA_ 视图时用它，ALL_ 视图里没有 SYS 的作业。
fn view(c: &Conn) -> &'static str {
    match c.query("SELECT 1 FROM dba_scheduler_jobs WHERE ROWNUM = 1", &[]) {
        Ok(_) => "dba",
        Err(_) => "all",
    }
}

pub fn list(c: &Conn) -> Result<Vec<JobItem>> {
    let view = view(c);
    Ok(c.query(
        &format!(
            "SELECT owner, job_name, enabled, state, TO_CHAR(last_start_date, '{TIME_FORMAT}'), \
             CASE WHEN enabled = 'TRUE' THEN TO_CHAR(next_run_date, '{TIME_FORMAT}') END, run_count, failure_count \
             FROM {view}_scheduler_jobs WHERE job_subname IS NULL ORDER BY owner, job_name"
        ),
        &[],
    )?
    .iter()
    .map(|r| {
        let owner = text(r, 0);
        JobItem {
            system: SYSTEM_SCHEMAS.contains(&owner.as_str()) && owner != "SYSTEM",
            owner,
            name: text(r, 1),
            enabled: text(r, 2) == "TRUE",
            state: text(r, 3),
            last_start: text(r, 4),
            next_run: text(r, 5),
            runs: num(r, 6).unwrap_or(0),
            failures: num(r, 7).unwrap_or(0),
        }
    })
    .collect())
}

pub fn load(c: &Conn, owner: &str, name: &str) -> Result<Option<JobDetail>> {
    let view = view(c);
    let seconds = |col: &str| {
        format!(
            "EXTRACT(DAY FROM {col}) * 86400 + EXTRACT(HOUR FROM {col}) * 3600 \
             + EXTRACT(MINUTE FROM {col}) * 60 + EXTRACT(SECOND FROM {col})"
        )
    };
    let rows = c.query(
        &format!(
            "SELECT enabled, comments, job_type, job_action, program_owner, program_name, \
                    schedule_owner, schedule_name, schedule_type, \
                    TO_CHAR(start_date, '{TIME_FORMAT}'), repeat_interval, TO_CHAR(end_date, '{TIME_FORMAT}'), \
                    event_condition, event_queue_owner, event_queue_name, event_queue_agent, \
                    file_watcher_owner, file_watcher_name, job_class, auto_drop, restartable, job_priority, \
                    max_runs, max_failures, {}, logging_level, credential_owner, credential_name, \
                    state, job_creator, TO_CHAR(last_start_date, '{TIME_FORMAT}'), TO_CHAR(last_run_duration), \
                    CASE WHEN enabled = 'TRUE' THEN TO_CHAR(next_run_date, '{TIME_FORMAT}') END, run_count, failure_count, \
                    number_of_arguments \
             FROM {view}_scheduler_jobs WHERE owner = :1 AND job_name = :2 AND job_subname IS NULL",
            seconds("max_run_duration")
        ),
        &[owner, name],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let is = |i| text(r, i) == "TRUE";
    let count = |i| num(r, i).unwrap_or(0);
    let program = joined(&text(r, 4), &text(r, 5));
    let schedule = joined(&text(r, 6), &text(r, 7));
    let named = !schedule.is_empty();
    // 用命名的计划时，视图里显示的是计划的时间，不是作业自己的。
    let own = |i| if named { String::new() } else { text(r, i) };
    let watcher = joined(&text(r, 16), &text(r, 17));
    let event_queue = if named {
        String::new()
    } else if !watcher.is_empty() {
        watcher
    } else {
        let queue = joined(&text(r, 13), &text(r, 14));
        match text(r, 15) {
            a if a.is_empty() || queue.is_empty() => queue,
            a => format!("{queue}, {a}"),
        }
    };
    // 文本参数的 ANYDATA_VALUE 也有值，要看里面的类型。
    let mut args: Vec<JobArg> = c
        .query(
            &format!(
                "SELECT a.argument_position, a.argument_name, a.value, \
             CASE WHEN a.anydata_value IS NULL THEN 'N' \
                  WHEN a.anydata_value.GetTypeName() = 'SYS.VARCHAR2' THEN 'N' ELSE 'Y' END \
             FROM {view}_scheduler_job_args a WHERE a.owner = :1 AND a.job_name = :2 ORDER BY a.argument_position"
            ),
            &[owner, name],
        )?
        .iter()
        .map(|r| JobArg {
            position: num(r, 0).unwrap_or(0) as u32,
            name: text(r, 1),
            value: text(r, 2),
            opaque: yes(r, 3),
        })
        .collect();
    // 没有设置过值的参数不在视图里，换过动作的作业还留着已经用不到的，都以声明的为准。
    let inline = program.is_empty();
    let declared: Vec<(u32, String)> = if inline {
        (1..=count(35) as u32).map(|p| (p, String::new())).collect()
    } else {
        c.query(
            &format!(
                "SELECT argument_position, argument_name FROM {view}_scheduler_program_args \
                 WHERE owner = :1 AND program_name = :2"
            ),
            &[&text(r, 4), &text(r, 5)],
        )?
        .iter()
        .map(|r| (num(r, 0).unwrap_or(0) as u32, text(r, 1)))
        .collect()
    };
    // 看不到程序的声明时保留已经设置的。
    if inline || !declared.is_empty() {
        args.retain(|a| declared.iter().any(|(p, _)| *p == a.position));
    }
    for (position, name) in declared {
        if !args.iter().any(|a| a.position == position) {
            args.push(JobArg {
                position,
                name,
                ..Default::default()
            });
        }
    }
    args.sort_by_key(|a| a.position);
    Ok(Some(JobDetail {
        def: JobDef {
            owner: owner.into(),
            name: name.into(),
            enabled: is(0),
            comments: text(r, 1),
            job_type: if inline { text(r, 2) } else { String::new() },
            action: if inline { text(r, 3) } else { String::new() },
            program,
            args,
            schedule,
            start: own(9),
            repeat: own(10),
            end: own(11),
            event_condition: own(12),
            event_queue,
            job_class: joined("SYS", &text(r, 18)),
            auto_drop: is(19),
            restartable: is(20),
            priority: num(r, 21).unwrap_or(3) as u32,
            max_runs: count(22),
            max_failures: count(23),
            max_duration: count(24),
            logging: text(r, 25),
            credential: joined(&text(r, 26), &text(r, 27)),
            agent: None,
        },
        status: JobStatus {
            schedule_type: text(r, 8),
            state: text(r, 28),
            creator: text(r, 29),
            last_start: text(r, 30),
            last_duration: text(r, 31),
            next_run: text(r, 32),
            runs: count(33),
            failures: count(34),
        },
    }))
}

/// 正在运行的，以及最近的运行记录，新的在前。
pub fn runs(c: &Conn, owner: &str, name: &str) -> Result<Vec<JobRun>> {
    let view = view(c);
    let mut rows = c.query(
        &format!(
            "SELECT log_id, 'RUNNING', 0, '', TO_CHAR(elapsed_time), TO_CHAR(cpu_used), '', '' \
         FROM {view}_scheduler_running_jobs WHERE owner = :1 AND job_name = :2"
        ),
        &[owner, name],
    )?;
    rows.extend(c.query(
        &format!(
            "SELECT * FROM (SELECT log_id, status, error#, TO_CHAR(actual_start_date, '{TIME_FORMAT}'), \
             TO_CHAR(run_duration), TO_CHAR(cpu_used), additional_info, output \
             FROM {view}_scheduler_job_run_details WHERE owner = :1 AND job_name = :2 ORDER BY log_id DESC) \
             WHERE ROWNUM <= {MAX_RUNS}"
        ),
        &[owner, name],
    )?);
    Ok(rows
        .iter()
        .map(|r| JobRun {
            id: text(r, 0),
            status: text(r, 1),
            error: text(r, 2).parse().unwrap_or(0),
            start: text(r, 3),
            duration: text(r, 4),
            cpu: text(r, 5),
            info: text(r, 6),
            output: text(r, 7),
            step: String::new(),
        })
        .collect())
}
