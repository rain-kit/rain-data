//! SQL Server 代理的作业，都在 msdb 里。Express 版和 Azure SQL Database 没有代理。

use super::meta::{lit, num, text, yes};
use super::*;
use crate::core::sql::job::{AgentDef, AgentSchedule, AgentStep, JobDef, JobStatus};

/// 运行记录最多读多少条。
const MAX_RUNS: u32 = 200;

/// 需要的 msdb 角色。
const ROLE: &str = "SQLAgentReaderRole (msdb)";

/// msdb 里的日期（YYYYMMDD）和时间（HHMMSS）两个整数写成 `YYYY-MM-DD HH:MM:SS`，0 表示没有。
fn stamp(date: Option<u64>, time: Option<u64>) -> String {
    match date {
        Some(d) if d > 0 => {
            let t = time.unwrap_or(0);
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                d / 10000,
                d / 100 % 100,
                d % 100,
                t / 10000,
                t / 100 % 100,
                t % 100
            )
        }
        _ => String::new(),
    }
}

/// 用时（HHMMSS，小时可以超过两位）。
fn duration(v: Option<u64>) -> String {
    v.map(|t| format!("{:02}:{:02}:{:02}", t / 10000, t / 100 % 100, t % 100))
        .unwrap_or_default()
}

fn outcome(v: Option<u64>) -> &'static str {
    match v {
        Some(0) => "FAILED",
        Some(1) => "SUCCEEDED",
        Some(2) => "RETRY",
        Some(3) => "STOPPED",
        Some(4) => "RUNNING",
        _ => "",
    }
}

/// 作业的状态：正在运行、停用，或等待下次运行。
fn state(running: bool, enabled: bool, next: &str) -> String {
    if running {
        "RUNNING"
    } else if !enabled {
        "DISABLED"
    } else if next.is_empty() {
        "IDLE"
    } else {
        "SCHEDULED"
    }
    .into()
}

/// 作业（别名 j）最近一次代理启动以来的活动、下次运行时间，以及最近一次的结果。
const ACTIVITY: &str = "OUTER APPLY (SELECT TOP (1) a.start_execution_date, a.stop_execution_date, \
     a.next_scheduled_run_date FROM msdb.dbo.sysjobactivity a WHERE a.job_id = j.job_id \
     ORDER BY a.session_id DESC) a \
     OUTER APPLY (SELECT TOP (1) h.run_date, h.run_time, h.run_duration FROM msdb.dbo.sysjobhistory h \
     WHERE h.job_id = j.job_id AND h.step_id = 0 ORDER BY h.instance_id DESC) h \
     OUTER APPLY (SELECT COUNT(*) AS runs, SUM(CASE WHEN c.run_status = 0 THEN 1 ELSE 0 END) AS failures \
     FROM msdb.dbo.sysjobhistory c WHERE c.job_id = j.job_id AND c.step_id = 0) c";

impl MssqlSession {
    pub(super) fn no_agent(&self) -> bool {
        self.server.azure || self.server.express
    }

    pub(super) async fn load_job_info(&mut self) -> DbResult<JobInfo> {
        if self.no_agent() {
            return Err(
                DbError::new(format!("SQL Server Agent: {}", self.server.edition)).because(msg!(
                    "err.mssql.noAgent",
                    "这个版本的 SQL Server 没有代理，不能使用定时作业"
                )),
            );
        }
        let names = |rows: Vec<Row>| -> Vec<String> { rows.iter().map(|r| text(r, 0)).collect() };
        let user = names(self.rows("SELECT SUSER_SNAME()").await?);
        let types = self
            .rows("SELECT subsystem FROM msdb.dbo.syssubsystems ORDER BY subsystem_id")
            .await;
        let categories = need(
            self.rows(
                "SELECT name FROM msdb.dbo.syscategories WHERE category_class = 1 AND category_type = 1 ORDER BY name",
            )
            .await,
        )?;
        let owners = self
            .rows(
                "SELECT name FROM sys.server_principals WHERE type IN ('S', 'U', 'E') AND name NOT LIKE N'##%' ORDER BY name",
            )
            .await?;
        let proxies = self
            .rows("SELECT name FROM msdb.dbo.sysproxies ORDER BY name")
            .await;
        let schedules = self
            .rows("SELECT DISTINCT name FROM msdb.dbo.sysschedules ORDER BY name")
            .await;
        // 服务有没有启动，没有权限查看时不提示。
        let stopped = self
            .rows(
                "SELECT 1 FROM sys.dm_server_services WHERE servicename LIKE N'SQL Server Agent%' AND status <> 4",
            )
            .await
            .is_ok_and(|r| !r.is_empty());
        let optional = |r: DbResult<Vec<Row>>| r.map(names).unwrap_or_default();
        let mut types = optional(types);
        if types.is_empty() {
            types = ["TSQL", "CmdExec", "PowerShell"].map(String::from).to_vec();
        }
        Ok(JobInfo {
            user: user.into_iter().next().unwrap_or_default(),
            types,
            classes: names(categories),
            schedules: optional(schedules),
            credentials: optional(proxies),
            agent: true,
            stopped,
            owners: names(owners),
            databases: self.database_names().await?,
            ..Default::default()
        })
    }

