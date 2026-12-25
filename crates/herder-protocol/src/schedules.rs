//! Scheduled jobs: what an owner schedules on a hub, each run of it, and what the hub and a
//! host say to each other to place a run (`docs/specs/scheduled-jobs.md`).
//!
//! The hub keeps every [`Schedule`] and its [`ScheduleRun`]s and keeps the clock. Clients
//! change schedules with the schedule commands (`add_schedule` and the rest), owners only;
//! members may read them. Scheduled jobs is an integration of the hub, off until an owner
//! turns it on ([`ScheduledJobs`]). While it is off, the hub fires nothing and every schedule
//! command is refused. The hub hands each run to one of its owners' machines marked 24/7
//! ([`HostFacts::always_on`]), over that host's replication connection: [`crate::HubMessage::OfferRun`]
//! offers it, the host takes it with [`crate::HostMessage::AcceptRun`] and holds a
//! [`crate::HubMessage::RunLease`] on it, which it renews with
//! [`crate::HostMessage::RenewRunLease`] until it reports the run ended with
//! [`crate::HostMessage::RunUpdate`] or gives it back with [`crate::HostMessage::ReleaseRun`].
//! Every host reports what it is and has with [`crate::HostMessage::HostFacts`], which the hub
//! places runs by.
//!
//! An agent changes jobs with the `schedule` task tool, through its host: the host carries
//! the schedule command to its hub with [`crate::HostMessage::ScheduleCommand`], for the
//! person behind the session's prompt, and the hub answers with
//! [`crate::HubMessage::ScheduleCommandResult`]. A host's own device is never an owner on
//! the hub, so this is the one way a host changes a job.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccountId, CommandBody, CommandResult, ErrorInfo, HostId, Need, PermissionMode, PersonId,
    ProjectId, Provider, RunFor, RunId, ScheduleId, SessionId, Timestamp, UserId,
};

/// How long a run waits for a host by default before it is recorded as missed: 12 hours.
pub const DEFAULT_SCHEDULE_DEADLINE_SECS: u64 = 12 * 60 * 60;

/// When a job fires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleTime {
    /// On a standard 5-field cron expression (minute, hour, day of month, month, day of
    /// week), read in the job's timezone, such as `0 3 * * *`.
    Cron(String),
    /// Once, at this time.
    At(#[schemars(with = "crate::TimestampSchema")] Timestamp),
}

/// What an owner gives to schedule a job, or every field of one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleSpec {
    /// The job's name, on one line.
    pub name: String,
    /// The prompt each run's session starts with.
    pub prompt: String,
    /// When it fires.
    pub when: ScheduleTime,
    /// IANA timezone the cron expression is read in, such as `Europe/Vilnius`; clients give
    /// the creator's own.
    pub timezone: String,
    /// The project each run works on, in a fresh worktree from its default branch.
    pub project_id: ProjectId,
    /// The provider each run uses; absent uses the project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// The model each run uses; absent uses the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the host that runs it must have, beyond the project and provider.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// Seconds a run waits for a host before it is recorded as missed;
    /// [`DEFAULT_SCHEDULE_DEADLINE_SECS`] when absent.
    #[serde(default = "default_deadline")]
    pub deadline_secs: u64,
}

fn default_deadline() -> u64 {
    DEFAULT_SCHEDULE_DEADLINE_SECS
}

/// A scheduled job, as the hub keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Schedule {
    /// The job.
    pub schedule_id: ScheduleId,
    /// What it runs, and when.
    #[serde(flatten)]
    pub spec: ScheduleSpec,
    /// Whether it is paused: a paused job does not fire, though `run_schedule` still runs it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The user on the hub who created it.
    pub created_by: UserId,
    /// When it was created.
    #[schemars(with = "crate::TimestampSchema")]
    pub created_at: Timestamp,
}

/// Where a run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Fired, and waiting for a host to take it.
    Pending,
    /// A host took it and runs its session.
    Running,
    /// Its session finished.
    Done,
    /// Its session failed.
    Failed,
    /// Fired while the job's previous run was still active, so it did not run.
    Skipped,
    /// No host took it before the job's deadline.
    Missed,
}

