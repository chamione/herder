//! Children on other machines: task traffic the hub carries between a primary session's host
//! and the host that runs one of its children (`docs/specs/scheduled-jobs.md`, Agents place
//! their own work; `docs/remote-children.md` §4).
//!
//! Every message travels on the hosts' existing replication connections, in the same shape
//! both ways: the sending host gives it to the hub as a [`crate::HostMessage`], and the hub
//! forwards it unchanged as the [`crate::HubMessage`] of the same name to the host it is for.
//! The hub carries them only between hosts owned by the hub's owner, and hands a child only
//! to a host marked 24/7 ([`crate::HostFacts::always_on`]), while the hub's Scheduled jobs
//! integration is on.
//!
//! 1. The primary's host sends [`ChildSpawn`]. The hub picks a machine that has the project,
//!    meets the `needs` and has an account for the provider, and forwards it there. That host
//!    answers with a [`ChildSpawnResult`], which the hub forwards to the primary's host; the
//!    hub answers with a refusal itself when no machine is eligible.
//! 2. The primary's host sends each `send`, `answer` and `escalate` on the child as a
//!    [`ChildCommand`]; the child's host answers each with a [`ChildCommandResult`].
//! 3. The child's host sends a [`ChildUpdate`] for each report, status change and request
//!    for the primary. The primary's host acknowledges each with a cursor on the child's
//!    journal; on every reconnect the child's host sends again the updates after the last
//!    acknowledged seq, so none is lost, and the primary's host skips any it already took.
//!
//! None of these carries an event or a client command: the child's host writes the child's
//! journal, the primary's host writes the primary's, and the hub writes neither.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Answer, ApprovalDecision, ApprovalId, HostId, PermissionMode, ProjectId, Provider, QuestionId,
    Seq, SessionId, SessionStatus, TurnId,
};

/// A fact about a machine that work can require. The project and the provider are always
/// required besides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    /// The machine runs macOS.
    Macos,
    /// The machine runs Linux.
    Linux,
    /// The machine has Xcode installed.
    Xcode,
}

/// A primary session's request to start a child on another machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildSpawn {
    /// The child's session id, a new ULID chosen by the primary's host, so every later
    /// message names the child before it exists, and a re-sent spawn starts no second child.
    pub child_session_id: SessionId,
    /// The primary session of the task.
    pub parent_session_id: SessionId,
    /// The primary's host; the hub refuses a spawn naming any host but the sender.
    pub parent_host: HostId,
    /// The primary's project, the same id on every host that has it.
    pub project_id: ProjectId,
    /// The checkpoint of the primary's worktree taken at the spawn and pushed to `origin`:
    /// its commit, which the child's worktree starts from.
    pub checkpoint: String,
    /// Short label of the child's task.
    pub task: String,
    /// The child's first prompt.
    pub prompt: String,
    /// Vendor CLI that runs the child.
    pub provider: Provider,
    /// Model, in the provider's own naming; absent for the provider's default on the
    /// child's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Most the child may do; the child's host lowers it to its own cap for hub work.
    pub permission_ceiling: PermissionMode,
    /// Relay depth of the primary's turn that spawned it, as agent messages carry it.
    pub hop_count: u32,
    /// What the child's machine must have; empty when any eligible machine will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
}

/// How a [`ChildSpawn`] ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildSpawnResult {
    /// The child the spawn named.
    pub child_session_id: SessionId,
    /// The primary session the spawn named.
    pub parent_session_id: SessionId,
    /// Whether it started.
    pub outcome: ChildSpawnOutcome,
}

/// Whether a child started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ChildSpawnOutcome {
    /// The child's session exists on `host_id` and its first turn started or is queued.
    Created {
        /// The host that runs the child.
        host_id: HostId,
        /// Branch the child works on, in its host's clone of the project; absent when it
        /// works in the folder itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// No child was started.
    Refused {
        /// Why.
        reason: ChildRefusal,
        /// What happened, for the agent.
        message: String,
    },
}

