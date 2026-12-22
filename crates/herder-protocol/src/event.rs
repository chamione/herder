//! Durable session events: the records of herder's append-only per-session journal.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccountId, ApprovalId, ArtifactId, ArtifactVersionId, Attachment, HostId, ItemId,
    PermissionMode, Provider, QuestionId, SecretRequest, SecretStoreRequest, Seq, SessionId,
    ThreadLink, Timestamp, TurnId, TurnUsage, UserId,
};

/// One journal record: `seq` orders it within its session, `by` names the user who caused it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    /// Session whose journal holds this event.
    pub session_id: SessionId,
    /// Position in the session's journal, gap-free from 1.
    pub seq: Seq,
    /// When the daemon recorded the event.
    #[schemars(with = "crate::TimestampSchema")]
    pub at: Timestamp,
    /// User whose command caused the event; absent when the agent or the daemon caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<UserId>,
    /// What happened.
    pub body: EventBody,
}

/// Identifies a published web artifact version and records the head it was based on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactVersion {
    /// The stable identifier shared by all versions.
    pub artifact_id: ArtifactId,
    /// The immutable identifier of this version.
    pub version_id: ArtifactVersionId,
    /// The expected head for an edit. Absent for the first version of an artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version_id: Option<ArtifactVersionId>,
}

impl ArtifactVersion {
    /// Whether this publication's precondition matches the artifact's current head.
    ///
    /// The publisher must check this when advancing the head. A mismatch must leave the head
    /// unchanged. An already committed version can be returned separately on an exact retry.
    pub fn matches_head(&self, head: Option<&ArtifactVersionId>) -> bool {
        self.base_version_id.as_ref() == head
    }
}