impl RunState {
    /// Whether the run has ended: done, failed, skipped or missed.
    pub fn is_final(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }
}

/// One hub work run: of a job, or of a tracker task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRun {
    /// The run.
    pub run_id: RunId,
    /// Its job or its task.
    #[serde(flatten)]
    pub run_for: RunFor,
    /// When it fired: the cron time it stands for, when `run_schedule` asked for it, or when
    /// its task was picked up or started.
    #[schemars(with = "crate::TimestampSchema")]
    pub fired_at: Timestamp,
    /// Where it stands.
    pub state: RunState,
    /// The host running it, or that ran it last; absent until one takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// Its session on that host; absent until the host starts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// When the host's lease on it runs out unless renewed; absent while no host holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub lease_until: Option<Timestamp>,
    /// When it ended; absent while pending or running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub ended_at: Option<Timestamp>,
    /// Why it failed, for its owner; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A job as the job list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleSummary {
    /// The job.
    #[serde(flatten)]
    pub schedule: Schedule,
    /// When it fires next; absent when paused, or a one-shot job that fired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub next_fire: Option<Timestamp>,
    /// Its latest run; absent before its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<ScheduleRun>,
}

/// The Scheduled jobs integration of a hub, answering `get_scheduled_jobs` and
/// `set_scheduled_jobs`: whether it is on. Its work runs on the hub's owners' machines marked
/// 24/7 ([`HostFacts::always_on`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduledJobs {
    /// Whether it is on. Off until an owner turns it on; while off the hub fires no job,
    /// places no run or child, and refuses every schedule command.
    pub enabled: bool,
}

/// What a host is and has, as it reports it to its hub with
/// [`crate::HostMessage::HostFacts`]: after the hub's hello, and again whenever any of it
/// changes. Replaces what it reported before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostFacts {
    /// The OS, as Rust's `std::env::consts::OS` names it, such as `macos` or `linux`.
    pub os: String,
    /// The CPU architecture, as `std::env::consts::ARCH` names it, such as `aarch64`.
    pub arch: String,
    /// Whether Xcode is installed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub xcode: bool,
    /// The providers whose CLI runs on the host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
    /// The host's accounts, each with its headroom.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountHeadroom>,
    /// The projects the host has a clone of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectId>,
    /// The host's sessions running a turn now.
    #[serde(default)]
    pub running_sessions: u32,
    /// The host's owners, by person id: the hub sends work only to a host its own owner
    /// owns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<PersonId>,
    /// The host's members, by person id: with its owners, the people the hub places
    /// sessions for on it (`place_session`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<PersonId>,
    /// The highest permission mode the host runs hub work in; a run asking for more runs in
    /// this one.
    pub max_permission: PermissionMode,
    /// Whether its owner marked it 24/7 (`[hub_work] always_on`): the hub runs scheduled
    /// jobs, children with `needs` and personal agents only on its owners' machines marked
    /// so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_on: bool,
    /// Whether the host sends the images and files of a placed session
    /// ([`crate::PlacementSpec`]) with its first prompt. Absent from a host that would leave
    /// them out, which the hub sends no such session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placed_attachments: bool,
    /// The providers the host can send images to with a prompt; the hub places a session with
    /// images on no other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_providers: Vec<Provider>,
}

/// An account of a host and how much of its limits it has left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountHeadroom {
    /// The account.
    pub account_id: AccountId,
    /// Its provider.
    pub provider: Provider,
    /// Percent of its tightest usage window left, 0 to 100; 0 while it is limited, absent
    /// when the host does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom: Option<u8>,
}

/// The scheduled run whose session a session is: on `session_created`, its head and the
/// hub's summary of it. The apps list such a session only in its job's run history, unless it
/// needs its user. A tracker task's run is no job's: its session carries none and is listed
/// as any other.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct RunRef {
    /// The job.
    pub schedule_id: ScheduleId,
    /// The run.
    pub run_id: RunId,
}

