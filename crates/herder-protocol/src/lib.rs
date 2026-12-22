//! Wire and protocol types shared by every herder component, and the JSON Schema generated from them.
//!
//! One WebSocket carries JSON text frames: [`ClientMessage`] from client to daemon and
//! [`ServerMessage`] from daemon to client. Both are internally tagged on `"type"`. Peers that
//! both say `deflate` in their hellos may also send binary frames of compressed messages, as
//! [`deflate`] describes.
//!
//! Evolution rules (protocol version 5):
//! - Adding a variant, or an optional field, is compatible and keeps [`PROTOCOL_VERSION`].
//! - Renaming or removing anything, or changing a field's type, bumps [`PROTOCOL_VERSION`].
//! - Receivers ignore unknown fields. Enums that grow over time ([`ServerMessage`],
//!   [`EventBody`], [`ItemBody`], [`SessionStatus`]) decode unknown tags to an `Unknown` variant
//!   that is absent from the schema and never sent; [`Provider`] keeps unknown names verbatim.

mod attachment;
pub mod bot_agents;
mod bots;
mod bytes;
mod client;
pub mod deflate;
mod event;
pub mod hub_sessions;
mod ids;
mod people;
mod personal_agent;
mod placement;
mod project;
mod provider_logins;
pub mod push;
pub mod relay;
pub mod remote;
pub mod remote_child;
pub mod replication;
mod resources;
mod schedules;
mod secrets;
mod server;
mod settings;
mod skills;
mod trackers;
mod types;
mod usage;
mod web_artifacts;

