//! Basecamp and Jira tasks in the hub's database (`docs/specs/trackers.md`): whether each
//! tracker's integration is on, the hub's connections to the trackers, each herder project's task settings
//! and sources, the tasks auto pickup took, and what each task run runs.
//!
//! A connection's tokens are hub secrets: a connection names them and never holds one. A task
//! run's state is its row in `schedule_runs`, as a job's run is; see
//! [`HubStore::task_runs`].

use herder_protocol::{
    AccountId, ConnectionMethod, ConnectionScope, PermissionMode, PersonId, ProjectId,
    ProjectTaskSettings, Provider, RunId, ScheduleRun, SecretRef, TaskSource, Timestamp, Tracker,
};
use herder_store::SqlTime;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::schedules::{NEWEST_FIRST, RUN, run_from_row};
use super::{HubStore, Result};

/// One of the hub's connections to a tracker, as the hub keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerLink {
    /// The tracker.
    pub tracker: Tracker,
    /// A person's own, or the project connection.
    pub scope: ConnectionScope,
    /// Whose it is: the person's own, or the owner who made the project connection, whom the
    /// agent's tasks act for.
    pub person_id: PersonId,
    /// How it signs in.
    pub method: ConnectionMethod,
    /// The hub secret holding its tokens: OAuth's access and refresh tokens, or a Jira API
    /// token.
    pub secret: SecretRef,
    /// The tracker account's id on the tracker.
    pub account_id: String,
    /// The tracker account's name.
    pub account_name: String,
    /// The Basecamp account or Jira site it is on.
    pub site: String,
    /// When it was connected.
    pub connected_at: Timestamp,
    /// Why it no longer works; `None` while it does.
    pub error: Option<String>,
}

/// A task auto pickup took: it never takes the same one again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedTask {
    /// The tracker.
    pub tracker: Tracker,
    /// The task's id on the tracker.
    pub task_id: String,
    /// The tracker project it was found in; the record goes with that project's source.
    pub tracker_project: String,
    /// The herder project it ran in.
    pub project_id: ProjectId,
    /// Its web page.
    pub url: String,
    /// Its title when it was picked up.
    pub title: String,
    /// When it was picked up.
    pub picked_up_at: Timestamp,
}

/// What a task run runs, kept so a takeover runs the same. The run itself, with where it
/// stands, is its `schedule_runs` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRunSpec {
    /// The run.
    pub run_id: RunId,
    /// The herder project it runs in.
    pub project_id: ProjectId,
    /// The task's title, for the session's title.
    pub title: String,
    /// The session's first prompt, its project's template filled in.
    pub prompt: String,
    /// The provider; `None` uses the project's.
    pub provider: Option<Provider>,
    /// The model; `None` uses the provider's default.
    pub model: Option<String>,
    /// The account; `None` lets the machine pick.
    pub account_id: Option<AccountId>,
    /// The permission mode.
    pub permission: PermissionMode,
    /// The person it acts for.
    pub person_id: PersonId,
    /// Whether a person started it: it then counts toward no project's **At once**.
    pub by_hand: bool,
    /// The run it retries; `None` for a first run.
    pub retry_of: Option<RunId>,
    /// The pull request it opened, once it has one.
    pub pr_url: Option<String>,
}

impl HubStore {
    /// Since when a tracker's integration is on; `None` while off.
    pub fn tracker_integration(&self, tracker: Tracker) -> Result<Option<Timestamp>> {
        Ok(self
            .conn
            .prepare_cached("SELECT enabled_at FROM tracker_integrations WHERE tracker = ?1")?
            .query_row([tracker.as_str()], |row| row.get::<_, SqlTime>(0))
            .optional()?
            .map(|time| time.0))
    }

    /// Turns a tracker's integration on since `enabled_at`, or off with `None`.
    pub fn set_tracker_integration(
        &mut self,
        tracker: Tracker,
        enabled_at: Option<Timestamp>,
    ) -> Result<()> {
        match enabled_at {
            Some(at) => self
                .conn
                .prepare_cached(
                    "INSERT INTO tracker_integrations (tracker, enabled_at) VALUES (?1, ?2)
                     ON CONFLICT (tracker) DO UPDATE SET enabled_at = excluded.enabled_at",
                )?
                .execute(params![tracker.as_str(), SqlTime(at)])?,
            None => self
                .conn
                .prepare_cached("DELETE FROM tracker_integrations WHERE tracker = ?1")?
                .execute([tracker.as_str()])?,
        };
        Ok(())
    }