    pub(super) async fn load_jobs(&mut self) -> DbResult<Vec<JobItem>> {
        let rows = self
            .rows(&format!(
                "SELECT SUSER_SNAME(j.owner_sid), j.name, j.enabled, \
                 CASE WHEN a.start_execution_date IS NOT NULL AND a.stop_execution_date IS NULL THEN 1 ELSE 0 END, \
                 CONVERT(varchar(19), a.start_execution_date, 120), CONVERT(varchar(19), a.next_scheduled_run_date, 120), \
                 h.run_date, h.run_time, c.runs, c.failures FROM msdb.dbo.sysjobs j {ACTIVITY} ORDER BY j.name"
            ))
            .await;
        Ok(need(rows)?
            .iter()
            .map(|r| {
                let (enabled, next) = (yes(r, 2), text(r, 5));
                JobItem {
                    owner: text(r, 0),
                    name: text(r, 1),
                    enabled,
                    state: state(yes(r, 3), enabled, &next),
                    last_start: match text(r, 4) {
                        s if s.is_empty() => stamp(num(r, 6), num(r, 7)),
                        s => s,
                    },
                    next_run: if enabled { next } else { String::new() },
                    runs: num(r, 8).unwrap_or(0),
                    failures: num(r, 9).unwrap_or(0),
                    system: false,
                }
            })
            .collect())
    }

    pub(super) async fn load_job(&mut self, name: &str) -> DbResult<Option<JobDetail>> {
        let filter = format!("j.name = {}", lit(name));
        let rows = self
            .rows(&format!(
                "SELECT SUSER_SNAME(j.owner_sid), j.enabled, j.description, g.name, j.start_step_id, \
                 CASE WHEN a.start_execution_date IS NOT NULL AND a.stop_execution_date IS NULL THEN 1 ELSE 0 END, \
                 CONVERT(varchar(19), a.start_execution_date, 120), CONVERT(varchar(19), a.next_scheduled_run_date, 120), \
                 h.run_date, h.run_time, h.run_duration, c.runs, c.failures FROM msdb.dbo.sysjobs j \
                 LEFT JOIN msdb.dbo.syscategories g ON g.category_id = j.category_id {ACTIVITY} WHERE {filter}"
            ))
            .await;
        let rows = need(rows)?;
        let Some(r) = rows.first() else {
            return Ok(None);
        };
        let steps = self
            .rows(&format!(
                "SELECT s.step_name, s.subsystem, s.command, s.database_name, s.database_user_name, p.name, \
                 s.on_success_action, s.on_success_step_id, s.on_fail_action, s.on_fail_step_id, s.retry_attempts, \
                 s.retry_interval, s.output_file_name, s.flags FROM msdb.dbo.sysjobs j \
                 JOIN msdb.dbo.sysjobsteps s ON s.job_id = j.job_id \
                 LEFT JOIN msdb.dbo.sysproxies p ON p.proxy_id = s.proxy_id WHERE {filter} ORDER BY s.step_id"
            ))
            .await?;
        let schedules = self
            .rows(&format!(
                "SELECT s.schedule_id, s.name, s.enabled, s.freq_type, s.freq_interval, s.freq_subday_type, \
                 s.freq_subday_interval, s.freq_relative_interval, s.freq_recurrence_factor, s.active_start_date, \
                 s.active_end_date, s.active_start_time, s.active_end_time, \
                 (SELECT COUNT(*) - 1 FROM msdb.dbo.sysjobschedules o WHERE o.schedule_id = s.schedule_id) \
                 FROM msdb.dbo.sysjobs j JOIN msdb.dbo.sysjobschedules k ON k.job_id = j.job_id \
                 JOIN msdb.dbo.sysschedules s ON s.schedule_id = k.schedule_id WHERE {filter} ORDER BY s.schedule_id"
            ))
            .await?;
        let int = |r: &Row, i: usize| num(r, i).unwrap_or(0) as u32;
        let enabled = yes(r, 1);
        let next = text(r, 7);
        Ok(Some(JobDetail {
            status: JobStatus {
                state: state(yes(r, 5), enabled, &next),
                creator: text(r, 0),
                last_start: match text(r, 6) {
                    s if s.is_empty() => stamp(num(r, 8), num(r, 9)),
                    s => s,
                },
                last_duration: duration(num(r, 10)),
                next_run: if enabled { next } else { String::new() },
                runs: num(r, 11).unwrap_or(0),
                failures: num(r, 12).unwrap_or(0),
                ..Default::default()
            },
            def: JobDef {
                owner: text(r, 0),
                name: name.into(),
                enabled,
                comments: text(r, 2),
                agent: Some(AgentDef {
                    category: text(r, 3),
                    start_step: int(r, 4),
                    steps: steps
                        .iter()
                        .map(|r| AgentStep {
                            name: text(r, 0),
                            subsystem: text(r, 1),
                            command: text(r, 2),
                            database: text(r, 3),
                            database_user: text(r, 4),
                            proxy: text(r, 5),
                            on_success: int(r, 6),
                            on_success_step: int(r, 7),
                            on_fail: int(r, 8),
                            on_fail_step: int(r, 9),
                            retries: int(r, 10),
                            retry_interval: int(r, 11),
                            output_file: text(r, 12),
                            flags: int(r, 13),
                        })
                        .collect(),
                    schedules: schedules
                        .iter()
                        .map(|r| AgentSchedule {
                            id: int(r, 0),
                            name: text(r, 1),
                            enabled: yes(r, 2),
                            freq_type: int(r, 3),
                            freq_interval: int(r, 4),
                            subday_type: int(r, 5),
                            subday_interval: int(r, 6),
                            relative_interval: int(r, 7),
                            recurrence: int(r, 8),
                            start_date: int(r, 9),
                            end_date: int(r, 10),
                            start_time: int(r, 11),
                            end_time: int(r, 12),
                            shared: int(r, 13),
                        })
                        .collect(),
                }),
                ..Default::default()
            },
        }))
    }

