//! Scheduled jobs and their runs in the hub's database (`docs/specs/scheduled-jobs.md`).
//!
//! A job is kept as its owner last gave it; each run is kept from when it fires until its job
//! is deleted, with where it stands. The Scheduled jobs integration is kept here too: whether
//! it is on, since when, and the machines ticked to run its work. A host's permission cap is
//! not here: it is the host's own config, which it reports in its facts.

use herder_protocol::{
    HostId, Need, ProjectId, Provider, RunId, RunState, Schedule, ScheduleId, ScheduleRun,
    ScheduleSpec, ScheduleTime, SessionId, Timestamp, UserId,
};
use herder_store::SqlTime;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use super::{HubStore, Result};

/// A job's columns, in the order [`schedule_from_row`] reads them.
const SCHEDULE: &str = "SELECT schedule_id, name, prompt, cron, at, timezone, project_id,
       provider, model, needs, deadline_secs, paused, created_by, created_at
     FROM schedules";

/// A run's columns, in the order [`run_from_row`] reads them.
const RUN: &str = "SELECT run_id, schedule_id, fired_at, state, host_id, session_id,
       lease_until, ended_at, message
     FROM schedule_runs";

/// Newest fire first. `fired_at` is text whose order is not the time's, so it is compared as
/// time, and runs that fired together by when they were recorded.
const NEWEST_FIRST: &str = "ORDER BY unixepoch(fired_at, 'subsec') DESC, rowid DESC";

impl HubStore {
    /// Keeps a new job; false when one with its id exists.
    pub fn add_schedule(&mut self, schedule: &Schedule) -> Result<bool> {
        let spec = &schedule.spec;
        let (cron, at) = when_columns(&spec.when);
        let added = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO schedules (schedule_id, name, prompt, cron, at, timezone,
                    project_id, provider, model, needs, deadline_secs, paused, created_by,
                    created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?
            .execute(params![
                schedule.schedule_id.as_str(),
                spec.name,
                spec.prompt,
                cron,
                at,
                spec.timezone,
                spec.project_id.as_str(),
                spec.provider.as_ref().map(Provider::as_str),
                spec.model,
                serde_json::to_string(&spec.needs)?,
                spec.deadline_secs,
                schedule.paused,
                schedule.created_by.as_str(),
                SqlTime(schedule.created_at),
            ])?;
        Ok(added == 1)
    }

    /// Replaces what a job runs and when, keeping whether it is paused and who made it;
    /// false when there is no such job.
    pub fn edit_schedule(&mut self, id: &ScheduleId, spec: &ScheduleSpec) -> Result<bool> {
        let (cron, at) = when_columns(&spec.when);
        let edited = self
            .conn
            .prepare_cached(
                "UPDATE schedules SET name = ?2, prompt = ?3, cron = ?4, at = ?5, timezone = ?6,
                    project_id = ?7, provider = ?8, model = ?9, needs = ?10, deadline_secs = ?11
                 WHERE schedule_id = ?1",
            )?
            .execute(params![
                id.as_str(),
                spec.name,
                spec.prompt,
                cron,
                at,
                spec.timezone,
                spec.project_id.as_str(),
                spec.provider.as_ref().map(Provider::as_str),
                spec.model,
                serde_json::to_string(&spec.needs)?,
                spec.deadline_secs,
            ])?;
        Ok(edited == 1)
    }

    /// Pauses or resumes a job; false when there is no such job.
    pub fn pause_schedule(&mut self, id: &ScheduleId, paused: bool) -> Result<bool> {
        let changed = self
            .conn
            .prepare_cached("UPDATE schedules SET paused = ?2 WHERE schedule_id = ?1")?
            .execute(params![id.as_str(), paused])?;
        Ok(changed == 1)
    }

    /// Deletes a job and its runs; false when there is no such job.
    pub fn delete_schedule(&mut self, id: &ScheduleId) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.prepare_cached("DELETE FROM schedule_runs WHERE schedule_id = ?1")?
            .execute([id.as_str()])?;
        let deleted = tx
            .prepare_cached("DELETE FROM schedules WHERE schedule_id = ?1")?
            .execute([id.as_str()])?;
        tx.commit()?;
        Ok(deleted == 1)
    }