    /// Keeps a connection, replacing the one in its place: the person's own of the tracker,
    /// or the tracker's project connection, whoever made it.
    pub fn put_tracker_link(&mut self, link: &TrackerLink) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if link.scope == ConnectionScope::Project {
            tx.prepare_cached(
                "DELETE FROM tracker_connections WHERE tracker = ?1 AND project = 1",
            )?
            .execute([link.tracker.as_str()])?;
        }
        tx.prepare_cached(
            "INSERT INTO tracker_connections (tracker, project, person_id, method, secret,
                account_id, account_name, site, connected_at, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (tracker, project, person_id) DO UPDATE SET method = excluded.method,
                secret = excluded.secret, account_id = excluded.account_id,
                account_name = excluded.account_name, site = excluded.site,
                connected_at = excluded.connected_at, error = excluded.error",
        )?
        .execute(params![
            link.tracker.as_str(),
            link.scope == ConnectionScope::Project,
            link.person_id.as_str(),
            wire_name(&link.method)?,
            link.secret.to_string(),
            link.account_id,
            link.account_name,
            link.site,
            SqlTime(link.connected_at),
            link.error,
        ])?;
        tx.commit()?;
        Ok(())
    }

    /// A tracker's project connection, or `person`'s own; `person` is not looked at for the
    /// project connection.
    pub fn tracker_link(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
    ) -> Result<Option<TrackerLink>> {
        let link = match scope {
            ConnectionScope::Project => self
                .conn
                .prepare_cached(&format!("{LINK} WHERE tracker = ?1 AND project = 1"))?
                .query_row([tracker.as_str()], link_from_row),
            ConnectionScope::Yours => self
                .conn
                .prepare_cached(&format!(
                    "{LINK} WHERE tracker = ?1 AND project = 0 AND person_id = ?2"
                ))?
                .query_row([tracker.as_str(), person.as_str()], link_from_row),
        };
        Ok(link.optional()?)
    }

    /// Every connection to a tracker, the project connection first, then each person's by
    /// person id: what the hub polls with.
    pub fn tracker_links(&self, tracker: Tracker) -> Result<Vec<TrackerLink>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{LINK} WHERE tracker = ?1 ORDER BY project DESC, person_id"
            ))?
            .query_map([tracker.as_str()], link_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets a connection, as [`Self::tracker_link`] finds it; the removed one, so its
    /// tokens' secret can be deleted, or `None` when there was none.
    pub fn delete_tracker_link(
        &mut self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
    ) -> Result<Option<TrackerLink>> {
        let link = self.tracker_link(tracker, scope, person)?;
        if let Some(link) = &link {
            self.conn
                .prepare_cached(
                    "DELETE FROM tracker_connections
                     WHERE tracker = ?1 AND project = ?2 AND person_id = ?3",
                )?
                .execute(params![
                    tracker.as_str(),
                    scope == ConnectionScope::Project,
                    link.person_id.as_str()
                ])?;
        }
        Ok(link)
    }

    /// A herder project's task settings with its sources; the defaults when never set.
    pub fn task_settings(&self, project: &ProjectId) -> Result<ProjectTaskSettings> {
        let settings = self
            .conn
            .prepare_cached(&format!("{SETTINGS} WHERE project_id = ?1"))?
            .query_row([project.as_str()], settings_from_row)
            .optional()?;
        let mut settings = settings.unwrap_or_else(|| ProjectTaskSettings::new(project.clone()));
        settings.sources = self.sources(project)?;
        Ok(settings)
    }

    /// Every herder project's task settings that has a source, ordered by project id: what
    /// the hub polls.
    pub fn all_task_settings(&self) -> Result<Vec<ProjectTaskSettings>> {
        let projects: Vec<String> = self
            .conn
            .prepare_cached("SELECT DISTINCT project_id FROM task_sources ORDER BY project_id")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        projects
            .into_iter()
            .map(|project| self.task_settings(&ProjectId::new(project)))
            .collect()
    }

    /// Replaces a herder project's task settings and sources. A source dropped takes the
    /// record of the tasks picked up from it along. When another herder project takes its
    /// tasks from one of the sources, nothing changes and that project is returned.
    pub fn set_task_settings(
        &mut self,
        settings: &ProjectTaskSettings,
    ) -> Result<Option<ProjectId>> {
        let project = settings.project_id.as_str();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for source in &settings.sources {
            let other: Option<String> = tx
                .prepare_cached(
                    "SELECT project_id FROM task_sources
                     WHERE tracker = ?1 AND tracker_project = ?2 AND project_id != ?3",
                )?
                .query_row(
                    params![source.tracker.as_str(), source.tracker_project, project],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(other) = other {
                return Ok(Some(ProjectId::new(other)));
            }
        }
        tx.prepare_cached(
            "INSERT INTO task_settings (project_id, template, at_once, provider, model,
                account_id, permission)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (project_id) DO UPDATE SET template = excluded.template,
                at_once = excluded.at_once, provider = excluded.provider,
                model = excluded.model, account_id = excluded.account_id,
                permission = excluded.permission",
        )?
        .execute(params![
            project,
            settings.template,
            settings.at_once,
            settings.provider.as_ref().map(Provider::as_str),
            settings.model,
            settings.account_id.as_ref().map(AccountId::as_str),
            wire_name(&settings.permission)?,
        ])?;
        tx.prepare_cached("DELETE FROM task_sources WHERE project_id = ?1")?
            .execute([project])?;
        for source in &settings.sources {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO task_sources (tracker, tracker_project, project_id,
                    name, filter, filter_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                source.tracker.as_str(),
                source.tracker_project,
                project,
                source.name,
                source.filter,
                source.filter_name,
            ])?;
        }
        tx.prepare_cached(
            "DELETE FROM picked_tasks WHERE project_id = ?1 AND NOT EXISTS (
                 SELECT 1 FROM task_sources s WHERE s.tracker = picked_tasks.tracker
                   AND s.tracker_project = picked_tasks.tracker_project)",
        )?
        .execute([project])?;
        tx.commit()?;
        Ok(None)
    }

    /// Records a task auto pickup took; false, recording nothing, when it took it before.
    pub fn pick_task(&mut self, task: &PickedTask) -> Result<bool> {
        let added = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO picked_tasks (tracker, task_id, tracker_project,
                    project_id, url, title, picked_up_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                task.tracker.as_str(),
                task.task_id,
                task.tracker_project,
                task.project_id.as_str(),
                task.url,
                task.title,
                SqlTime(task.picked_up_at),
            ])?;
        Ok(added == 1)
    }

    /// A task auto pickup took, or `None` when it has not.
    pub fn picked_task(&self, tracker: Tracker, task_id: &str) -> Result<Option<PickedTask>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{PICKED} WHERE tracker = ?1 AND task_id = ?2"))?
            .query_row([tracker.as_str(), task_id], picked_from_row)
            .optional()?)
    }

    /// Every task auto pickup took, the earliest picked up first: the queue each project's
    /// **At once** lets into runs, and what Tasks lists for the agent.
    pub fn picked_tasks(&self) -> Result<Vec<PickedTask>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{PICKED} ORDER BY unixepoch(picked_up_at, 'subsec'), rowid"
            ))?
            .query_map([], picked_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps what a task run runs, or replaces what was kept of it.
    pub fn put_task_run(&mut self, spec: &TaskRunSpec) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO task_runs (run_id, project_id, title, prompt, provider,
                    model, account_id, permission, person_id, by_hand, retry_of, pr_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?
            .execute(params![
                spec.run_id.as_str(),
                spec.project_id.as_str(),
                spec.title,
                spec.prompt,
                spec.provider.as_ref().map(Provider::as_str),
                spec.model,
                spec.account_id.as_ref().map(AccountId::as_str),
                wire_name(&spec.permission)?,
                spec.person_id.as_str(),
                spec.by_hand,
                spec.retry_of.as_ref().map(RunId::as_str),
                spec.pr_url,
            ])?;
        Ok(())
    }

    /// What a task run runs, or `None` for no such task run.
    pub fn task_run(&self, run: &RunId) -> Result<Option<TaskRunSpec>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT run_id, project_id, title, prompt, provider, model, account_id,
                    permission, person_id, by_hand, retry_of, pr_url
                 FROM task_runs WHERE run_id = ?1",
            )?
            .query_row([run.as_str()], |row| {
                Ok(TaskRunSpec {
                    run_id: RunId::new(row.get::<_, String>(0)?),
                    project_id: ProjectId::new(row.get::<_, String>(1)?),
                    title: row.get(2)?,
                    prompt: row.get(3)?,
                    provider: row.get::<_, Option<String>>(4)?.map(Provider::from),
                    model: row.get(5)?,
                    account_id: row.get::<_, Option<String>>(6)?.map(AccountId::new),
                    permission: from_wire_name(row, 7)?,
                    person_id: PersonId::new(row.get::<_, String>(8)?),
                    by_hand: row.get(9)?,
                    retry_of: row.get::<_, Option<String>>(10)?.map(RunId::new),
                    pr_url: row.get(11)?,
                })
            })
            .optional()?)
    }

    /// A task's runs, newest first.
    pub fn task_runs(&self, tracker: Tracker, task_id: &str) -> Result<Vec<ScheduleRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{RUN} WHERE tracker = ?1 AND task_id = ?2 {NEWEST_FIRST}"
            ))?
            .query_map([tracker.as_str(), task_id], run_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn sources(&self, project: &ProjectId) -> Result<Vec<TaskSource>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT tracker, tracker_project, name, filter, filter_name FROM task_sources
                 WHERE project_id = ?1 ORDER BY tracker, name, tracker_project",
            )?
            .query_map([project.as_str()], |row| {
                Ok(TaskSource {
                    tracker: tracker_from_row(row, 0)?,
                    tracker_project: row.get(1)?,
                    name: row.get(2)?,
                    filter: row.get(3)?,
                    filter_name: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

/// A picked-up task's columns, in the order [`picked_from_row`] reads them.
const PICKED: &str = "SELECT tracker, task_id, tracker_project, project_id, url, title,
    picked_up_at FROM picked_tasks";

fn picked_from_row(row: &Row<'_>) -> rusqlite::Result<PickedTask> {
    Ok(PickedTask {
        tracker: tracker_from_row(row, 0)?,
        task_id: row.get(1)?,
        tracker_project: row.get(2)?,
        project_id: ProjectId::new(row.get::<_, String>(3)?),
        url: row.get(4)?,
        title: row.get(5)?,
        picked_up_at: row.get::<_, SqlTime>(6)?.0,
    })
}

/// A connection's columns, in the order [`link_from_row`] reads them.
const LINK: &str = "SELECT tracker, project, person_id, method, secret, account_id,
       account_name, site, connected_at, error
     FROM tracker_connections";

/// A project's task settings' columns, in the order [`settings_from_row`] reads them.
const SETTINGS: &str = "SELECT project_id, template, at_once, provider, model, account_id,
       permission
     FROM task_settings";

fn link_from_row(row: &Row<'_>) -> rusqlite::Result<TrackerLink> {
    let project: bool = row.get(1)?;
    let secret: String = row.get(4)?;
    Ok(TrackerLink {
        tracker: tracker_from_row(row, 0)?,
        scope: if project {
            ConnectionScope::Project
        } else {
            ConnectionScope::Yours
        },
        person_id: PersonId::new(row.get::<_, String>(2)?),
        method: from_wire_name(row, 3)?,
        secret: secret.parse().map_err(|e: String| {
            rusqlite::Error::FromSqlConversionFailure(4, Type::Text, e.into())
        })?,
        account_id: row.get(5)?,
        account_name: row.get(6)?,
        site: row.get(7)?,
        connected_at: row.get::<_, SqlTime>(8)?.0,
        error: row.get(9)?,
    })
}

fn settings_from_row(row: &Row<'_>) -> rusqlite::Result<ProjectTaskSettings> {
    Ok(ProjectTaskSettings {
        project_id: ProjectId::new(row.get::<_, String>(0)?),
        sources: Vec::new(),
        template: row.get(1)?,
        at_once: row.get(2)?,
        provider: row.get::<_, Option<String>>(3)?.map(Provider::from),
        model: row.get(4)?,
        account_id: row.get::<_, Option<String>>(5)?.map(AccountId::new),
        permission: from_wire_name(row, 6)?,
    })
}

pub(super) fn tracker_from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Tracker> {
    let name: String = row.get(column)?;
    // The tables' checks keep the tracker one of these.
    Tracker::from_name(&name)
        .ok_or_else(|| rusqlite::Error::InvalidColumnType(column, "tracker".into(), Type::Text))
}

/// A unit enum's name on the wire, such as `full_access`, as the tables keep it.
fn wire_name(value: &impl Serialize) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(name) => Ok(name),
        other => Ok(other.to_string()),
    }
}

/// A unit enum kept by its name on the wire.
fn from_wire_name<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    let name: String = row.get(column)?;
    serde_json::from_value(serde_json::Value::String(name))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(e)))
}