/// What a durable event records.
///
/// A task is a primary session that spawns child sessions. Each child is a full session with
/// its own journal; the primary's journal records `child_spawned` and `child_reported`. A
/// child's approvals and questions are journaled in the child's own journal, whoever answers
/// them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventBody {
    /// The session exists: one repo, one worktree and branch, on this host; or, for a folder
    /// that is not a git repository with a commit, the folder itself and no branch.
    SessionCreated {
        /// Absolute path of the repository, or folder, on the host.
        repo: String,
        /// Absolute path of the session's worktree on the host; `repo` itself when it has no
        /// branch.
        worktree: String,
        /// Branch the session owns; absent for a session that works in `repo` itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Provider of the starting account.
        provider: Provider,
        /// Starting account.
        account_id: AccountId,
        /// Starting model, in the provider's own naming.
        model: String,
        /// Starting permission mode.
        permission_mode: PermissionMode,
        /// Primary session of the task this session is a child of; absent for a top-level session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<SessionId>,
        /// Host the parent runs on when it lives on another machine; absent when the parent,
        /// if any, is a session of this host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_host: Option<HostId>,
        /// Short label of the session's task, shown in the task tree.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// Whether the session stays on its account when it hits a limit; absent for the
        /// daemon's `[failover] pin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failover_pin: Option<bool>,
        /// Whether the session is a chat, about no project, working in a folder of its own
        /// under the daemon's data dir.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        chat: bool,
        /// The bot that started the session; absent when the apps or an agent did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::SessionOrigin>,
        /// The person whose personal agent the session is, a chat the hub started for them;
        /// absent for any other session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        personal_agent: Option<crate::PersonId>,
        /// The scheduled run whose session this is; absent for any other session. A child of
        /// a run's session carries none: it follows its primary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schedule_run: Option<crate::RunRef>,
    },
    /// The session's worktree had a branch checked out that the session had not had before.
    /// The session owns it from then on, including after its worktree is removed. The branch
    /// in `session_created` is the session's first and gets no event of its own.
    BranchCheckedOut {
        /// The branch, as a short name such as `herder/1a2b3c4d`.
        branch: String,
    },
    /// The session's status changed.
    SessionStatusChanged {
        /// New status.
        status: SessionStatus,
        /// When a usage-limited turn is retried. Present only while waiting_for_capacity
        /// means waiting for an account's limit reset rather than host admission.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "Option<crate::TimestampSchema>")]
        retry_at: Option<Timestamp>,
    },
    /// The agent started working on a prompt.
    TurnStarted {
        /// The new turn.
        turn_id: TurnId,
    },
    /// The turn finished normally.
    TurnCompleted {
        /// The finished turn.
        turn_id: TurnId,
        /// Tokens and cost of the turn; absent when the provider did not report them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TurnUsage>,
    },
    /// The turn was stopped by an interrupt command.
    TurnInterrupted {
        /// The stopped turn.
        turn_id: TurnId,
    },
    /// The turn ended with an error.
    TurnFailed {
        /// The failed turn.
        turn_id: TurnId,
        /// Why it failed.
        error: TurnError,
    },
    /// A complete item joined the transcript.
    ItemAdded {
        /// The item, in its final form.
        item: Item,
    },
    /// The agent is blocked until someone allows or denies a tool call.
    ApprovalRequested {
        /// The request, answered by this id.
        approval_id: ApprovalId,
        /// Turn that is blocked.
        turn_id: TurnId,
        /// Tool call item awaiting permission.
        tool_call_id: ItemId,
        /// One-line description of what the agent wants to do.
        summary: String,
        /// Who is asked first; a user can always answer, whatever the route.
        #[serde(default)]
        routed_to: Route,
        /// Why a child's request went straight to the user; absent when it follows the default route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<EscalationReason>,
        /// For an agent's `store_secret`, what to store; always routed to the user. Only an
        /// owner allows it, from an app: `get_secret_to_store`, then `put_secret` on the
        /// host's hub, then `confirm_secret_stored`. `answer_approval` may only deny it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<SecretStoreRequest>,
        /// For an agent's `request_secret`, the secret it asks the user to supply; always
        /// routed to the user. Only an owner supplies it, from an app: `put_secret` on the
        /// host's hub, then `confirm_secret_stored`. `answer_approval` may only decline it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_request: Option<SecretRequest>,
    },
    /// A request routed to the primary session now waits for the user.
    ApprovalEscalated {
        /// The escalated request.
        approval_id: ApprovalId,
        /// Why it was escalated.
        reason: EscalationReason,
        /// What the primary session told the user about it, as Markdown; absent when it said nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A user or the primary session answered an approval request, or the daemon closed it
    /// as `expired`.
    ApprovalResolved {
        /// The resolved request.
        approval_id: ApprovalId,
        /// How it was resolved.
        decision: ApprovalOutcome,
        /// Who answered; `by` names the user when it is a user. An `expired` request has no `by`
        /// and is `user`.
        #[serde(default)]
        answered_by: Answerer,
    },
    /// The agent is blocked until someone answers a question; cleared when its turn ends.
    QuestionAsked {
        /// The question, answered by this id.
        question_id: QuestionId,
        /// Turn that is blocked.
        turn_id: TurnId,
        /// The question, as Markdown.
        text: String,
        /// Answers to pick from; empty for a free-text answer.
        choices: Vec<String>,
        /// Whether several choices may be picked, answered with `choices`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi_select: bool,
        /// Who is asked first; a user can always answer, whatever the route.
        routed_to: Route,
        /// Why a child's question went straight to the user; absent when it follows the default route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<EscalationReason>,
    },
    /// A question routed to the primary session now waits for the user.
    QuestionEscalated {
        /// The escalated question.
        question_id: QuestionId,
        /// Why it was escalated.
        reason: EscalationReason,
        /// What the primary session told the user about it, as Markdown; absent when it said nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A user or the primary session answered a question.
    QuestionAnswered {
        /// The answered question.
        question_id: QuestionId,
        /// The answer.
        answer: Answer,
        /// Who answered; `by` names the user when it is a user.
        answered_by: Answerer,
    },
    /// This session spawned a child session for part of its task.
    ChildSpawned {
        /// The child, whose `session_created` names this session as its parent.
        child_session_id: SessionId,
        /// Host the child runs on when it is another machine; absent when the child is a
        /// session of this host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_id: Option<HostId>,
        /// Short label of the child's task.
        task: String,
    },
    /// A child session finished a turn and reported back.
    ChildReported {
        /// The child.
        child_session_id: SessionId,
        /// The child's turn that ended.
        turn_id: TurnId,
        /// The child's final assistant message of that turn, or a short status when it failed.
        summary: String,
    },
    /// The model changed within the same provider.
    ModelSwitched {
        /// New model, in the provider's own naming.
        model: String,
    },
    /// The account changed within the same provider; `by` is absent when the daemon rotated
    /// the session off an account that hit its limit.
    AccountSwitched {
        /// New account.
        account_id: AccountId,
    },
    /// The session moved to another provider by transcript replay, at a user's request; a
    /// failover never changes the provider.
    ProviderSwitched {
        /// New provider.
        provider: Provider,
        /// New account, of that provider.
        account_id: AccountId,
        /// New model, in that provider's own naming.
        model: String,
    },
    /// The permission mode changed.
    PermissionModeChanged {
        /// New permission mode.
        mode: PermissionMode,
    },
    /// A pull request is now tracked for the session; `by` is absent when auto-detected.
    PrLinked {
        /// The pull request as first seen.
        pr: PullRequest,
    },
    /// A tracked pull request changed; carries its full new state.
    PrUpdated {
        /// The pull request as now seen.
        pr: PullRequest,
    },
    /// A pull request is no longer tracked for the session.
    PrUnlinked {
        /// Number of the pull request in the session's repository.
        number: u64,
    },
    /// The session's title changed; `by` names the user for a `user` or `ai_requested` title.
    TitleChanged {
        /// New title, as [`crate::clean_title`] returns it.
        title: String,
        /// Who chose it.
        source: TitleSource,
    },
    /// The session's summary changed: a sentence or two on its goal and where it stands, written
    /// by the small model that writes titles once a turn ends with nothing queued.
    SummaryChanged {
        /// New summary, as [`crate::clean_summary`] returns it.
        summary: String,
    },
    /// The session, a personal agent's hidden helper, was promoted to a visible top-level
    /// session of the agent's person, `by` the user who promoted it: it is no longer a child,
    /// and acts for them from here on.
    SessionPromoted {
        /// The personal agent's session it was a child of.
        from_parent: SessionId,
    },
    /// The session was forked here, `by` the user who forked it: the history before this event
    /// is that of the session it was forked from.
    SessionForked {
        /// The session it was forked from.
        from_session: SessionId,
        /// The host that session ran on.
        from_host: HostId,
    },
    /// The agent published an artifact with herder's `publish` tool: a screenshot, recording,
    /// page, log or any other file showing its work. Clients render it in the thread from the
    /// bytes `get_attachment` fetches, and offer `url` to open or share it anywhere.
    ArtifactPublished {
        /// Short label of the artifact.
        title: String,
        /// The file, kept on the session's host like a prompt's file; its name's extension
        /// tells its type.
        attachment: Attachment,
        /// Version metadata when this publication is backed by the hub's version history.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<ArtifactVersion>,
        /// Public link to the artifact, which anyone with it can open; absent when the project
        /// keeps its artifacts private.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// When `url` stops working; absent when it never expires or there is no `url`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "Option<crate::TimestampSchema>")]
        expires_at: Option<Timestamp>,
    },
    /// A chat thread was linked to the session, `by` the user who linked it; absent when a
    /// bot did, for a thread a message in its chat started or continued. The thread's messages
    /// reach the session from then on, and the bot posts the session's answers there. Linking
    /// a thread linked already changes nothing but its `url`.
    ThreadLinked {
        /// The thread.
        thread: ThreadLink,
    },
    /// An event type newer than this build; skip it.
    #[serde(other, skip_serializing)]
    #[schemars(skip)]
    Unknown,
}

impl EventBody {
    /// The images and files the event names, kept on the session's host for `get_attachment`:
    /// a prompt's, or a published artifact.
    pub fn attachments(&self) -> &[Attachment] {
        match self {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::UserMessage { attachments, .. } => attachments,
                _ => &[],
            },
            EventBody::ArtifactPublished { attachment, .. } => std::slice::from_ref(attachment),
            _ => &[],
        }
    }
}