/// A run the hub offers a host with [`crate::HubMessage::OfferRun`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunOffer {
    /// The run.
    pub run_id: RunId,
    /// Its job or its task.
    #[serde(flatten)]
    pub run_for: RunFor,
    /// The job's name or the task's title, for the session's title.
    pub name: String,
    /// The prompt the run's session starts with.
    pub prompt: String,
    /// The project to work on.
    pub project_id: ProjectId,
    /// The provider to use; absent uses the project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// The model to use; absent uses the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The account to use; absent picks the provider's account failover would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<AccountId>,
    /// The permission mode to run in, capped by the host's `max_permission`.
    pub permission: PermissionMode,
    /// The person the session is for: who started a task, or the owner who made its
    /// tracker's project connection. Absent runs it as the host's first owner, as for a job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonId>,
    /// The branch on `origin` holding the run's last pushed checkpoint, for a run another
    /// host started: the new session continues from it. Absent for a fresh run, which starts
    /// from the project's default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
}

/// How a run a host took ended, or that it started, as [`crate::HostMessage::RunUpdate`]
/// reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunUpdate {
    /// The host started the run's session.
    Started {
        /// The session.
        session_id: SessionId,
    },
    /// The session finished.
    Done,
    /// The session failed.
    Failed {
        /// Why, for the job's owner.
        message: String,
    },
}

/// Why a host gives a run back with [`crate::HostMessage::ReleaseRun`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseReason {
    /// Every account of the run's provider on the host hit a limit.
    NoAccount,
    /// The host is shutting down.
    Stopping,
}

/// A schedule command a host carries to its hub for one of its people, sent with
/// [`crate::HostMessage::ScheduleCommand`]. The hub takes it only from a host its owner
/// owns, as its latest [`HostFacts`] say, and authorizes it as it would the person's own
/// client: owners change jobs, owners and members read them. It answers every one with
/// [`crate::HubMessage::ScheduleCommandResult`]; a hub older than this message skips it, so
/// the host hears nothing back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleCommand {
    /// Chosen by the host to match the answer.
    pub request_id: u64,
    /// The person the command is for: the one who prompted the session that asked, as the
    /// hub knows them.
    pub person: PersonId,
    /// The command.
    pub command: ScheduleCommandBody,
}

/// The schedule commands a host carries, each the client command of the same name, and the
/// placement commands, which the Scheduled jobs integration governs too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleCommandBody {
    /// `add_schedule`.
    AddSchedule {
        /// The job.
        spec: ScheduleSpec,
    },
    /// `list_schedules`.
    ListSchedules,
    /// `get_schedule`.
    GetSchedule {
        /// The job.
        schedule_id: ScheduleId,
    },
    /// `edit_schedule`.
    EditSchedule {
        /// The job.
        schedule_id: ScheduleId,
        /// Every field of it.
        spec: ScheduleSpec,
    },
    /// `pause_schedule`.
    PauseSchedule {
        /// The job.
        schedule_id: ScheduleId,
        /// Whether it is paused.
        paused: bool,
    },
    /// `run_schedule`.
    RunSchedule {
        /// The job.
        schedule_id: ScheduleId,
    },
    /// `delete_schedule`.
    DeleteSchedule {
        /// The job.
        schedule_id: ScheduleId,
    },
    /// `place_session`: create a session on the best machine, for the person.
    PlaceSession {
        /// What to create.
        spec: crate::PlacementSpec,
    },
    /// `list_placements`.
    ListPlacements,
    /// `cancel_placement`.
    CancelPlacement {
        /// The request.
        placement_id: crate::PlacementId,
    },
}