#[cfg(test)]
mod tests {
    use herder_protocol::{HostId, RunFor, RunState, ScheduleRun, TaskRef};
    use rusqlite::Connection;

    use super::*;
    use crate::hub::store::MIGRATIONS;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn owner() -> PersonId {
        PersonId::new("4f1c2b0e-0000-4000-8000-000000000001")
    }

    fn member() -> PersonId {
        PersonId::new("4f1c2b0e-0000-4000-8000-000000000002")
    }

    fn herder() -> ProjectId {
        ProjectId::new("github.com/herder-sh/herder")
    }

    fn link(scope: ConnectionScope, person: PersonId) -> TrackerLink {
        TrackerLink {
            tracker: Tracker::Jira,
            scope,
            person_id: person,
            method: ConnectionMethod::Oauth,
            secret: "trackers/JIRA_OWNER".parse().unwrap(),
            account_id: "557058:f00".into(),
            account_name: "herder".into(),
            site: "example.atlassian.net".into(),
            connected_at: at("2027-01-14T12:00:00Z"),
            error: None,
        }
    }

    fn source(tracker: Tracker, id: &str) -> TaskSource {
        TaskSource {
            tracker,
            tracker_project: id.into(),
            name: format!("project {id}"),
            filter: None,
            filter_name: None,
        }
    }