    /// A job.
    pub fn schedule(&self, id: &ScheduleId) -> Result<Option<Schedule>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{SCHEDULE} WHERE schedule_id = ?1"))?
            .query_row([id.as_str()], schedule_from_row)
            .optional()?)
    }

    /// Every job, ordered by name, then id.
    pub fn schedules(&self) -> Result<Vec<Schedule>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{SCHEDULE} ORDER BY name, schedule_id"))?
            .query_map([], schedule_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Records a run, or replaces what was recorded of it; false when its job does not
    /// exist, and then nothing is recorded.
    pub fn put_run(&mut self, run: &ScheduleRun) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job: Option<u8> = tx
            .prepare_cached("SELECT 1 FROM schedules WHERE schedule_id = ?1")?
            .query_row([run.schedule_id.as_str()], |row| row.get(0))
            .optional()?;
        if job.is_none() {
            return Ok(false);
        }
        tx.prepare_cached(
            "INSERT INTO schedule_runs (run_id, schedule_id, fired_at, state, host_id,
                session_id, lease_until, ended_at, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (run_id) DO UPDATE SET schedule_id = excluded.schedule_id,
                fired_at = excluded.fired_at, state = excluded.state,
                host_id = excluded.host_id, session_id = excluded.session_id,
                lease_until = excluded.lease_until, ended_at = excluded.ended_at,
                message = excluded.message",
        )?
        .execute(params![
            run.run_id.as_str(),
            run.schedule_id.as_str(),
            SqlTime(run.fired_at),
            state_name(run.state),
            run.host_id.as_ref().map(HostId::as_str),
            run.session_id.as_ref().map(SessionId::as_str),
            run.lease_until.map(SqlTime),
            run.ended_at.map(SqlTime),
            run.message,
        ])?;
        tx.commit()?;
        Ok(true)
    }

    /// A run.
    pub fn run(&self, id: &RunId) -> Result<Option<ScheduleRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{RUN} WHERE run_id = ?1"))?
            .query_row([id.as_str()], run_from_row)
            .optional()?)
    }

    /// A job's runs, newest first.
    pub fn runs(&self, schedule: &ScheduleId) -> Result<Vec<ScheduleRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{RUN} WHERE schedule_id = ?1 {NEWEST_FIRST}"))?
            .query_map([schedule.as_str()], run_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Every run still pending or running, of every job, oldest first: what the hub's clock
    /// picks up again after a restart.
    pub fn active_runs(&self) -> Result<Vec<ScheduleRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{RUN} WHERE state IN ('pending', 'running')
                 ORDER BY unixepoch(fired_at, 'subsec'), rowid"
            ))?
            .query_map([], run_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The Scheduled jobs integration: since when it is on, `None` while off, and the
    /// machines ticked to run its work, ordered by host id.
    pub fn scheduled_jobs(&self) -> Result<(Option<Timestamp>, Vec<HostId>)> {
        let enabled_at = self
            .conn
            .prepare_cached("SELECT enabled_at FROM scheduled_jobs WHERE id = 1")?
            .query_row([], |row| row.get::<_, SqlTime>(0))
            .optional()?
            .map(|time| time.0);
        let hosts = self
            .conn
            .prepare_cached("SELECT host_id FROM scheduled_jobs_hosts ORDER BY host_id")?
            .query_map([], |row| Ok(HostId::new(row.get::<_, String>(0)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((enabled_at, hosts))
    }

    /// Turns the Scheduled jobs integration on since `enabled_at`, or off with `None`, and
    /// replaces the machines ticked to run its work with `hosts`.
    pub fn set_scheduled_jobs(
        &mut self,
        enabled_at: Option<Timestamp>,
        hosts: &[HostId],
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match enabled_at {
            Some(at) => tx
                .prepare_cached(
                    "INSERT INTO scheduled_jobs (id, enabled_at) VALUES (1, ?1)
                     ON CONFLICT (id) DO UPDATE SET enabled_at = excluded.enabled_at",
                )?
                .execute([SqlTime(at)])?,
            None => tx
                .prepare_cached("DELETE FROM scheduled_jobs")?
                .execute([])?,
        };
        tx.prepare_cached("DELETE FROM scheduled_jobs_hosts")?
            .execute([])?;
        for host in hosts {
            tx.prepare_cached("INSERT OR IGNORE INTO scheduled_jobs_hosts (host_id) VALUES (?1)")?
                .execute([host.as_str()])?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// The `cron` and `at` columns of a job's time: exactly one is set.
fn when_columns(when: &ScheduleTime) -> (Option<&str>, Option<SqlTime>) {
    match when {
        ScheduleTime::Cron(cron) => (Some(cron), None),
        ScheduleTime::At(at) => (None, Some(SqlTime(*at))),
    }
}

fn state_name(state: RunState) -> &'static str {
    match state {
        RunState::Pending => "pending",
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Failed => "failed",
        RunState::Skipped => "skipped",
        RunState::Missed => "missed",
    }
}

fn state_from_name(name: &str) -> Option<RunState> {
    Some(match name {
        "pending" => RunState::Pending,
        "running" => RunState::Running,
        "done" => RunState::Done,
        "failed" => RunState::Failed,
        "skipped" => RunState::Skipped,
        "missed" => RunState::Missed,
        _ => return None,
    })
}

fn schedule_from_row(row: &Row<'_>) -> rusqlite::Result<Schedule> {
    let cron: Option<String> = row.get(3)?;
    let at: Option<SqlTime> = row.get(4)?;
    let when = match (cron, at) {
        (Some(cron), None) => ScheduleTime::Cron(cron),
        (None, Some(at)) => ScheduleTime::At(at.0),
        // The table's check keeps exactly one of them.
        _ => {
            return Err(rusqlite::Error::InvalidColumnType(
                3,
                "cron".into(),
                Type::Null,
            ));
        }
    };
    let needs: String = row.get(9)?;
    let needs: Vec<Need> = serde_json::from_str(&needs)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(9, Type::Text, Box::new(e)))?;
    Ok(Schedule {
        schedule_id: ScheduleId::new(row.get::<_, String>(0)?),
        spec: ScheduleSpec {
            name: row.get(1)?,
            prompt: row.get(2)?,
            when,
            timezone: row.get(5)?,
            project_id: ProjectId::new(row.get::<_, String>(6)?),
            provider: row.get::<_, Option<String>>(7)?.map(Provider::from),
            model: row.get(8)?,
            needs,
            deadline_secs: row.get(10)?,
        },
        paused: row.get(11)?,
        created_by: UserId::new(row.get::<_, String>(12)?),
        created_at: row.get::<_, SqlTime>(13)?.0,
    })
}

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<ScheduleRun> {
    let state: String = row.get(3)?;
    // The table's check keeps the state one of these.
    let state = state_from_name(&state)
        .ok_or_else(|| rusqlite::Error::InvalidColumnType(3, "state".into(), Type::Text))?;
    Ok(ScheduleRun {
        run_id: RunId::new(row.get::<_, String>(0)?),
        schedule_id: ScheduleId::new(row.get::<_, String>(1)?),
        fired_at: row.get::<_, SqlTime>(2)?.0,
        state,
        host_id: row.get::<_, Option<String>>(4)?.map(HostId::new),
        session_id: row.get::<_, Option<String>>(5)?.map(SessionId::new),
        lease_until: row.get::<_, Option<SqlTime>>(6)?.map(|t| t.0),
        ended_at: row.get::<_, Option<SqlTime>>(7)?.map(|t| t.0),
        message: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use herder_protocol::{DEFAULT_SCHEDULE_DEADLINE_SECS, Timestamp};
    use rusqlite::Connection;

    use super::*;
    use crate::hub::store::MIGRATIONS;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn nightly() -> Schedule {
        Schedule {
            schedule_id: ScheduleId::new("01J9NIGHTLY"),
            spec: ScheduleSpec {
                name: "Nightly fixes".into(),
                prompt: "Find improvements and fixes, and open a PR for each.".into(),
                when: ScheduleTime::Cron("0 3 * * *".into()),
                timezone: "Europe/Vilnius".into(),
                project_id: ProjectId::new("github.com/herder-sh/herder"),
                provider: Some(Provider::Claude),
                model: Some("opus".into()),
                needs: vec![Need::Macos, Need::Xcode],
                deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
            },
            paused: false,
            created_by: UserId::new("01J9OWNER"),
            created_at: at("2027-01-14T12:00:00Z"),
        }
    }

    fn run(id: &str, fired_at: &str, state: RunState) -> ScheduleRun {
        ScheduleRun {
            run_id: RunId::new(id),
            schedule_id: nightly().schedule_id,
            fired_at: at(fired_at),
            state,
            host_id: None,
            session_id: None,
            lease_until: None,
            ended_at: None,
            message: None,
        }
    }

    #[test]
    fn jobs_and_runs_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        let job = nightly();
        assert!(store.add_schedule(&job).unwrap());
        assert!(!store.add_schedule(&job).unwrap(), "an id is kept once");

        let mut once = nightly();
        once.schedule_id = ScheduleId::new("01J9ONCE");
        once.spec.name = "A release".into();
        once.spec.when = ScheduleTime::At(at("2027-02-01T09:30:00.5Z"));
        once.spec.provider = None;
        once.spec.model = None;
        once.spec.needs = Vec::new();
        once.paused = true;
        assert!(store.add_schedule(&once).unwrap());

        let mut running = run("01J9RUN2", "2027-01-15T01:00:00Z", RunState::Running);
        running.host_id = Some(HostId::new("01J9MAC"));
        running.session_id = Some(SessionId::new("01J9SESSION"));
        running.lease_until = Some(at("2027-01-15T01:05:00Z"));
        assert!(store.put_run(&running).unwrap());
        let mut failed = run("01J9RUN1", "2027-01-14T01:00:00Z", RunState::Failed);
        failed.ended_at = Some(at("2027-01-14T01:30:00Z"));
        failed.message = Some("the turn failed".into());
        assert!(store.put_run(&failed).unwrap());
        assert!(
            !store
                .put_run(&ScheduleRun {
                    schedule_id: ScheduleId::new("01J9GONE"),
                    ..failed.clone()
                })
                .unwrap(),
            "a run of no job is not kept"
        );

        drop(store);
        let store = HubStore::open(&path).unwrap();
        assert_eq!(store.schedules().unwrap(), [once.clone(), job.clone()]);
        assert_eq!(store.schedule(&job.schedule_id).unwrap(), Some(job.clone()));
        assert_eq!(
            store.runs(&job.schedule_id).unwrap(),
            [running.clone(), failed.clone()]
        );
        assert_eq!(store.run(&failed.run_id).unwrap(), Some(failed));
        assert_eq!(store.active_runs().unwrap(), [running]);
    }

    #[test]
    fn a_run_moves_through_its_states() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let job = nightly();
        store.add_schedule(&job).unwrap();

        let mut run = run("01J9RUN", "2027-01-15T01:00:00Z", RunState::Pending);
        store.put_run(&run).unwrap();
        for state in [RunState::Running, RunState::Done] {
            run.state = state;
            run.host_id = Some(HostId::new("01J9MAC"));
            store.put_run(&run).unwrap();
            assert_eq!(store.runs(&job.schedule_id).unwrap(), [run.clone()]);
        }
        assert!(store.active_runs().unwrap().is_empty());
        for state in [RunState::Skipped, RunState::Missed, RunState::Failed] {
            let mut other = run.clone();
            other.run_id = RunId::new(format!("01J9{state:?}"));
            other.state = state;
            store.put_run(&other).unwrap();
            assert_eq!(store.run(&other.run_id).unwrap(), Some(other));
        }
    }

    #[test]
    fn edits_pauses_and_deletes_a_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let mut job = nightly();
        store.add_schedule(&job).unwrap();
        store
            .put_run(&run("01J9RUN", "2027-01-15T01:00:00Z", RunState::Done))
            .unwrap();

        job.spec.prompt = "Fix only the Apple apps.".into();
        job.spec.when = ScheduleTime::At(at("2027-03-01T00:00:00Z"));
        job.spec.needs = vec![Need::Linux];
        job.spec.deadline_secs = 60;
        assert!(store.edit_schedule(&job.schedule_id, &job.spec).unwrap());
        assert!(store.pause_schedule(&job.schedule_id, true).unwrap());
        job.paused = true;
        assert_eq!(store.schedule(&job.schedule_id).unwrap(), Some(job.clone()));

        let gone = ScheduleId::new("01J9GONE");
        assert!(!store.edit_schedule(&gone, &job.spec).unwrap());
        assert!(!store.pause_schedule(&gone, false).unwrap());
        assert!(!store.delete_schedule(&gone).unwrap());

        assert!(store.delete_schedule(&job.schedule_id).unwrap());
        assert_eq!(store.schedule(&job.schedule_id).unwrap(), None);
        assert!(store.runs(&job.schedule_id).unwrap().is_empty());
        assert_eq!(store.run(&RunId::new("01J9RUN")).unwrap(), None);
    }

    #[test]
    fn the_tables_refuse_a_job_with_two_times_or_a_run_in_no_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let both = "INSERT INTO schedules (schedule_id, name, prompt, cron, at, timezone,
                project_id, needs, deadline_secs, paused, created_by, created_at)
            VALUES ('j', 'n', 'p', '0 3 * * *', '2027-01-15T01:00:00Z', 'UTC', 'x', '[]', 1, 0,
                'u', '2027-01-15T01:00:00Z')";
        assert!(store.conn.execute(both, []).is_err());
        let neither = both.replace("'0 3 * * *', '2027-01-15T01:00:00Z'", "NULL, NULL");
        assert!(store.conn.execute(&neither, []).is_err());
        let stateless = "INSERT INTO schedule_runs (run_id, schedule_id, fired_at, state)
            VALUES ('r', 'j', '2027-01-15T01:00:00Z', 'asleep')";
        assert!(store.conn.execute(stateless, []).is_err());
    }

    #[test]
    fn the_scheduled_jobs_integration_is_off_until_turned_on_and_survives_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(store.scheduled_jobs().unwrap(), (None, Vec::new()));

        let (mac, linux) = (HostId::new("01J9MAC"), HostId::new("01J9LINUX"));
        let on = at("2027-01-15T08:00:00Z");
        store
            .set_scheduled_jobs(Some(on), &[mac.clone(), linux.clone(), mac.clone()])
            .unwrap();
        drop(store);
        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(
            store.scheduled_jobs().unwrap(),
            (Some(on), vec![linux.clone(), mac])
        );

        store
            .set_scheduled_jobs(None, std::slice::from_ref(&linux))
            .unwrap();
        assert_eq!(store.scheduled_jobs().unwrap(), (None, vec![linux]));
    }

    #[test]
    fn a_hub_from_before_schedules_migrates_with_its_hosts_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let conn = Connection::open(&path).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("CREATE TABLE schedules"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as u32)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO hosts (host_id, device_id, host_name, seen_at)
                 VALUES ('01J9MAC', 'device', 'mac', '2027-01-15T08:00:00Z');",
        )
        .unwrap();
        drop(conn);

        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(store.hosts().unwrap()[0].host_id, HostId::new("01J9MAC"));
        assert!(store.schedules().unwrap().is_empty());
        assert!(store.add_schedule(&nightly()).unwrap());
    }
}