    /// 正在运行的，以及最近的运行记录，新的在前。每次运行的各个步骤写在它的后面。
    pub(super) async fn load_job_runs(&mut self, name: &str) -> DbResult<Vec<JobRun>> {
        let filter = format!("j.name = {}", lit(name));
        let running = self
            .rows(&format!(
                "SELECT TOP (1) a.session_id, CONVERT(varchar(19), a.start_execution_date, 120), \
                 CONVERT(varchar(8), DATEADD(second, DATEDIFF(second, a.start_execution_date, GETDATE()), 0), 108), \
                 a.stop_execution_date FROM msdb.dbo.sysjobs j JOIN msdb.dbo.sysjobactivity a ON a.job_id = j.job_id \
                 WHERE {filter} AND a.start_execution_date IS NOT NULL ORDER BY a.session_id DESC"
            ))
            .await;
        let mut out: Vec<JobRun> = need(running)?
            .iter()
            .filter(|r| text(r, 3).is_empty())
            .map(|r| JobRun {
                id: "0".into(),
                status: "RUNNING".into(),
                start: text(r, 1),
                duration: text(r, 2),
                ..Default::default()
            })
            .collect();
        let rows = self
            .rows(&format!(
                "SELECT TOP ({MAX_RUNS}) h.instance_id, h.run_status, h.sql_message_id, h.run_date, h.run_time, \
                 h.run_duration, h.message, h.step_id, h.step_name FROM msdb.dbo.sysjobs j \
                 JOIN msdb.dbo.sysjobhistory h ON h.job_id = j.job_id WHERE {filter} ORDER BY h.instance_id DESC"
            ))
            .await?;
        out.extend(rows.iter().map(|r| {
            let step = num(r, 7).unwrap_or(0);
            JobRun {
                id: text(r, 0),
                status: outcome(num(r, 1)).into(),
                error: text(r, 2).parse().unwrap_or(0),
                start: stamp(num(r, 3), num(r, 4)),
                duration: duration(num(r, 5)),
                info: text(r, 6),
                step: if step == 0 {
                    String::new()
                } else {
                    format!("{step}. {}", text(r, 8))
                },
                ..Default::default()
            }
        }));
        Ok(out)
    }
}

fn need<T>(r: DbResult<T>) -> DbResult<T> {
    users::need(r, ROLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(stamp(Some(20260102), Some(30405)), "2026-01-02 03:04:05");
        assert_eq!(stamp(Some(0), Some(0)), "");
        assert_eq!(duration(Some(1023456)), "102:34:56");
        assert_eq!(state(false, true, ""), "IDLE");
        assert_eq!(state(true, false, ""), "RUNNING");
    }
}