    fn picked(task_id: &str, tracker_project: &str) -> PickedTask {
        PickedTask {
            tracker: Tracker::Basecamp,
            task_id: task_id.into(),
            tracker_project: tracker_project.into(),
            project_id: herder(),
            url: format!("https://3.basecamp.com/999/buckets/42/todos/{task_id}"),
            title: "Fix the login screen".into(),
            picked_up_at: at("2027-01-15T01:00:00Z"),
        }
    }

    fn task_run(id: &str, task: TaskRef, fired_at: &str) -> ScheduleRun {
        ScheduleRun {
            run_id: RunId::new(id),
            run_for: RunFor::Task(task),
            fired_at: at(fired_at),
            state: RunState::Pending,
            host_id: None,
            session_id: None,
            lease_until: None,
            ended_at: None,
            message: None,
        }
    }

    #[test]
    fn tracker_tables_read_back_after_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();

        // Integrations: off until turned on, each tracker on its own.
        assert_eq!(store.tracker_integration(Tracker::Jira).unwrap(), None);
        let on = at("2027-01-15T08:00:00Z");
        let mac = HostId::new("01J9MAC");
        store
            .set_tracker_integration(Tracker::Jira, Some(on))
            .unwrap();
        store
            .set_tracker_integration(Tracker::Basecamp, Some(on))
            .unwrap();
        store
            .set_tracker_integration(Tracker::Basecamp, None)
            .unwrap();