/// Where a session stands, as shown in lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Waiting for a prompt.
    Idle,
    /// The agent is working, or waiting for its primary session to answer an approval or question.
    Running,
    /// A prompt waits for host capacity or its reported usage reset (retry_at); the turn starts, and the
    /// status becomes `running`, once it does. Survives a daemon restart, and the prompt keeps
    /// its place in the host's queue.
    WaitingForCapacity,
    /// Blocked on a user: an approval or question routed or escalated to the user, or a failed turn to act on.
    NeedsYou,
    /// Its account needs logging in again (`Account.needs_login`): prompts sent meanwhile are
    /// held in the queue instead of starting turns that would fail, and run in order once the
    /// account is logged in again or the session switches to another account.
    NeedsLogin,
    /// Cannot continue without intervention.
    Error,
    /// Put away by a user; read-only.
    Archived,
    /// Handed off to another host; read-only here.
    Moved,
    /// A status newer than this build.
    #[serde(other, skip_serializing)]
    #[schemars(skip)]
    Unknown,
}

/// Who chose a session's title.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    /// The daemon's automatic titler, unasked; it replaces only an earlier `auto` title.
    Auto,
    /// Generated from the conversation so far at a user's `retitle_session`, which `by` names.
    /// It replaces any earlier title, a `user` one too; the automatic titler leaves it alone.
    AiRequested,
    /// Typed by a user in `rename_session`; the automatic titler leaves it alone.
    User,
}