/// Why a child was not started or a command on it not carried out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ChildRefusal {
    /// The hub found no connected machine that has the project, meets the needs and has an
    /// account for the provider, or the chosen machine refused the spawn as not allowed.
    NotAllowed,
    /// The child's machine is busy or unreachable; retry later.
    HostBusy {
        /// Seconds to wait before retrying.
        retry_after_secs: u32,
    },
    /// No such child, question or approval request on the child's host.
    NotFound,
    /// The question or approval request was already answered.
    AlreadyResolved,
}

/// A task command from the primary on its child.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildCommand {
    /// Chosen by the primary's host to match the result; unique among its pending commands.
    pub request_id: u64,
    /// The child.
    pub child_session_id: SessionId,
    /// The primary session sending it; the child's host refuses a command from any session
    /// but the child's parent.
    pub parent_session_id: SessionId,
    /// What to do.
    pub body: ChildCommandBody,
}

/// What a [`ChildCommand`] does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChildCommandBody {
    /// `send`: prompt the child, or queue the prompt behind its running turn.
    Send {
        /// The message.
        text: String,
        /// Relay depth of the primary's turn that sent it.
        hop_count: u32,
        /// Most the prompt may do.
        permission_ceiling: PermissionMode,
    },
    /// `answer` on a question.
    AnswerQuestion {
        /// The question.
        question_id: QuestionId,
        /// The answer.
        answer: Answer,
    },
    /// `answer` on an approval request.
    DecideApproval {
        /// The request.
        approval_id: ApprovalId,
        /// The decision.
        decision: ApprovalDecision,
    },
    /// `escalate`: hand a request to the user.
    Escalate {
        /// The request.
        request: ChildRequestRef,
        /// What the primary tells the user about it, as Markdown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// The child's host's answer to a [`ChildCommand`]; the hub sends one itself, refused as
/// `host_busy`, when the child's host is not connected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildCommandResult {
    /// The command's `request_id`.
    pub request_id: u64,
    /// The child.
    pub child_session_id: SessionId,
    /// How it went.
    pub outcome: ChildCommandOutcome,
}

/// How a [`ChildCommand`] went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ChildCommandOutcome {
    /// The child took it.
    Done {
        /// For a `send`, whether the prompt waits behind the child's running turn; false for
        /// every other command.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queued: bool,
    },
    /// It was not carried out.
    Refused {
        /// Why.
        reason: ChildRefusal,
        /// What happened, for the agent.
        message: String,
    },
}

/// What a child tells its primary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildUpdate {
    /// The child.
    pub child_session_id: SessionId,
    /// Its primary session.
    pub parent_session_id: SessionId,
    /// Its primary's host, where the hub delivers it.
    pub parent_host: HostId,
    /// Seq of the child's journal event this update comes from; updates of one child go in
    /// increasing seq, and the primary's host acknowledges them by it.
    pub seq: Seq,
    /// What happened.
    pub body: ChildUpdateBody,
}

/// What happened to a child.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChildUpdateBody {
    /// A turn ended: the primary's host writes `child_reported` into the primary's journal.
    Reported {
        /// The turn that ended.
        turn_id: TurnId,
        /// The child's final message of that turn, or a short status when it failed.
        summary: String,
        /// The child's status now.
        status: SessionStatus,
    },
    /// The child's status changed.
    Status {
        /// Its status now.
        status: SessionStatus,
    },
    /// The child asks the primary a question or for an approval.
    Requested {
        /// What it asks.
        request: ChildRequest,
    },
    /// A request is no longer open: answered, escalated to the user, or closed with its turn.
    Withdrawn {
        /// The request.
        request: ChildRequestRef,
    },
}

/// A child's open question or approval request for its primary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChildRequest {
    /// A question.
    Question {
        /// The question.
        question_id: QuestionId,
        /// The question, as Markdown.
        text: String,
        /// Answers to pick from; empty for a free-text answer.
        choices: Vec<String>,
        /// Whether several choices may be picked.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi_select: bool,
    },
    /// A tool call the child may not run unasked.
    Approval {
        /// The request.
        approval_id: ApprovalId,
        /// What the child wants to do.
        summary: String,
    },
}

/// A child's question or approval request, by id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChildRequestRef {
    /// A question.
    Question {
        /// The question.
        question_id: QuestionId,
    },
    /// An approval request.
    Approval {
        /// The request.
        approval_id: ApprovalId,
    },
}