        // Connections: a person's own and one project connection.
        let project = link(ConnectionScope::Project, owner());
        let mut yours = link(ConnectionScope::Yours, member());
        yours.method = ConnectionMethod::ApiToken;
        yours.secret = "JIRA_MEMBER".parse().unwrap();
        yours.error = Some("Jira refused to refresh the token".into());
        store.put_tracker_link(&project).unwrap();
        store.put_tracker_link(&yours).unwrap();

        // A project's settings and sources.
        let mut settings = ProjectTaskSettings::new(herder());
        settings.sources = vec![
            TaskSource {
                filter: Some("1001".into()),
                filter_name: Some("For the agent".into()),
                ..source(Tracker::Basecamp, "42")
            },
            TaskSource {
                filter: Some("project = HERD AND labels = herder".into()),
                ..source(Tracker::Jira, "HERD")
            },
        ];
        settings.template = Some("Do {title}.".into());
        settings.at_once = 3;
        settings.provider = Some(Provider::Claude);
        settings.model = Some("opus".into());
        settings.account_id = Some(AccountId::new("claude-main"));
        settings.permission = PermissionMode::AutoEdit;
        assert_eq!(store.set_task_settings(&settings).unwrap(), None);

        // A picked-up task and its run.
        let task = picked("7712345", "42");
        assert!(store.pick_task(&task).unwrap());
        assert!(!store.pick_task(&task).unwrap(), "a task is picked up once");
        let todo = TaskRef {
            tracker: Tracker::Basecamp,
            task_id: task.task_id.clone(),
            url: task.url.clone(),
        };
        let first = task_run("01J9RUN1", todo.clone(), "2027-01-15T01:00:00Z");
        let mut retry = task_run("01J9RUN2", todo.clone(), "2027-01-15T02:00:00Z");
        retry.state = RunState::Running;
        retry.host_id = Some(mac.clone());
        assert!(store.put_run(&first).unwrap());
        assert!(store.put_run(&retry).unwrap());
        let spec = TaskRunSpec {
            run_id: retry.run_id.clone(),
            project_id: herder(),
            title: task.title.clone(),
            prompt: "This is a basecamp task.".into(),
            provider: Some(Provider::Claude),
            model: None,
            account_id: Some(AccountId::new("claude-main")),
            permission: PermissionMode::FullAccess,
            person_id: owner(),
            by_hand: false,
            retry_of: Some(first.run_id.clone()),
            pr_url: Some("https://github.com/herder-sh/herder/pull/1".into()),
        };
        store.put_task_run(&spec).unwrap();