/// Why a turn failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnError {
    /// What kind of failure, which decides what can be done about it.
    pub class: ErrorClass,
    /// Human-readable detail from the provider or daemon.
    pub message: String,
}

/// Kind of turn failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// The account hit a usage limit; failover may move the session to another account.
    LimitReached,
    /// The account's endpoint could not be reached; failover may move the session to
    /// another account, as for `limit_reached`.
    Unreachable,
    /// The account's provider login is missing or expired.
    Auth,
    /// A temporary failure; retrying may succeed.
    Transient,
    /// A permanent failure; retrying will not help.
    Fatal,
}

/// Durable provenance for a message sent by another session on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentMessage {
    /// Session authenticated by the caller's MCP token, never supplied by its prompt.
    pub sender_session_id: SessionId,
    /// Caller-chosen stable delivery key, scoped to sender and destination.
    pub message_id: String,
    /// Trusted relay depth; a human-origin turn starts at zero.
    pub hop_count: u32,
    /// Maximum permissions this message may exercise, retained while queued.
    pub permission_ceiling: PermissionMode,
}

/// Why the daemon prompted an idle agent on its own: a follow-up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FollowUp {
    /// What prompted it.
    pub reason: FollowUpReason,
    /// Number of the pull request it is about, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// That pull request's head commit when the follow-up was sent, if it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

/// What prompted a follow-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpReason {
    /// The pull request's checks failed.
    CiFailed,
    /// The pull request's checks passed.
    CiPassed,
    /// The pull request no longer merges cleanly.
    Conflicting,
    /// A reviewer requested changes on the pull request.
    ChangesRequested,
    /// The agent stopped with its work unfinished.
    Stalled,
    /// A reason newer than this build.
    #[serde(other, skip_serializing)]
    #[schemars(skip)]
    Unknown,
}

/// One entry of the transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    /// Authenticated agent sender of a prompt. Only the daemon sets this; absent for humans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_message: Option<AgentMessage>,
    /// Why the daemon sent this `user_message` on its own. Only the daemon sets this; absent
    /// for prompts users and agents send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<FollowUp>,
    /// Spawning tool call for provider-native sub-agent content, in the same turn.
    /// None identifies the main conversation. This ancestry survives journal replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<ItemId>,
    /// The item. A `user_message` of the main conversation has the id of the queued prompt it
    /// journals.
    pub id: ItemId,
    /// Turn the item belongs to.
    pub turn_id: TurnId,
    /// The item's content.
    pub body: ItemBody,
}

