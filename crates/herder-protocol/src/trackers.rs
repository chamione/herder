//! Basecamp and Jira tasks: the hub's tracker integrations, the connections it holds to each
//! tracker, the sources a herder project takes its work from, and the tasks people see and
//! start (`docs/specs/trackers.md`).
//!
//! Each tracker is an integration of the hub, as Scheduled jobs is: off until an owner turns
//! it on ([`TrackerIntegration`]), its tasks run on the owners' machines marked 24/7. The hub
//! keeps two kinds of connection to each tracker, both as hub secrets that no client ever
//! sees: each person's own ([`ConnectionScope::Yours`]), which lists the tasks assigned to
//! them, and one project connection ([`ConnectionScope::Project`]), a dedicated "herder"
//! account an owner connects, which finds and runs the agent's tasks. A herder project lists
//! its [`TaskSource`]s and how its tasks run in its [`ProjectTaskSettings`].
//!
//! Every task the hub runs is a hub work run, as a scheduled job's run is: a
//! [`crate::ScheduleRun`] for the task, [`RunFor::Task`], placed, leased and taken over the
//! same way.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccountId, HostId, PermissionMode, PersonId, ProjectId, Provider, ScheduleId, SecretRef,
    SessionId, Timestamp,
};

/// How many of a project's agent tasks may run at the same time unless it says otherwise.
pub const DEFAULT_TASKS_AT_ONCE: u32 = 2;

/// The JQL a Jira source matches when it gives none: issues labelled `herder` or assigned to
/// the project connection's account.
pub const DEFAULT_JIRA_JQL: &str = "labels = herder OR assignee = currentUser()";

/// The first prompt of a task's session when its project gives no template of its own. Each
/// placeholder is replaced as plain text; see [`ProjectTaskSettings::template`].
pub const DEFAULT_TASK_TEMPLATE: &str = "This is a {tracker} task at {url}.\n\n\
# {title}\n\n\
{description}\n\n\
Comments:\n{comments}\n\n\
Attachments:\n{attachments}\n\n\
Do the task. Open a pull request for it, following the repository's AGENTS.md. Finish with a \
short summary of what you did: it is posted on the task.";

/// A tracker herder takes tasks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tracker {
    /// Basecamp, through its API version 4. A task is a to-do.
    Basecamp,
    /// Jira Cloud. A task is an issue.
    Jira,
}

impl Tracker {
    /// The tracker's name on the wire, such as `basecamp`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Basecamp => "basecamp",
            Self::Jira => "jira",
        }
    }

    /// The tracker named `name` on the wire; `None` for no tracker of that name.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "basecamp" => Self::Basecamp,
            "jira" => Self::Jira,
            _ => return None,
        })
    }
}

/// A tracker integration of a hub, answering `get_tracker_integration` and the commands that
/// change it: whether it is on, and the hub's connections to the tracker, as status only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackerIntegration {
    /// The tracker.
    pub tracker: Tracker,
    /// Whether it is on. Off until an owner turns it on; while off the hub polls nothing,
    /// runs no task and refuses `list_tasks` and `start_task` for the tracker. Its tasks run
    /// on the hub's owners' machines marked 24/7, as scheduled runs do.
    pub enabled: bool,
    /// The project connection, the dedicated account the agent's tasks are found, run and
    /// posted on with; absent until an owner connects one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_connection: Option<TrackerConnection>,
    /// The asking person's own connection; absent until they connect one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub your_connection: Option<TrackerConnection>,
    /// Why the hub's latest poll of the tracker failed, such as an expired token or an error
    /// the tracker returned; absent while polls succeed. The hub tries again on its next poll.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Which of the hub's connections to a tracker a command is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionScope {
    /// The asking person's own account: it lists the tasks assigned to them and posts on the
    /// tasks they start in tracker projects with no project connection.
    Yours,
    /// The hub's dedicated "herder" account; owners only. It finds and runs the agent's tasks
    /// and posts every comment on linked projects.
    Project,
}

/// How a connection signs in to its tracker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMethod {
    /// OAuth 2, through the hub owner's own OAuth app; the hub refreshes the tokens.
    Oauth,
    /// A Jira API token with its account's email, for the project connection only.
    ApiToken,
}

/// A connection to a tracker as clients see it: who it is and how it stands, never its token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackerConnection {
    /// How it signs in.
    pub method: ConnectionMethod,
    /// The tracker account's name, as the tracker shows it.
    pub account_name: String,
    /// Where on the tracker: the Basecamp account's name, or the Jira site, such as
    /// `example.atlassian.net`.
    pub site: String,
    /// The herder person who connected it.
    pub connected_by: PersonId,
    /// When it was connected.
    #[schemars(with = "crate::TimestampSchema")]
    pub connected_at: Timestamp,
    /// Why it no longer works, such as a refresh the tracker refused, so it must be connected
    /// again; absent while it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How `connect_tracker` signs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum TrackerAuth {
    /// OAuth 2, through the owner's own OAuth app, whose client id and secret are hub secrets.
    /// Answered with `tracker_authorize`, the address the person signs in at; the hub
    /// receives the callback and keeps the connection.
    Oauth,
    /// A Jira API token, for the project connection only. The owner first puts the token on
    /// the hub as a hub secret; this names it, so the token never travels in this command.
    ApiToken {
        /// The Jira site, such as `example.atlassian.net`.
        site: String,
        /// The email of the account the token belongs to.
        email: String,
        /// The hub secret holding the token.
        secret: SecretRef,
    },
}

