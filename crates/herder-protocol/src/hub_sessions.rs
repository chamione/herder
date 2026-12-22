//! Every session through the hub: what an agent's `overview` and `send_session` reach beyond
//! its own machine (`docs/specs/personal-agent.md`, It knows every session; Decided in P39.4).
//!
//! A host carries them over its replication connection for the person who prompted the
//! agent's session, as it carries schedule commands ([`crate::ScheduleCommand`]): a host's own
//! device is host-only on the hub and never a person. The hub takes them only from a host one
//! of its owners owns, as its latest [`crate::HostFacts`] say, and only for a person on the
//! hub.
//!
//! - [`HubSessionsRequest`] asks the hub for its session index as that person sees it, every
//!   other machine's sessions; the hub answers with [`HubSessions`].
//! - [`SessionMessage`] carries a `send_session` to a session on another machine. The hub
//!   forwards it, under a request id of its own, to the host that has the session now, which
//!   delivers it as it delivers one from a session of its own, for the person with their role
//!   there; its [`SessionMessageResult`] goes back the same way. The hub answers itself when
//!   the message goes nowhere.
//! - [`SessionAnswer`] carries an agent's answer to a question or an approval request of a
//!   session on another machine (`docs/specs/personal-agent.md`, Decided in P39.9). The hub
//!   forwards it as it forwards a [`SessionMessage`], and the host that has the session
//!   answers it for the person with their role there; its [`SessionAnswerResult`] goes back
//!   the same way.
//!
//! None of these carries an event or a client command: the receiving host writes the message
//! into its session's journal, and the hub writes nothing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AgentMessage, Answer, ApprovalDecision, ApprovalId, ErrorInfo, HostId, PersonId, QuestionId,
    SessionId, SessionSummary,
};

/// A host's request for the hub's session index, for one of its people.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubSessionsRequest {
    /// Chosen by the host to match the answer.
    pub request_id: u64,
    /// The person who prompted the session that asked, as the hub knows them.
    pub person: PersonId,
}

/// The hub's answer to a [`HubSessionsRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HubSessions {
    /// The request's `request_id`.
    pub request_id: u64,
    /// What the hub found.
    pub outcome: HubSessionsOutcome,
}

/// What a [`HubSessionsRequest`] got.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum HubSessionsOutcome {
    /// Every machine that replicates to the hub but the one that asked, with its sessions.
    Listed {
        /// Ordered by host id.
        machines: Vec<HubMachine>,
    },
    /// The hub refused: `forbidden` for a host none of its owners owns or a person not on
    /// the hub.
    Rejected {
        /// Why.
        error: ErrorInfo,
    },
}

/// A machine of the hub with the sessions it has now, as the hub's index holds them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HubMachine {
    /// The machine.
    pub host_id: HostId,
    /// Its display name.
    pub name: String,
    /// Whether it is connected to the hub now; a session on a machine that is not can be
    /// listed but not reached.
    pub online: bool,
    /// Its sessions, ordered by session id, archived ones included.
    pub sessions: Vec<SessionSummary>,
}

/// A `send_session` from one of a host's sessions to a session on another machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionMessage {
    /// Chosen by the sender to match the result: the sending host's own when it sends it, the
    /// hub's when the hub forwards it.
    pub request_id: u64,
    /// The person who prompted the sending session: the receiving host delivers it only for
    /// a person with a role there.
    pub person: PersonId,
    /// The session it is for.
    pub session_id: SessionId,
    /// The message.
    pub text: String,
    /// Its sender, key, relay depth and the most it may do, as the sending host worked them
    /// out from the sender's journal.
    pub message: AgentMessage,
}

/// How a [`SessionMessage`] went: the receiving host's answer, or the hub's own when it could
/// not forward it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionMessageResult {
    /// The message's `request_id`.
    pub request_id: u64,
    /// What happened.
    pub outcome: SessionMessageOutcome,
}

/// What became of a [`SessionMessage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SessionMessageOutcome {
    /// The session took it, as `send_session` reports it.
    Delivered {
        /// Whether it waits behind a running turn or a queued prompt.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queued: bool,
        /// Whether this sender and key were taken before; no second prompt was made.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        duplicate: bool,
    },
    /// It was not delivered.
    Refused {
        /// Why.
        reason: SessionMessageRefusal,
        /// What happened, for the agent.
        message: String,
    },
}

/// Why a [`SessionMessage`] was not delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum SessionMessageRefusal {
    /// No machine of the hub has the session.
    NotFound,
    /// The person may not, the session's permissions exceed the sender's, the relay limit
    /// is reached, or the key was used for other text.
    NotAllowed,
    /// The session's machine is not connected, or did not answer; retry later.
    HostBusy {
        /// Seconds to wait before retrying.
        retry_after_secs: u32,
    },
}

/// An agent's answer to a question or an approval request of a session on another machine,
/// as its `command` `answer_question` or `answer_approval` gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionAnswer {
    /// Chosen by the sender to match the result: the sending host's own when it sends it, the
    /// hub's when the hub forwards it.
    pub request_id: u64,
    /// The person the agent acts for: the receiving host answers only for a person with a
    /// role there, as that person.
    pub person: PersonId,
    /// The session that asked.
    pub session_id: SessionId,
    /// The answer.
    pub answer: SessionAnswerBody,
}

/// What a [`SessionAnswer`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionAnswerBody {
    /// A question.
    Question {
        /// The question.
        question_id: QuestionId,
        /// The answer.
        answer: Answer,
    },
    /// An approval request.
    Approval {
        /// The request.
        approval_id: ApprovalId,
        /// The decision.
        decision: ApprovalDecision,
    },
}

/// How a [`SessionAnswer`] went: the receiving host's answer, or the hub's own when it could
/// not forward it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionAnswerResult {
    /// The answer's `request_id`.
    pub request_id: u64,
    /// What happened.
    pub outcome: SessionAnswerOutcome,
}

/// What became of a [`SessionAnswer`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SessionAnswerOutcome {
    /// The session took the answer.
    Answered,
    /// It was not taken.
    Refused {
        /// Why: `not_found` also for a question or request the session does not have, and
        /// `not_allowed` also for one already answered.
        reason: SessionMessageRefusal,
        /// What happened, for the agent.
        message: String,
    },
}