/// Content of a transcript item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemBody {
    /// A prompt from a user; the author is the event's `by`.
    UserMessage {
        /// Prompt text.
        text: String,
        /// Images and files sent with the prompt, in order; `get_attachment` fetches their
        /// bytes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    /// Text the agent wrote to the user.
    AssistantMessage {
        /// Message text, as Markdown.
        text: String,
    },
    /// The agent's visible reasoning, when the provider exposes it.
    Reasoning {
        /// Reasoning text.
        text: String,
    },
    /// The agent invoked a tool.
    ToolCall {
        /// Tool name, in the provider's own naming.
        name: String,
        /// Tool arguments, as the provider sent them.
        input: serde_json::Value,
    },
    /// A tool finished.
    ToolResult {
        /// Tool call item this result answers.
        call_id: ItemId,
        /// Tool output text.
        output: String,
        /// Whether the tool reported failure.
        is_error: bool,
    },
    /// An item type newer than this build; skip it.
    #[serde(other, skip_serializing)]
    #[schemars(skip)]
    Unknown,
}

/// An answer to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Run the tool call once.
    Allow,
    /// Refuse the tool call.
    Deny,
}

/// How an approval request was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// The tool call ran once.
    Allow,
    /// The tool call was refused.
    Deny,
    /// Nobody answered before its turn ended or the daemon restarted; the agent no longer waits
    /// for it, and asks again in a later turn if it still needs to.
    Expired,
}

impl From<ApprovalDecision> for ApprovalOutcome {
    fn from(decision: ApprovalDecision) -> Self {
        match decision {
            ApprovalDecision::Allow => ApprovalOutcome::Allow,
            ApprovalDecision::Deny => ApprovalOutcome::Deny,
        }
    }
}

/// Who an approval request or question is put to first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// The primary session of the asking child's task.
    Primary,
    /// A user.
    #[default]
    User,
}

/// Why a child's approval request or question goes to the user instead of its primary session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EscalationReason {
    /// The primary session marked it as the user's decision.
    MarkedByPrimary,
    /// It exceeds what the primary session may decide.
    ExceedsAuthority,
    /// The primary session did not answer in time.
    Timeout,
}

/// Who answered an approval request or question.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answerer {
    /// A user, named by the event's `by`.
    #[default]
    User,
    /// The primary session of the asking child's task.
    Primary {
        /// The primary session.
        session_id: SessionId,
    },
}

/// An answer to a question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    /// A free-text answer.
    Text {
        /// Answer text.
        text: String,
    },
    /// One of the question's choices.
    Choice {
        /// Position of the choice in the question's `choices`, from 0.
        index: u32,
    },
    /// Several of a multi-select question's choices.
    Choices {
        /// Positions of the choices in the question's `choices`, from 0, in the order picked.
        indices: Vec<u32>,
    },
}

/// A GitHub pull request tracked for a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PullRequest {
    /// Number in the session's repository.
    pub number: u64,
    /// Web URL.
    pub url: String,
    /// Title.
    pub title: String,
    /// Branch the pull request merges from, as a short name; absent from events journaled
    /// before herder recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_branch: Option<String>,
    /// Commit the pull request's branch points at; absent from events journaled before herder
    /// recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// Review threads not yet resolved; absent from events journaled before herder recorded
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_threads: Option<u32>,
    /// Lifecycle state.
    pub state: PrState,
    /// Combined status of required checks.
    pub ci: CiStatus,
    /// Review verdict.
    pub review: ReviewStatus,
    /// Whether it can merge cleanly.
    pub mergeable: Mergeable,
}

/// Lifecycle state of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    /// Draft, not ready for review.
    Draft,
    /// Open for review.
    Open,
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
}

/// Combined status of a pull request's checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiStatus {
    /// No checks reported.
    None,
    /// Checks still running.
    Pending,
    /// Every check passed.
    Passing,
    /// At least one check failed.
    Failing,
}

/// Review verdict on a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// No review required or given.
    None,
    /// Waiting for a required review.
    Required,
    /// Approved.
    Approved,
    /// A reviewer requested changes.
    ChangesRequested,
}

/// Whether a pull request can merge cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    /// Merges cleanly.
    Clean,
    /// Has conflicts with its base.
    Conflicting,
    /// GitHub has not computed it yet.
    Unknown,
}