pub use attachment::{
    Attachment, FILE_MEDIA_TYPE, IMAGE_MEDIA_TYPES, IMAGE_NOT_BACKED_UP, Image, MAX_FILE_BYTES,
    MAX_FILE_NAME_BYTES, MAX_IMAGE_BYTES, MAX_PROMPT_ATTACHMENT_BYTES, PromptFile,
};
pub use bot_agents::{AgentPost, AgentPrompt, AgentPromptOutcome, AgentPromptResult, AgentStop};
pub use bots::{
    Bot, BotDefaults, BotError, BotFact, BotKind, BotMemory, BotPlace, BotState, BotStatus,
    BotUser, ChannelBinding, MAX_BOT_FACT_CHARS, MAX_BOT_FACTS, MAX_BOT_INSTRUCTIONS_BYTES,
    MAX_BOT_MEMORY_BYTES, SessionOrigin, ThreadLink,
};
pub use bytes::Bytes;
pub use client::{ClientHello, ClientMessage, Command, CommandBody, Cursor, HistoryPart, Relay};
pub use event::{
    AgentMessage, Answer, Answerer, ApprovalDecision, ApprovalOutcome, ArtifactVersion, CiStatus,
    ErrorClass, EscalationReason, Event, EventBody, FollowUp, FollowUpReason, Item, ItemBody,
    Mergeable, PrState, PullRequest, ReviewStatus, Route, SessionStatus, TitleSource, TurnError,
};
pub use hub_sessions::{
    HubMachine, HubSessions, HubSessionsOutcome, HubSessionsRequest, SessionAnswer,
    SessionAnswerBody, SessionAnswerOutcome, SessionAnswerResult, SessionMessage,
    SessionMessageOutcome, SessionMessageRefusal, SessionMessageResult,
};
pub use ids::{
    AccountId, ApprovalId, ArtifactEditId, ArtifactId, ArtifactVersionId, AttachmentId, BotId,
    BrowserSessionId, CommandId, DeviceId, FactId, HostId, ItemId, LedgerEntryId, PersonId,
    PlacementId, PromptId, QuestionId, RunId, ScheduleId, SessionId, TerminalId, TurnId, UserId,
};
pub use people::{
    AssertionResponse, CODE_ALPHABET, DeviceCard, HostChallenge, LeftoverDecision,
    MAX_DEVICE_CARDS, NewPerson, PASSKEY_CHALLENGE_SECS, PASSKEY_RP_ID, PasskeyAssertion,
    PasskeyChallenge, PasskeyCreation, PasskeyKey, PasskeyRegistration, PersonCard, PersonInfo,
    PersonPasskey, RefusedPasskey, RegistrationResponse, SignIn, SignInRefusal,
    bind_passkey_challenge, login_code, login_commitment,
};
pub use personal_agent::{
    DEFAULT_AGENT_NAME, LedgerEntry, LedgerEntrySpec, LedgerSession, LedgerStatus,
    MAX_AGENT_NAME_CHARS, MAX_AGENT_PROMPT_BYTES, MAX_LEDGER_ENTRIES, MAX_LEDGER_ENTRY_BYTES,
    MAX_PERSONAL_FACT_CHARS, MAX_PERSONAL_FACTS, PersonalAgent, PersonalAgentCommand,
    PersonalAgentCommandBody, PersonalAgentCommandResult, PersonalAgentOutcome, PersonalAgentStart,
    PersonalFact,
};
pub use placement::{
    PlacedSessionOutcome, PlacedSessionResult, PlacedSessionStart, Placement, PlacementSpec,
    PlacementState, WaitReason,
};
pub use project::{MAX_PROJECT_ICON_BYTES, PROJECT_ICON_MEDIA_TYPES, Project, ProjectId};
pub use provider_logins::{ProviderLogin, ProviderLoginState};
pub use push::{PUSH_CATEGORY, PUSH_HOST_KEY, PUSH_SESSION_KEY, PushEnvironment, PushRegistration};
pub use relay::{RelayError, RelayErrorCode, RelayRoute};
pub use remote::{
    CloudflareSettings, DEFAULT_WIREGUARD_PORT, RelayGrant, RemoteAccess, RemoteAccessSettings,
    RouteState, RouteStatus, SIGN_IN_PASS_TTL_SECONDS, SignInPass, WireGuardEnrollment,
    WireGuardOffer, WireGuardPass, WireGuardSettings,
};
pub use remote_child::{
    ChildCommand, ChildCommandBody, ChildCommandOutcome, ChildCommandResult, ChildRefusal,
    ChildRequest, ChildRequestRef, ChildSpawn, ChildSpawnOutcome, ChildSpawnResult, ChildUpdate,
    ChildUpdateBody, Need,
};
pub use replication::{
    ArtifactEdit, ArtifactEditStatus, ArtifactEditVersion, ArtifactPublishRefusal, AttachmentData,
    Batch, HostHello, HostMessage, HostSecretFetch, HubHello, HubMessage, JournalRecord,
    MAX_ARTIFACT_EDIT_VERSIONS, MAX_BATCH_EVENTS, REPLICATION_VERSION, RawEventBody, RejectReason,
    ReplicationError, ReplicationErrorCode, SecretFetch, SessionSummary,
};
pub use resources::{Constraint, Container, ContainerState, HostResources, Pressure, SessionUsage};
pub use schedules::{
    AccountHeadroom, DEFAULT_SCHEDULE_DEADLINE_SECS, HostFacts, ReleaseReason, RunOffer, RunRef,
    RunState, RunUpdate, Schedule, ScheduleCommand, ScheduleCommandBody, ScheduleCommandOutcome,
    ScheduleCommandResult, ScheduleRun, ScheduleSpec, ScheduleSummary, ScheduleTime, ScheduledJobs,
};
pub use secrets::{
    FetchedSecret, HostSecretsState, MAX_SECRET_AUDIT_ENTRIES, MAX_SECRET_DESCRIPTION_CHARS,
    MAX_SECRET_NAME_BYTES, MAX_SECRET_VALUE_BYTES, SecretAccess, SecretError, SecretErrorCode,
    SecretInfo, SecretRef, SecretRequest, SecretSet, SecretStoreRequest, SecretValue,
    is_valid_secret_name, is_valid_secret_purpose, is_valid_secret_set_name,
};
pub use server::{
    Account, ApprovalRequest, BrowserSession, CommandResult, DirectoryEntry, ErrorCode, ErrorInfo,
    FailoverSettings, FleetHost, HostNeed, HostReplication, HostUsage, HubStatus, HubVolume,
    LinkedHub, ProviderStatus, QueuedPrompt, Role, ServerHello, ServerMessage, SessionHead,
    Terminal, TerminalPurpose, UsageWindow, UserDevice, UserInfo,
};
pub use settings::{
    BackupSettings, DaemonSettings, FollowUpSettings, HERDER_MCP_SERVER, HubWorkSettings,
    LogFormat, LogSettings, McpServerSettings, McpTransport, ProjectDiscovery, ProviderBinary,
    ResourceSettings, TelemetrySettings, TitleSettings, UpdateStage, UpdateWhen,
    is_valid_mcp_server_name,
};
pub use skills::{
    AccountSkills, HubSkill, LibrarySkill, MAX_SKILL_BYTES, MAX_SKILL_NAME_CHARS, ProviderReload,
    SessionSkill, SkillFile, SkillReload, SkillSource, SkillWrite, SkillWriteBody,
    SkillWriteOutcome, SkillWriteResult, SkillsStatus, is_valid_skill_name,
};
pub use trackers::{
    ConnectionMethod, ConnectionScope, DEFAULT_JIRA_JQL, DEFAULT_TASK_TEMPLATE,
    DEFAULT_TASKS_AT_ONCE, ProjectTaskSettings, RunFor, TaskRef, TaskSection, TaskSource,
    TaskState, Tracker, TrackerAuth, TrackerConnection, TrackerIntegration, TrackerList,
    TrackerProject, TrackerTask,
};
pub use types::{PermissionMode, Provider, clean_summary, clean_title};
pub use usage::{
    FailoverTotal, HubFailoverTotal, HubUsageTotal, TurnUsage, UsagePeriod, UsageTotal,
};
pub use web_artifacts::{
    PublishedArtifact, WebArtifactSettings, WebArtifactStorage, WebArtifacts, WebArtifactsCheck,
    WebArtifactsProbe,
};