impl From<ScheduleCommandBody> for CommandBody {
    fn from(command: ScheduleCommandBody) -> Self {
        match command {
            ScheduleCommandBody::AddSchedule { spec } => CommandBody::AddSchedule { spec },
            ScheduleCommandBody::ListSchedules => CommandBody::ListSchedules,
            ScheduleCommandBody::GetSchedule { schedule_id } => {
                CommandBody::GetSchedule { schedule_id }
            }
            ScheduleCommandBody::EditSchedule { schedule_id, spec } => {
                CommandBody::EditSchedule { schedule_id, spec }
            }
            ScheduleCommandBody::PauseSchedule {
                schedule_id,
                paused,
            } => CommandBody::PauseSchedule {
                schedule_id,
                paused,
            },
            ScheduleCommandBody::RunSchedule { schedule_id } => {
                CommandBody::RunSchedule { schedule_id }
            }
            ScheduleCommandBody::DeleteSchedule { schedule_id } => {
                CommandBody::DeleteSchedule { schedule_id }
            }
            ScheduleCommandBody::PlaceSession { spec } => CommandBody::PlaceSession { spec },
            ScheduleCommandBody::ListPlacements => CommandBody::ListPlacements,
            ScheduleCommandBody::CancelPlacement { placement_id } => {
                CommandBody::CancelPlacement { placement_id }
            }
        }
    }
}

/// The hub's answer to a [`ScheduleCommand`], sent with
/// [`crate::HubMessage::ScheduleCommandResult`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleCommandResult {
    /// The command's `request_id`.
    pub request_id: u64,
    /// How it went.
    pub outcome: ScheduleCommandOutcome,
}

/// How a [`ScheduleCommand`] went: the result the person's own client would get, or why it
/// was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ScheduleCommandOutcome {
    /// Every job, answering `list_schedules`, as the `schedules` result.
    Schedules {
        /// Every job, ordered by name, then id.
        schedules: Vec<ScheduleSummary>,
    },
    /// A job and its run history, as the `schedule` result.
    Schedule {
        /// The job.
        schedule: Box<ScheduleSummary>,
        /// Its runs, newest first.
        runs: Vec<ScheduleRun>,
    },
    /// The run `run_schedule` fired, as the `schedule_run` result.
    ScheduleRun {
        /// The run.
        run: ScheduleRun,
    },
    /// A placed session, answering `place_session`, as the `placement` result.
    Placement {
        /// The request and where it stands.
        placement: crate::Placement,
    },
    /// Every placed session, answering `list_placements`, as the `placements` result.
    Placements {
        /// The requests, oldest first.
        placements: Vec<crate::Placement>,
    },
    /// `delete_schedule` or `cancel_placement` applied, as the `applied` result.
    Applied,
    /// The hub refused it and changed nothing: `forbidden` for a host its owner does not own,
    /// a person not on the hub, or a member changing a job; and as the client command is
    /// refused otherwise.
    Rejected {
        /// Why.
        error: ErrorInfo,
    },
}

impl ScheduleCommandOutcome {
    /// The outcome of a schedule command that answered `result`; `None` for a result no
    /// schedule command answers with.
    pub fn from_result(result: CommandResult) -> Option<Self> {
        Some(match result {
            CommandResult::Schedules { schedules } => Self::Schedules { schedules },
            CommandResult::Schedule { schedule, runs } => Self::Schedule { schedule, runs },
            CommandResult::ScheduleRun { run } => Self::ScheduleRun { run },
            CommandResult::Placement { placement } => Self::Placement { placement },
            CommandResult::Placements { placements } => Self::Placements { placements },
            CommandResult::Applied => Self::Applied,
            _ => return None,
        })
    }

    /// The outcome as the client command's result or error.
    pub fn into_result(self) -> Result<CommandResult, ErrorInfo> {
        match self {
            Self::Schedules { schedules } => Ok(CommandResult::Schedules { schedules }),
            Self::Schedule { schedule, runs } => Ok(CommandResult::Schedule { schedule, runs }),
            Self::ScheduleRun { run } => Ok(CommandResult::ScheduleRun { run }),
            Self::Placement { placement } => Ok(CommandResult::Placement { placement }),
            Self::Placements { placements } => Ok(CommandResult::Placements { placements }),
            Self::Applied => Ok(CommandResult::Applied),
            Self::Rejected { error } => Err(error),
        }
    }
}