        drop(store);
        let store = HubStore::open(&path).unwrap();
        assert_eq!(store.tracker_integration(Tracker::Jira).unwrap(), Some(on));
        assert_eq!(store.tracker_integration(Tracker::Basecamp).unwrap(), None);
        assert_eq!(
            store
                .tracker_link(Tracker::Jira, ConnectionScope::Project, &member())
                .unwrap(),
            Some(project.clone()),
            "the project connection is the tracker's, whoever asks"
        );
        assert_eq!(
            store
                .tracker_link(Tracker::Jira, ConnectionScope::Yours, &member())
                .unwrap(),
            Some(yours.clone())
        );
        assert_eq!(
            store
                .tracker_link(Tracker::Jira, ConnectionScope::Yours, &owner())
                .unwrap(),
            None
        );
        assert_eq!(
            store.tracker_links(Tracker::Jira).unwrap(),
            [project, yours]
        );
        let mut sorted = settings.clone();
        sorted
            .sources
            .sort_by(|a, b| a.tracker.as_str().cmp(b.tracker.as_str()));
        assert_eq!(store.task_settings(&herder()).unwrap(), sorted);
        assert_eq!(store.all_task_settings().unwrap(), [sorted]);
        assert_eq!(
            store.picked_task(Tracker::Basecamp, "7712345").unwrap(),
            Some(task)
        );
        assert_eq!(store.picked_task(Tracker::Jira, "7712345").unwrap(), None);
        assert_eq!(
            store.task_runs(Tracker::Basecamp, "7712345").unwrap(),
            [retry.clone(), first.clone()]
        );
        assert_eq!(store.run(&first.run_id).unwrap(), Some(first));
        assert_eq!(store.task_run(&retry.run_id).unwrap(), Some(spec));
        assert_eq!(store.active_runs().unwrap().len(), 2);
    }

    #[test]
    fn a_project_connection_replaces_the_one_before_and_disconnects() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        store
            .put_tracker_link(&link(ConnectionScope::Project, owner()))
            .unwrap();
        let other_owner = PersonId::new("4f1c2b0e-0000-4000-8000-000000000003");
        let replaced = link(ConnectionScope::Project, other_owner.clone());
        store.put_tracker_link(&replaced).unwrap();
        assert_eq!(
            store.tracker_links(Tracker::Jira).unwrap(),
            std::slice::from_ref(&replaced)
        );

        let own = link(ConnectionScope::Yours, owner());
        store.put_tracker_link(&own).unwrap();
        assert_eq!(
            store
                .delete_tracker_link(Tracker::Jira, ConnectionScope::Project, &owner())
                .unwrap(),
            Some(replaced)
        );
        assert_eq!(
            store
                .delete_tracker_link(Tracker::Jira, ConnectionScope::Project, &owner())
                .unwrap(),
            None
        );
        assert_eq!(store.tracker_links(Tracker::Jira).unwrap(), [own]);
    }

    #[test]
    fn a_tracker_project_feeds_one_herder_project_and_takes_its_record_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        assert_eq!(
            store.task_settings(&herder()).unwrap(),
            ProjectTaskSettings::new(herder()),
            "a project never set has the defaults"
        );

        let mut settings = ProjectTaskSettings::new(herder());
        settings.sources = vec![
            source(Tracker::Basecamp, "42"),
            source(Tracker::Basecamp, "43"),
        ];
        assert_eq!(store.set_task_settings(&settings).unwrap(), None);
        store.pick_task(&picked("1", "42")).unwrap();
        store.pick_task(&picked("2", "43")).unwrap();

        let mut other = ProjectTaskSettings::new(ProjectId::new("github.com/herder-sh/site"));
        other.sources = vec![source(Tracker::Basecamp, "42")];
        assert_eq!(store.set_task_settings(&other).unwrap(), Some(herder()));
        assert_eq!(
            store.task_settings(&other.project_id).unwrap(),
            ProjectTaskSettings::new(other.project_id.clone()),
            "a refused change keeps nothing"
        );

        settings.sources = vec![source(Tracker::Basecamp, "43")];
        settings.at_once = 1;
        store.set_task_settings(&settings).unwrap();
        assert_eq!(store.picked_task(Tracker::Basecamp, "1").unwrap(), None);
        assert!(store.picked_task(Tracker::Basecamp, "2").unwrap().is_some());
        assert_eq!(store.set_task_settings(&other).unwrap(), None);
        assert_eq!(store.all_task_settings().unwrap().len(), 2);
    }

    #[test]
    fn a_run_is_a_jobs_or_a_tasks_never_both_or_neither() {
        let dir = tempfile::tempdir().unwrap();
        let store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let insert = |columns: &str, values: &str| {
            store.conn.execute(
                &format!(
                    "INSERT INTO schedule_runs (run_id, fired_at, state, {columns})
                     VALUES ('r', '2027-01-15T01:00:00Z', 'pending', {values})"
                ),
                [],
            )
        };
        assert!(insert("schedule_id", "'j'").is_ok());
        store.conn.execute("DELETE FROM schedule_runs", []).unwrap();
        assert!(insert("tracker, task_id, task_url", "'jira', 'HERD-1', 'u'").is_ok());
        store.conn.execute("DELETE FROM schedule_runs", []).unwrap();
        assert!(insert("message", "NULL").is_err(), "neither");
        assert!(
            insert(
                "schedule_id, tracker, task_id, task_url",
                "'j', 'jira', 'HERD-1', 'u'"
            )
            .is_err(),
            "both"
        );
        assert!(
            insert("tracker, task_id", "'jira', 'HERD-1'").is_err(),
            "half a task"
        );
        assert!(
            insert("tracker, task_id, task_url", "'linear', 'L-1', 'u'").is_err(),
            "no such tracker"
        );
    }

    #[test]
    fn a_hub_with_job_runs_migrates_with_them_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let conn = Connection::open(&path).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("CREATE TABLE tracker_integrations"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as u32)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO schedules (schedule_id, name, prompt, cron, timezone, project_id,
                 needs, deadline_secs, paused, created_by, created_at)
             VALUES ('j', 'Nightly', 'Fix.', '0 3 * * *', 'UTC', 'p', '[]', 60, 0, 'u',
                 '2027-01-14T12:00:00Z');
             INSERT INTO schedule_runs (run_id, schedule_id, fired_at, state, host_id,
                 lease_until)
             VALUES ('r', 'j', '2027-01-15T01:00:00Z', 'running', 'h',
                 '2027-01-15T01:05:00Z');",
        )
        .unwrap();
        drop(conn);

        let store = HubStore::open(&path).unwrap();
        let run = store.run(&RunId::new("r")).unwrap().unwrap();
        assert_eq!(
            run.run_for,
            RunFor::Job(herder_protocol::ScheduleId::new("j"))
        );
        assert_eq!(run.state, RunState::Running);
        assert_eq!(run.host_id, Some(HostId::new("h")));
        assert_eq!(store.active_runs().unwrap(), [run]);
    }
}