/// Wire protocol version, exchanged in both hellos; peers with different versions disconnect.
///
/// Like a semver major version, it changes only when the protocol cannot change compatibly,
/// because a bump cuts every app on an older release off its daemons. A change that can
/// keep older peers working does so, and leaves this alone (`AGENTS.md`, Product rules).
pub const PROTOCOL_VERSION: u32 = 6;

/// Most bytes one WebSocket message a client sends may have. A client does not send a larger
/// one: it fails the command it carries instead. A daemon sent one refuses it unread.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Most events `get_latest_events` answers with: enough for an app's first screen of a
/// session.
pub const LATEST_EVENTS: usize = 100;

/// Most bytes of JSON the events `get_latest_events` answers with take together, unless the
/// latest alone takes more: a few screenfuls, which a link of 25 kB a second carries in under
/// three seconds.
pub const LATEST_EVENTS_BYTES: usize = 64 * 1024;

/// Most characters a session title may have.
pub const MAX_TITLE_CHARS: usize = 80;

/// Most characters a session summary may have.
pub const MAX_SUMMARY_CHARS: usize = 400;

/// Most turns a host may be set to run at once with `set_resource_limits`.
pub const MAX_TURNS_LIMIT: u32 = 64;

/// Per-session sequence number of a durable event: starts at 1 and increases by 1 per event.
pub type Seq = u64;

/// Point in time on the wire, an RFC 3339 UTC timestamp.
pub type Timestamp = jiff::Timestamp;

/// Schema of a [`Timestamp`] field, named with `#[schemars(with = "TimestampSchema")]`.
///
/// schemars implements `JsonSchema` only for jiff 0.2, so this spells out the same inline
/// schema it gives that `Timestamp`, keeping the published schema unchanged.
pub struct TimestampSchema;

impl schemars::JsonSchema for TimestampSchema {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Timestamp".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "jiff::Timestamp".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "date-time"
        })
    }
}

/// JSON Schema for every message a client sends.
pub fn client_schema() -> schemars::Schema {
    schemars::schema_for!(ClientMessage)
}

/// JSON Schema for every message the daemon sends.
pub fn server_schema() -> schemars::Schema {
    schemars::schema_for!(ServerMessage)
}

/// JSON Schema for every message a host sends the hub.
pub fn host_schema() -> schemars::Schema {
    schemars::schema_for!(HostMessage)
}

/// JSON Schema for every message the hub sends a host.
pub fn hub_schema() -> schemars::Schema {
    schemars::schema_for!(HubMessage)
}

/// JSON Schema for the body of the hub's refusal of a relay connection.
pub fn relay_error_schema() -> schemars::Schema {
    schemars::schema_for!(RelayError)
}