/// A project on a tracker, which a [`TaskSource`] names: a Basecamp project or a Jira project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackerProject {
    /// Its id on the tracker: a Basecamp project's id, or a Jira project's key.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its to-do lists, for a Basecamp project: what a source may narrow to. Empty for Jira.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<TrackerList>,
}

/// A Basecamp to-do list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackerList {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// A tracker project a herder project takes its work from. A tracker project feeds one
/// herder project only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSource {
    /// The tracker.
    pub tracker: Tracker,
    /// The tracker project's id, as [`TrackerProject::id`].
    pub tracker_project: String,
    /// The tracker project's name, for showing.
    pub name: String,
    /// What narrows it: for Basecamp, one to-do list's id, the whole project when absent; for
    /// Jira, a JQL query, [`DEFAULT_JIRA_JQL`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// The to-do list's name, for showing a Basecamp filter; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_name: Option<String>,
}

/// Where a herder project takes its tasks from and how they run, answering
/// `get_task_settings` and `set_task_settings`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectTaskSettings {
    /// The herder project.
    pub project_id: ProjectId,
    /// Its sources; none takes no task into it automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<TaskSource>,
    /// Its own first prompt for a task's session; [`DEFAULT_TASK_TEMPLATE`] when absent.
    /// `{title}`, `{url}`, `{description}`, `{comments}`, `{attachments}` (each one's name and
    /// URL) and `{tracker}` are replaced as plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// How many of its agent tasks may run at the same time; further ones wait as queued.
    /// Tasks started by hand do not count.
    #[serde(default = "default_at_once")]
    pub at_once: u32,
    /// The provider its tasks run on; absent uses the project's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// The model; absent uses the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The account; absent lets the machine pick one of the provider's, as failover would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<AccountId>,
    /// The permission mode its tasks run in, no more than each machine's highest permission
    /// mode for hub work.
    #[serde(default = "full_access")]
    pub permission: PermissionMode,
}

fn default_at_once() -> u32 {
    DEFAULT_TASKS_AT_ONCE
}

fn full_access() -> PermissionMode {
    PermissionMode::FullAccess
}

impl ProjectTaskSettings {
    /// A project's settings before an owner sets any: no source, the default template, two at
    /// once, the project's provider and full permission.
    pub fn new(project_id: ProjectId) -> Self {
        Self {
            project_id,
            sources: Vec::new(),
            template: None,
            at_once: DEFAULT_TASKS_AT_ONCE,
            provider: None,
            model: None,
            account_id: None,
            permission: PermissionMode::FullAccess,
        }
    }
}

/// Which section of Tasks a task is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskSection {
    /// Open and assigned to the asking person, linked to a herder project or not; it starts
    /// only when someone starts it.
    AssignedToMe,
    /// The agent's: assigned to the project connection's person in Basecamp, or matched by its
    /// source's JQL in Jira; it starts on its own.
    ForTheAgent,
}

/// Where a task stands in herder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// herder has not run it.
    New,
    /// Its run waits: for room under its project's **At once**, or for a machine.
    Queued,
    /// Its run's session is going.
    Running,
    /// Its run ended with a pull request.
    PrOpen,
    /// Its run, and its one retry, failed or ended without a pull request.
    Failed,
    /// It was completed, deleted or reassigned in the tracker while its run went on.
    ClosedInTracker,
}

/// A Basecamp to-do or Jira issue, as Tasks shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackerTask {
    /// Which task, and where.
    #[serde(flatten)]
    pub task: TaskRef,
    /// Its title.
    pub title: String,
    /// Its tracker project's id.
    pub tracker_project: String,
    /// Its tracker project's name.
    pub tracker_project_name: String,
    /// Which section of Tasks it is in.
    pub section: TaskSection,
    /// The herder project its tracker project feeds; absent while none does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Where it stands.
    pub state: TaskState,
    /// The machine of its latest run's session; absent before one starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// Its latest run's session, which a running task links to; absent before one starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The pull request its run opened, while `pr_open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Why it failed, while `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A task on a tracker: what a run for it carries.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TaskRef {
    /// The tracker.
    pub tracker: Tracker,
    /// Its id on the tracker: a Basecamp to-do's id, or a Jira issue's key.
    pub task_id: String,
    /// Its web page.
    pub url: String,
}

/// What a hub work run is for: a scheduled job, or a tracker task. On the wire it is the
/// run's `schedule_id` or its `task`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunFor {
    /// A run of this job, listed in its run history.
    #[serde(rename = "schedule_id")]
    Job(ScheduleId),
    /// A run of this task, shown on the task and in no job's history.
    Task(TaskRef),
}

impl RunFor {
    /// The job, for a job's run.
    pub fn schedule_id(&self) -> Option<&ScheduleId> {
        match self {
            Self::Job(id) => Some(id),
            Self::Task(_) => None,
        }
    }
}
