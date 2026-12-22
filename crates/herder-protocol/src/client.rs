//! Messages a client sends to the daemon.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccountId, Answer, ApprovalDecision, ApprovalId, Attachment, AttachmentId, BotId,
    BrowserSessionId, Bytes, CommandId, DaemonSettings, DeviceCard, DeviceId, Event, HostId, Image,
    LeftoverDecision, NewPerson, PasskeyAssertion, PermissionMode, PersonCard, PersonId,
    PersonPasskey, ProjectId, PromptFile, PromptId, Provider, QuestionId, Role, SecretRef,
    SecretValue, Seq, SessionId, SignIn, TerminalId, Timestamp, UpdateWhen, UsagePeriod, UserId,
};

/// A client-to-daemon message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First message on every connection.
    Hello(ClientHello),
    /// How a device the daemon does not know signs in, answering `sign_in_challenge`; the
    /// daemon then answers `hello`, or an error and closes the connection.
    SignIn(SignIn),
    /// Stream a session's events after a cursor, then live; replaces any existing subscription.
    Subscribe(Cursor),
    /// Stop streaming a session.
    Unsubscribe {
        /// Session to stop.
        session_id: SessionId,
    },
    /// Ask the daemon to change something.
    Command(Command),
    /// A barrier: the daemon answers `synced` with the same token once it handled every
    /// message sent before this one, so the lists sent after hello and the replay of every
    /// earlier subscription arrive before the answer.
    Sync {
        /// Chosen by the client to match the answer.
        token: String,
    },
}

/// Opening message of a client connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClientHello {
    /// Must equal the daemon's [`crate::PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Client name and version, for logs, e.g. `herder-tui/0.1.0`.
    pub client: String,
    /// Subscriptions to restore, each resuming after its last seen event.
    pub resume: Vec<Cursor>,
    /// One-time code from `herder pair`, sent by a device that is not paired yet; ignored once
    /// it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
    /// Set by a device the daemon may not know that signs in as a person: rather than refuse
    /// it, the daemon answers `sign_in_challenge`, and the device then sends `sign_in`. A
    /// device the daemon knows gets `hello` as usual.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
    /// Set by a client that signs passkey assertions when asked, as the apps do with Face ID:
    /// a command that needs one and has none is refused with `assertion_required`. Without
    /// it, as from a terminal, the daemon asks the person's other devices to approve it with
    /// an `approval_request`, and answers the command once they do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passkey: bool,
    /// Set by a client that reads binary frames of compressed messages
    /// ([`crate::deflate`]). Once the daemon's hello says `deflate` too, each side may send
    /// them, and the daemon sends its first after its hello.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deflate: bool,
}

impl CommandBody {
    /// Whether a person runs this only with a fresh assertion: opening or attaching a
    /// terminal, revoking a device, and every change to secrets; and the assertion it carries.
    /// The people commands carry theirs in a field of their own.
    pub fn fresh_assertion(&self) -> Option<Option<&PasskeyAssertion>> {
        match self {
            Self::OpenTerminal { assertion, .. }
            | Self::AttachTerminal { assertion, .. }
            | Self::RevokeDevice { assertion, .. }
            | Self::CreateSecretSet { assertion, .. }
            | Self::DeleteSecretSet { assertion, .. }
            | Self::PutSecret { assertion, .. }
            | Self::DeleteSecret { assertion, .. }
            | Self::GrantSecretSet { assertion, .. }
            | Self::RevokeSecretSet { assertion, .. }
            | Self::ConfirmSecretStored { assertion, .. } => Some(assertion.as_deref()),
            _ => None,
        }
    }

    /// Carries `signed` as the assertion [`CommandBody::fresh_assertion`] looks for; `false`
    /// for a command that takes none.
    pub fn sign(&mut self, signed: PasskeyAssertion) -> bool {
        match self {
            Self::OpenTerminal { assertion, .. }
            | Self::AttachTerminal { assertion, .. }
            | Self::RevokeDevice { assertion, .. }
            | Self::CreateSecretSet { assertion, .. }
            | Self::DeleteSecretSet { assertion, .. }
            | Self::PutSecret { assertion, .. }
            | Self::DeleteSecret { assertion, .. }
            | Self::GrantSecretSet { assertion, .. }
            | Self::RevokeSecretSet { assertion, .. }
            | Self::ConfirmSecretStored { assertion, .. } => {
                *assertion = Some(Box::new(signed));
                true
            }
            _ => false,
        }
    }
}

/// A position in a session's journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cursor {
    /// The session.
    pub session_id: SessionId,
    /// Last event seq the client holds; 0 for none.
    pub after_seq: Seq,
}

/// A request to change state, applied at most once per `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Command {
    /// Idempotency key: a resend with the same id is answered without being applied again.
    pub id: CommandId,
    /// What to do.
    pub body: CommandBody,
    /// The W3C trace context of the client's span the command runs under, as a `traceparent`
    /// header writes it (`00-<32 hex trace id>-<16 hex span id>-<2 hex flags>`): sent only by
    /// a client that shares diagnostics, so that the daemon's work on the command, and the
    /// turn a prompt starts, join the client's trace. A daemon that shares none, or before
    /// this field, ignores it, as it does a value it cannot parse. It names no person, host
    /// or content: two random ids and a sampling flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
}

/// Where a relayed history comes from: the host the client read it from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Relay {
    /// The host the session runs on.
    pub host_id: HostId,
    /// The session's project, as that host lists it; the fork works in this host's clone.
    pub project_id: ProjectId,
}

/// A part of a relayed history; see `upload_history`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryPart {
    /// Events of the session's journal, in seq order, following the parts before.
    Events {
        /// The events.
        events: Vec<Event>,
    },
    /// An image a prompt of the session carried, as `get_attachment` answers for it.
    Image {
        /// The image, as the prompt's `user_message` names it.
        attachment_id: AttachmentId,
        /// Its bytes.
        image: Image,
    },
    /// A file a prompt of the session carried, as `get_attachment` answers for it.
    File {
        /// The file, as the prompt's `user_message` names it.
        attachment: Attachment,
        /// Its bytes.
        data: Bytes,
    },
}

/// What a command asks for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandBody {
    /// Create a session on a new worktree and branch of a repository, named by exactly one of
    /// `repo` and `project_id`; or, with `chat`, a chat. A folder that is not a git repository
    /// with a commit gets no worktree or branch: the session works in the folder itself.
    CreateSession {
        /// Absolute path of the repository on the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// Project to work on, in its first clone on the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<ProjectId>,
        /// Whether the session is a chat, about no project: it works in a new folder of its
        /// own under the daemon's data dir, without a worktree or branch. Refused with `repo`,
        /// `project_id` or `branch`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        chat: bool,
        /// Branch to create; the daemon picks a name when absent. Refused for a folder that is
        /// not a git repository with a commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Account to run on. When absent: the available account of `provider` with the most
        /// room left in its usage windows, when `provider` is set; else the project's
        /// `default_account`, which then must be set; for a chat, the available account with
        /// the most room left of the first provider, in the daemon's account order, that has
        /// one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<AccountId>,
        /// Provider to run on, when `account_id` is absent; with `account_id`, it must be that
        /// account's provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<Provider>,
        /// Model to use; the provider's default when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Starting permission mode; the project's `default_permission_mode` when absent, else
        /// `ask`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<PermissionMode>,
        /// Whether the session stays on its account when it hits a limit instead of rotating
        /// to another account of its provider; the daemon's `[failover] pin` when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failover_pin: Option<bool>,
    },
    /// Archive a session: stop it and make it read-only. Its worktree stays, whatever it
    /// holds, and is removed three days later; its branches are kept.
    ArchiveSession {
        /// Target session.
        session_id: SessionId,
    },
    /// Bring an archived session back: go on in its worktree when it is still there, else
    /// recreate it at the path it had, on the session's own branch as archive kept it; and
    /// make the session writable again.
    UnarchiveSession {
        /// Target session.
        session_id: SessionId,
    },
    /// Promote a personal agent's hidden helper, one of its children, to a visible top-level
    /// session of the agent's person, which the agent watches from then on. Refused for a
    /// session that is not a personal agent's child. Answered with `applied`; the session
    /// journals `session_promoted`.
    PromoteSession {
        /// The helper.
        session_id: SessionId,
    },
    /// Set the session's title; archived and moved sessions refuse it.
    RenameSession {
        /// Target session.
        session_id: SessionId,
        /// New title, as [`crate::clean_title`] accepts it; stored trimmed.
        title: String,
    },
    /// Generate the session's title again from its conversation so far, replacing any title,
    /// a user's too. Accepted once the generation is started; the new title arrives as a
    /// `title_changed` with source `ai_requested`. Archived and moved sessions refuse it.
    RetitleSession {
        /// Target session.
        session_id: SessionId,
    },
    /// Fork a session onto this daemon's host: copy its history into a new session that goes
    /// on here, in a new worktree on a new branch restored from the session's latest
    /// checkpoint; owners only. With `relay`, the history is the one the caller uploaded with
    /// `upload_history`; without, the session is looked up on this daemon, else in the hub
    /// it replicates to, whether its own host is up or gone. The original is left as it is.
    /// Answered with `session_forked`; the fork's journal marks it with the event
    /// `session_forked`, `by` the forking user. A task's child cannot be forked.
    ForkSession {
        /// The session to fork, as this daemon, its hub or the relayed history has it.
        session_id: SessionId,
        /// Account the fork runs on; when absent, the session's account if this host has it,
        /// else its project's default account, else this host's first account of its provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<AccountId>,
        /// Where the history the caller uploaded comes from; absent to look the session up
        /// here or in the hub.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<Relay>,
    },
    /// Upload part of the history of another host's session, which the client read from that
    /// host, for a `fork_session` with `relay` to fork; owners only. Parts add up per user
    /// and session until that fork takes them; events starting at seq 1 start the upload over.
    /// Parts not forked within ten minutes of the last one are dropped. Each part stays well
    /// under a WebSocket message's size limit: a batch of events, or one image.
    UploadHistory {
        /// The session the history is of.
        session_id: SessionId,
        /// The part.
        part: HistoryPart,
    },
    /// Start a turn with a prompt.
    SendPrompt {
        /// Target session.
        session_id: SessionId,
        /// Prompt text.
        text: String,
        /// Images for the agent to see with the text; a provider that cannot take images
        /// refuses them as `unsupported`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
        /// Files for the agent to read: kept on the session's host, in a folder of the session
        /// outside its worktree, and named by path in a note appended to the text the agent
        /// gets. Every provider takes them. With `images`, at most
        /// [`crate::MAX_PROMPT_ATTACHMENT_BYTES`] together.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<PromptFile>,
    },
    /// Fetch the bytes of an image or file a prompt of the session carried; answered with
    /// `attachment`. It changes nothing, so a resend is answered afresh.
    GetAttachment {
        /// Session whose prompt carried it.
        session_id: SessionId,
        /// The image or file, as the prompt's `user_message` names it.
        attachment_id: AttachmentId,
        /// For a published Markdown or React artifact, fetch the page the hub's web viewer
        /// previews it with instead of its source: one self-contained `text/html` document
        /// with the libraries it uses inline and the viewer's content security policy, less
        /// its `sandbox`, in a `meta` element. The app shows it in a web view that runs
        /// scripts but loads nothing. Any other file comes as without it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Fetch the session's latest events, for an app to show the end of a long session at
    /// once while its journal replays from the start; answered with `latest_events`, ahead
    /// of the replays the connection has queued. It changes nothing, so a resend is answered
    /// afresh.
    GetLatestEvents {
        /// The session.
        session_id: SessionId,
    },
    /// The sessions the user has open on this client now, replacing those named before on
    /// the connection: the replays of their subscriptions go ahead of the others still
    /// waiting, then and on any later subscribe, so a reconnect brings what the user looks at
    /// up to date, and streaming live, first. Answered with `applied`; it changes nothing, so a
    /// resend is answered afresh.
    ShowSessions {
        /// The sessions shown, in any order; empty when none is.
        session_ids: Vec<SessionId>,
    },
    /// Stop the running turn.
    Interrupt {
        /// Target session.
        session_id: SessionId,
    },
    /// Drop a prompt from the session's queue without running it. Refused with `conflict`
    /// once it has started, and `not_found` for an unknown prompt.
    RemoveQueued {
        /// Target session.
        session_id: SessionId,
        /// The prompt, as the session's `queue` lists it.
        prompt_id: PromptId,
    },
    /// Move a prompt within the session's queue. Refused as `remove_queued` is, for either
    /// prompt.
    MoveQueued {
        /// Target session.
        session_id: SessionId,
        /// The prompt to move.
        prompt_id: PromptId,
        /// The queued prompt it is to run just before; absent moves it to the end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<PromptId>,
    },
    /// Run a queued prompt next, ahead of the rest, which stay queued in order: interrupts the
    /// running turn, or cancels a retry waiting for a usage limit to reset, as `interrupt`
    /// does. Refused as `remove_queued` is.
    SendQueuedNow {
        /// Target session.
        session_id: SessionId,
        /// The prompt to run next.
        prompt_id: PromptId,
    },
    /// Merge queued prompts into one, so they run as one turn. The merged prompt keeps the
    /// first listed prompt's id and place in the queue; the rest leave it. Its text is theirs,
    /// in the listed order, with a blank line between them, and its images and files are
    /// theirs, in the same order, with each prompt's `[Image #N]` markers renumbered to count
    /// across the merged prompt's images. Refused as `remove_queued` is, for any listed prompt;
    /// and with `bad_request` for fewer than two prompts, a prompt listed twice, a prompt an
    /// agent sent, prompts different users sent, or images and files over
    /// [`crate::MAX_PROMPT_ATTACHMENT_BYTES`] together.
    MergeQueued {
        /// Target session.
        session_id: SessionId,
        /// The prompts to merge, as the session's `queue` lists them, in the order their texts
        /// are to follow each other.
        prompt_ids: Vec<PromptId>,
    },
    /// Change the model within the current provider.
    SetModel {
        /// Target session.
        session_id: SessionId,
        /// New model, in the provider's own naming.
        model: String,
    },
    /// Change the permission mode.
    SetPermissionMode {
        /// Target session.
        session_id: SessionId,
        /// New permission mode.
        mode: PermissionMode,
    },
    /// Answer a pending approval request as the user, whoever it is routed to.
    AnswerApproval {
        /// Target session.
        session_id: SessionId,
        /// Request to answer.
        approval_id: ApprovalId,
        /// The answer.
        decision: ApprovalDecision,
    },
    /// Answer a pending question as the user, whoever it is routed to.
    AnswerQuestion {
        /// Session that asked.
        session_id: SessionId,
        /// Question to answer.
        question_id: QuestionId,
        /// The answer.
        answer: Answer,
        /// Images to go with a `text` answer, as `send_prompt` takes them. No provider takes
        /// images with an answer, so the agent's answer says how many attachments follow, and
        /// they come as the session's next prompt, which runs right after the turn, ahead of
        /// the queue, and shows them in the transcript.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
        /// Files to go with a `text` answer, as `send_prompt` takes them; they follow it as
        /// `images` do.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<PromptFile>,
    },
    /// Move to another account of the same provider.
    SwitchAccount {
        /// Target session.
        session_id: SessionId,
        /// New account.
        account_id: AccountId,
    },
    /// Move to an account of another provider, replaying the transcript.
    SwitchProvider {
        /// Target session.
        session_id: SessionId,
        /// New account; its provider is the new provider.
        account_id: AccountId,
        /// Model to use; the new provider's default when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Track a pull request for the session.
    LinkPr {
        /// Target session.
        session_id: SessionId,
        /// Number of the pull request in the session's repository.
        number: u64,
    },
    /// Stop tracking a pull request for the session.
    UnlinkPr {
        /// Target session.
        session_id: SessionId,
        /// Number of the pull request in the session's repository.
        number: u64,
    },
    /// Stop and remove the containers and networks of a Compose project among the session's
    /// tracked containers; owners only.
    ComposeDown {
        /// Target session.
        session_id: SessionId,
        /// Compose project of one of the session's containers.
        project: String,
    },
    /// Open a shell in the session's worktree and attach to it; owners only, and a person
    /// with an assertion.
    OpenTerminal {
        /// Target session.
        session_id: SessionId,
        /// Width in columns.
        cols: u16,
        /// Height in rows.
        rows: u16,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// Add an account: run the provider's own login in its config dir, in a login terminal
    /// this connection is attached to; owners only. The account joins the account list once
    /// the provider reports the dir logged in, which may already be so.
    AddAccount {
        /// Id of the new account; unique on this daemon.
        account_id: AccountId,
        /// Provider to log in to.
        provider: Provider,
        /// Display label; the id when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Absolute config dir on the host, or one starting with `~/`; the daemon picks one
        /// in the home directory when absent. It may hold a login already, but not be another
        /// account's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_dir: Option<String>,
        /// Width in columns.
        cols: u16,
        /// Height in rows.
        rows: u16,
    },
    /// Add an endpoint account: the provider's CLI runs against `endpoint`, an API server
    /// such as a CLIProxyAPI or a local model server, with a client key instead of a login;
    /// owners only. The key is `key` itself, kept on this daemon, or `key_secret`, a secret
    /// granted to this host for its own use on its hub, such as the key the hub's
    /// CLIProxyAPI minted for this host, fetched when a session starts on the account.
    /// herder gives it a config dir of its own, needing no login. Answered with `applied` and
    /// `accounts`. Refused with `bad_request` for a taken id, an endpoint that is not an
    /// `http` or `https` URL, and neither or both of `key` and `key_secret`, and
    /// `unsupported` for a provider herder cannot point at an endpoint.
    AddEndpointAccount {
        /// Id of the new account; unique on this daemon.
        account_id: AccountId,
        /// Provider whose CLI runs on the account.
        provider: Provider,
        /// Display label; the id when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// API base URL the CLI is pointed at.
        endpoint: String,
        /// The endpoint's client key; never a provider login token. Kept in the daemon's
        /// config and never sent back to clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<SecretValue>,
        /// The secret on this host's hub holding the endpoint's client key, granted to this
        /// host for its own use; in place of `key`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_secret: Option<SecretRef>,
    },
    /// Remove an account from this daemon: drop it from the daemon's config and its account
    /// list; owners only. Its config dir stays on disk as it is: herder never reads, moves or
    /// deletes a provider's login. Answered with `applied` and `accounts`. Refused with
    /// `forbidden` for members, `bad_request` for an unknown account or one of the hub's
    /// logins, which leaves when its login is removed on the hub, and `conflict`, naming
    /// them, while unarchived sessions run on it or while a project, a bot or the titles
    /// name it in the config.
    RemoveAccount {
        /// Account to remove.
        account_id: AccountId,
    },
    /// Use the hub's logins in place of every account of this daemon its hub already provides
    /// (`Account.provided_by_hub`); owners only. Each leaves the daemon's config and its account
    /// list, as `remove_account` removes one, and every project's `default_account` naming one
    /// names the hub login that provides it instead. Config dirs stay on disk as they are:
    /// herder never reads, moves or deletes a provider's login. Sessions on them keep running;
    /// the next turn of each starts on the best available account of its provider. Answered
    /// with `applied` and `accounts`. Refused with `forbidden` for members, `bad_request` when
    /// the hub provides none of them, and `conflict` while a bot or the titles name one.
    UseHubAccounts,
    /// Install or update a provider's CLI on this host, in a terminal this connection is
    /// attached to; owners only. The command is the vendor's documented installer or updater.
    /// Refused with `forbidden` for members, `unsupported` when this OS has no recipe, and
    /// `bad_request` for a provider herder cannot run.
    InstallProvider {
        /// Provider whose CLI to install or update.
        provider: Provider,
        /// Width in columns.
        cols: u16,
        /// Height in rows.
        rows: u16,
    },
    /// Log an existing account in again: run the provider's own login in the account's
    /// config dir, or the CLI's default one when it has none, in a login terminal this
    /// connection is attached to; owners only. It never creates or removes the dir nor changes
    /// the daemon's config. Once the provider reports the dir logged in, failover may choose
    /// the account again and its usage is read afresh. Refused with `bad_request` for an
    /// unknown account and `unsupported` for a provider herder cannot log in to.
    LogInAccount {
        /// Account to log in again.
        account_id: AccountId,
        /// Width in columns.
        cols: u16,
        /// Height in rows.
        rows: u16,
    },
    /// Update an existing account's label, config directory, endpoint and role in rotation;
    /// owners only. The id, provider and kind (login or endpoint) stay fixed. Directory
    /// changes require all sessions on this daemon archived. Omit config_dir to use the
    /// provider's default login. Answered with applied and accounts. Refused with
    /// `bad_request` for an endpoint or key on a login account, a config dir on an endpoint
    /// account, or both `key` and `key_secret`.
    SetAccountSettings {
        /// Account to configure.
        account_id: AccountId,
        /// Display label (non-empty).
        label: String,
        /// Config directory on the host; never credentials.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_dir: Option<String>,
        /// Whether the account becomes fallback-only (see `Account.fallback`); absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback: Option<bool>,
        /// New API base URL of an endpoint account; absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint: Option<String>,
        /// New client key of an endpoint account, in place of its key or key secret; absent
        /// keeps it. Never sent back to clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<SecretValue>,
        /// New secret holding an endpoint account's client key, in place of its key or key
        /// secret; see `add_endpoint_account`. Absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_secret: Option<SecretRef>,
    },
    /// Change how many turns the host runs at once, live; owners only. Raising it starts
    /// waiting turns at once; lowering it stops no running turn, only new ones from starting.
    /// The daemon keeps it as `max_turns` in the `[resources]` table of its config and sends
    /// every client the new `host_resources`. Refused with `bad_request` outside 1 to
    /// [`MAX_TURNS_LIMIT`](crate::MAX_TURNS_LIMIT), and with `unsupported` on a hub.
    SetResourceLimits {
        /// Most turns running at once.
        max_turns: u32,
    },
    /// Read the daemon's settings as its config file holds them; owners only. Answered with
    /// `settings`. It changes nothing, so a resend is answered afresh.
    GetSettings,
    /// Change the daemon's settings to `settings`; owners only. Only the values that differ
    /// from the config file's are written, in place, keeping the rest of the file as it is.
    /// Answered with `settings`: a change to `resources.max_turns` applies at once, one to
    /// `mcp_servers` to each session's CLI from its next start, the rest once the daemon
    /// restarts. Refused with `bad_request`, changing nothing, when a value is out of range,
    /// names an unknown account, `listen` is not an address of this machine, or an MCP server
    /// is invalid or named twice.
    SetSettings {
        /// Every setting, as it is to be.
        settings: Box<DaemonSettings>,
    },
    /// Stop the daemon cleanly and start it again, so its config file applies in full;
    /// owners only. Answered with `applied` before it stops; clients reconnect as after any
    /// restart, and turns that were running resume as they do then.
    RestartDaemon,
    /// Update the daemon's herder to the latest release, as `herder update` does, and restart
    /// onto it; owners only, never an agent. Answered with `applied` once it started: its
    /// progress and outcome arrive as `daemon_update`, `restarting` before the daemon restarts
    /// its own service, and an installed hub's next to it. No new turn starts until then.
    /// Refused with `unsupported` when the daemon does not run as the service herder installed,
    /// or cannot write its binary, and with `conflict` while an update waits or runs already;
    /// a `now` sent while one waits for its turns to end starts it at once instead.
    UpdateDaemon {
        /// When to restart, which ends the turns running then.
        when: UpdateWhen,
    },
    /// Read the highest permission mode this host runs work from its hub in, and whether it is
    /// marked 24/7: the `[hub_work]` table of its config file. Owners only. Answered with `hub_work`. It changes nothing, so a resend is answered afresh. Refused with
    /// `unsupported` on a hub, which takes no work.
    GetHubWork,
    /// Set the highest permission mode this host runs work from its hub in, and whether it is
    /// marked 24/7; owners only.
    /// Written to the `[hub_work]` table of its config file and applied at once: the host
    /// reports it to its hub straight away, so the hub offers work by it from then on. A run the host holds already carries on. Answered with
    /// `hub_work`, as applied. Refused with `unsupported` on a hub, which takes no work, and
    /// with `internal` when the config file cannot be written, changing nothing.
    SetHubWork {
        /// The settings, replacing the host's.
        settings: crate::HubWorkSettings,
    },
    /// List a folder on the host, to pick a repository; owners only. Answered with
    /// `directory`. It changes nothing, so a resend is answered afresh.
    ListDirectory {
        /// Absolute path of the folder, or one starting with `~/`.
        path: String,
    },
    /// Register a repository, or any folder, on the host as a project, as a `[[project]]`
    /// entry of the daemon's config declaring its path; owners only. Answered with
    /// `project_added`. A path declared already is answered with its project.
    AddProject {
        /// Absolute path of the folder, or one starting with `~/`.
        path: String,
    },
    /// Clone a git repository into a new folder on the host and register the clone as a
    /// project, as `add_project` does; owners only. Answered with `project_added`. git
    /// authenticates as the host's user does, with its SSH keys or credential helpers; a GitHub
    /// repository the host cannot reach over SSH is cloned over HTTPS, with `gh`'s
    /// credentials when it has `gh`. Refused with `conflict` when `path` exists,
    /// `needs_developer_tools` when the host has no git, `needs_github` when GitHub refuses
    /// it, and `bad_request` when the clone fails otherwise; either way nothing is left
    /// behind.
    CloneProject {
        /// The repository: a git URL, or `owner/repo` for one on GitHub; a project's `remote`
        /// clones it onto another host.
        url: String,
        /// Absolute path of the folder to clone into, or one starting with `~/`; absent, the
        /// folder named after the repository in the host's projects dir.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Ask the host to install Apple's developer tools, which git comes with on macOS
    /// ([`crate::HostNeed::DeveloperTools`]): `xcode-select --install`, which shows Apple's
    /// installer on the host, for someone there to finish; owners only. Answered with
    /// `applied` once asked. Refused with `unsupported` on any other OS, and `conflict`
    /// when they are installed.
    InstallDeveloperTools,
    /// Replace a project's settings on this host, kept in its `[[project]]` entry of the
    /// daemon's config; owners only. An absent setting is cleared.
    SetProjectSettings {
        /// The project, one of this daemon's.
        project_id: ProjectId,
        /// Display name of the project; absent, blank or the last segment of its id goes back
        /// to that segment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Permission mode new sessions of the project start in when none is given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_permission_mode: Option<PermissionMode>,
        /// Account new sessions of the project use when none is given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_account: Option<AccountId>,
        /// Shell command run in each new worktree of the project before its session starts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        setup_command: Option<String>,
        /// Colour drawn behind the project's icon, as `#rrggbb`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_background: Option<String>,
        /// Keep the artifacts the project's sessions publish private, never uploaded for a
        /// public link.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private_artifacts: bool,
    },
    /// Stop managing a project on this host; owners only. Answered with `applied`; the
    /// project list without it follows. Its clones leave the daemon's `[[project]]` entries
    /// and are excluded from discovery, until `add_project` adds one again; nothing on disk is
    /// deleted. A project with live (not archived) sessions is refused with `conflict`;
    /// archived ones keep existing without a project.
    RemoveProject {
        /// The project, one of this daemon's.
        project_id: ProjectId,
    },
    /// Set or clear a project's uploaded icon on this host, kept in the daemon's data dir;
    /// owners only. An uploaded icon wins over the `[[project]]` entry's `icon` and over the
    /// files found in the clone. Answered with `applied`; the project list follows with the
    /// new `icon` and `icon_uploaded`. Refused with `bad_request` when the media type is not
    /// one of [`crate::PROJECT_ICON_MEDIA_TYPES`], or the data is empty or over
    /// [`crate::MAX_PROJECT_ICON_BYTES`].
    SetProjectIcon {
        /// The project, one of this daemon's.
        project_id: ProjectId,
        /// The image to use; absent clears the upload, so the icon is found in the clone again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<Image>,
    },
    /// Fetch a project's icon, the image its `icon` names; owners and members alike. Answered
    /// with `project_icon`, or refused with `not_found` when the project has none. It changes
    /// nothing, so a resend is answered afresh.
    GetProjectIcon {
        /// The project, one of this daemon's.
        project_id: ProjectId,
    },
    /// Add up the tokens and cost of the turns completed on this daemon's host over `period`,
    /// per account and model; owners and members alike. Answered with `usage_summary`. Each
    /// daemon answers for its own host; clients add the answers of their machines up. It
    /// changes nothing, so a resend is answered afresh.
    GetUsageSummary {
        /// The period, ending now.
        period: UsagePeriod,
    },
    /// Add up, on a hub, what each of its provider logins was used for over `period`, on every
    /// host that replicates to it, per host, model and UTC day, with each login's limit hits
    /// and failovers per host; owners only, as the logins are. Answered with `hub_usage`, from
    /// the journals the hosts replicate, which count each turn as the host's own
    /// `usage_summary` does. A daemon that is not a hub refuses it with `unsupported`. It
    /// changes nothing, so a resend is answered afresh.
    GetHubUsage {
        /// The period, ending now.
        period: UsagePeriod,
    },
    /// Say which hub this daemon is linked to; owners only. Answered with `hub_link`.
    /// It changes nothing, so a resend is answered afresh.
    GetHubLink,
    /// Link this host to a hub from now on, without a restart; owners only. The daemon
    /// connects to the hub at the first of `addresses` that answers and pairs with
    /// `pairing_code`; only once the hub accepted it does it keep the hub as the `[hub]`
    /// table of its config, and then replicates every session there with `backup` and fetches
    /// its sessions' secrets from it with `secrets`. Clients offer both on for a new link.
    /// Refused with `conflict` while it is linked to a hub already, as a host links to one
    /// hub at most, and with `unsupported` on a hub.
    LinkHub {
        /// The hub's addresses as `host:port`, tried in order.
        addresses: Vec<String>,
        /// SHA-256 of the hub's TLS certificate, lowercase hex.
        fingerprint: String,
        /// A host-only code from the hub's `pair_hub_host`.
        pairing_code: String,
        /// Whether the host replicates its sessions to the hub.
        backup: bool,
        /// Whether the host's sessions fetch secrets from the hub.
        secrets: bool,
    },
    /// Change what this host does with the hub it is linked to, without relinking: turning
    /// `backup` off stops replicating and on resumes it from where the hub left off; turning
    /// `secrets` off forgets every value held and refuses fetches. Owners only; answered with
    /// `applied`. Kept in the `[hub]` table of its config. Refused with `not_found` when it is
    /// linked to no hub, and with `unsupported` on a hub.
    SetHubLink {
        /// Whether the host replicates its sessions to the hub.
        backup: bool,
        /// Whether the host's sessions fetch secrets from the hub.
        secrets: bool,
    },
    /// Unlink this host from its hub: stop replicating and fetching secrets, and remove the
    /// `[hub]` table of its config; owners only. What the hub holds stays there. Refused
    /// with `not_found` when it is linked to no hub.
    UnlinkHub,
    /// Run a hub on this machine, next to this daemon, and link this host to it; owners
    /// only. The daemon does what `herder hub install` does: writes the hub's config and
    /// secrets key and installs and starts its service. It then links itself to the hub with
    /// `secrets` on and `backup` off, and opens the hub's window for its first owner.
    /// Answered with `ownership_claim`, the hub's, which the client claims it with on its
    /// own (`claim_ownership`). Refused with `conflict` when a hub is installed on this
    /// machine already or this host is linked to a hub, with `unsupported` on a hub or a
    /// daemon that installs no hub, and with `internal` when the service cannot be written or
    /// the hub does not start.
    InstallHub,
    /// Unpair a device and close its connections; owners only. Its user or person stays.
    /// Answered with `applied`. Refused with `not_found` when no such device is paired.
    RevokeDevice {
        /// The device.
        device_id: DeviceId,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// Mint a challenge for the caller's passkey to sign, which the people commands, the
    /// terminal commands that open or attach one, and the secret changes carry an assertion
    /// over. It works once, for [`crate::PASSKEY_CHALLENGE_SECS`]. A person also gets what to
    /// create another passkey of theirs from, for `add_passkey`; a per-daemon owner, moving to
    /// a person with `claim_users`, what to create their first from. Answered with
    /// `passkey_challenge`. Refused with `forbidden` for a per-daemon member.
    PasskeyChallenge,
    /// List the people of this daemon, each with their role, passkeys and devices; owners and
    /// members alike. Answered with `people`. It changes nothing, so a resend is answered
    /// afresh.
    ListPeople,
    /// Mint an invite that lets someone join this daemon as a person with `role`, registering
    /// their own passkey through it; owners only, with an assertion. Answered with `invite`.
    Invite {
        /// The role the invitee gets.
        role: Role,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Give `person_id` a role on this daemon; owners only, with an assertion. A person the
    /// daemon does not know yet is added from `person`, as another daemon lists them, which is
    /// how an app gives someone access to more machines. A role change closes their devices'
    /// connections, so they reconnect with the new one. Answered with `applied`. Refused with
    /// `not_found` for an unknown person without `person`, `bad_request` for a card with no
    /// usable passkey, and `conflict` when it would leave the daemon with no owner.
    SetPersonRole {
        /// The person.
        person_id: PersonId,
        /// Their new role.
        role: Role,
        /// Who they are, for a person this daemon does not know yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<PersonCard>,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Remove a person from this daemon: forget their passkeys, unpair their devices and close
    /// their connections; owners only, with an assertion. Answered with `applied`. Refused with
    /// `not_found` for an unknown person, and `conflict` when it would leave the daemon with no
    /// owner.
    RevokePerson {
        /// The person.
        person_id: PersonId,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Add a passkey to the caller's own person; owners and members alike. `assertion`, by one
    /// of the caller's passkeys over a fresh `passkey_challenge`, authorizes it. `passkey` is
    /// either one created just now from that challenge's `registration`, or one the caller
    /// registered on another daemon, as its `list_people` lists it, with an assertion by it
    /// over the same challenge: how an app spreads a new passkey to every daemon its person is
    /// on. Answered with `applied`. Refused with `forbidden` for a caller who is no person or
    /// a bad assertion, `bad_request` for a passkey of another person, and `conflict` for a
    /// passkey this daemon has already.
    AddPasskey {
        /// The passkey to add.
        passkey: Box<PersonPasskey>,
        /// An assertion by one of the caller's passkeys over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Remove one of the caller's own passkeys; owners and members alike. The assertion must
    /// be by another of their passkeys, one that stays. Answered with `applied`. Refused with
    /// `not_found` for a passkey the caller does not have, `conflict` for their last one, and
    /// `forbidden` for an assertion by the passkey being removed.
    RemovePasskey {
        /// The passkey's credential id, base64url, as `list_people` lists it.
        credential_id: String,
        /// An assertion by another of the caller's passkeys over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Make the caller's per-daemon user, an owner, the person `person`, with the users in
    /// `also`, which are the caller's on other machines claimed in the same pass: history
    /// under their ids then reads as the person's. Owners only. Answered with `claimed`.
    ClaimUsers {
        /// Who the caller becomes: a passkey registered now, or an existing one with an
        /// assertion over a fresh `passkey_challenge`.
        person: Box<NewPerson>,
        /// The caller's user ids on the other machines claimed with this one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        also: Vec<UserId>,
    },
    /// Settle a user `claimed` left over: make them the caller's person, or remove them;
    /// owners only, with an assertion. Answered with `applied`. Refused with `not_found` for
    /// a user that is not left over.
    DecideLeftover {
        /// The leftover user.
        user_id: UserId,
        /// What becomes of them.
        decision: LeftoverDecision,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Fold the person `from`, a duplicate of the caller, into the caller: their devices join
    /// the caller's, history attributed to them reads as the caller's, and they are removed.
    /// Owners only, as a person. The assertion is by `from`'s passkey, proving the caller holds
    /// it; it may sign a batch of daemons' challenges, as a claim's does, so one Face ID folds
    /// them on every machine. Answered with `applied`. Refused with `not_found` for a person
    /// not on this daemon, `bad_request` for the caller themselves, and `forbidden` for an
    /// assertion by any other passkey.
    MergePerson {
        /// The duplicate.
        from: PersonId,
        /// An assertion by `from`'s passkey over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Approve an `approval_request`: the device that asked does what it asked, once. The
    /// caller must be the person it acts for, with an assertion. Answered with `applied`.
    /// Refused with `not_found` once the request is closed.
    ApproveAction {
        /// The request.
        request_id: String,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Refuse an `approval_request`; the device that asked is told so. Answered with
    /// `applied`. Refused with `not_found` once the request is closed.
    RefuseAction {
        /// The request.
        request_id: String,
    },
    /// Approve the waiting `start_login` whose code the caller's app shows, signing that
    /// device in as the caller; any person, with an assertion. Answered with `login_approved`.
    /// Refused with `not_found` for a code no login is waiting with.
    ApproveLogin {
        /// The code, as the terminal shows it; case and separators do not matter.
        code: String,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Trust `device`, a device of the caller's person as their hub lists it, here: it is
    /// listed under the caller's person and connects with its key as any device of theirs,
    /// with no sign-in of its own. How an app turns a machine back on for a device of yours
    /// (`docs/remote-access.md`, A new machine joins every device of yours). Any person, for
    /// themselves only, with an assertion. Answered with `applied`. Refused with
    /// `bad_request` for a fingerprint that is not 64 hex digits, and `conflict` for a device
    /// this daemon knows already.
    TrustDevice {
        /// The device.
        device: DeviceCard,
        /// An assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// Look up a pending browser sign-in by its display code. Hub-local and available
    /// to signed-in owner and member persons. Answered with `browser_login_request`.
    /// Unknown, expired, and already approved codes return `not_found`.
    InspectBrowserLogin {
        /// The display code shown in the browser.
        code: String,
    },
    /// Approve one pending browser sign-in as the caller, a signed-in owner or member
    /// person on this hub. Answered with `applied`. Approval consumes the code once
    /// and lets only the initiating browser claim a session before the request expires.
    /// Unknown, expired, and already approved codes return `not_found`. A mismatch
    /// with the displayed hostname or expiry returns `conflict`.
    ApproveBrowserLogin {
        /// The display code shown in the browser.
        code: String,
        /// The canonical web hostname confirmed by the caller.
        hostname: String,
        /// The request expiry from `browser_login_request` confirmed by the caller.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
        /// The caller's assertion over a fresh `passkey_challenge`.
        assertion: Box<PasskeyAssertion>,
    },
    /// List this hub's active browser sessions. A signed-in owner person sees all
    /// sessions and a signed-in member person sees only their own. Answered with
    /// `browser_sessions`.
    ListBrowserSessions,
    /// Revoke a browser session on this hub. A signed-in owner person may revoke any
    /// session and a signed-in member person may revoke their own. Answered with
    /// `applied`. Unknown, inactive, or out-of-scope IDs return `not_found`.
    RevokeBrowserSession {
        /// The session's management ID.
        session_id: BrowserSessionId,
    },
    /// On a hub, mint a one-time code that pairs a host to replicate here and only that,
    /// as `herder pair --host` does; owners only. Answered with `host_pairing`.
    PairHubHost {
        /// The host's name; the user its device acts as on the hub.
        host_name: String,
    },
    /// On a hub, unpair every device that replicates as `host_id`, closing its connections;
    /// owners only. The host's sessions stay on the hub. Refused with `not_found` when no
    /// paired device replicates as it.
    RevokeHubHost {
        /// The host.
        host_id: HostId,
    },
    /// On a hub, create an empty set of secrets; owners only. Answered with `applied`.
    /// Refused with `bad_request` for a name [`crate::is_valid_secret_set_name`] refuses,
    /// `conflict` when the set exists, and `unsupported` on a daemon that is not a hub.
    CreateSecretSet {
        /// The set's name.
        set: String,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, delete an empty set of secrets and its grants; owners only. Answered with
    /// `applied`. Refused with `not_found` for an unknown set, `conflict` while it holds
    /// secrets, and `unsupported` on a daemon that is not a hub.
    DeleteSecretSet {
        /// The set.
        set: String,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, create a secret in a set, or replace its description and value; owners
    /// only. The hub keeps the value encrypted and never sends it to a client. Answered with
    /// `applied`. Refused with `bad_request` for a name [`crate::is_valid_secret_name`]
    /// refuses or a description that is not one line of at most
    /// [`crate::MAX_SECRET_DESCRIPTION_CHARS`], `not_found` for an unknown set, and
    /// `unsupported` on a daemon that is not a hub.
    PutSecret {
        /// The set to keep it in.
        set: String,
        /// The secret's name, the environment variable a command gets it as.
        name: String,
        /// What it is for, on one line; agents read it to pick a secret.
        description: String,
        /// The value.
        value: SecretValue,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, delete a secret; owners only. Answered with `applied`. Refused with
    /// `not_found` for an unknown set or secret, and `unsupported` on a daemon that is not a
    /// hub.
    DeleteSecret {
        /// The secret's set.
        set: String,
        /// The secret's name.
        name: String,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, let a host fetch the secrets of a set for every session it runs, or, with
    /// `host_use`, for its own use, such as a bot's token, and not its sessions'; owners only.
    /// The two are separate grants. Answered with `applied`; granting it again changes
    /// nothing. Refused with `not_found` for an unknown set or a host that never replicated
    /// here, and `unsupported` on a daemon that is not a hub.
    GrantSecretSet {
        /// The set.
        set: String,
        /// The host.
        host_id: HostId,
        /// Whether the grant is for the host's own use rather than its sessions'.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        host_use: bool,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, stop a host fetching the secrets of a set for its sessions, or, with
    /// `host_use`, for its own use; owners only. Values the host fetched already stay in its
    /// memory until they expire. Answered with `applied`. Refused with `not_found` when the set is not granted to the host that way,
    /// and `unsupported` on a daemon that is not a hub.
    RevokeSecretSet {
        /// The set.
        set: String,
        /// The host.
        host_id: HostId,
        /// Whether the grant is the one for the host's own use.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        host_use: bool,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, list every set of secrets with its grants, and every secret without its
    /// value; owners only. Answered with `secrets`. It changes nothing, so a resend is answered
    /// afresh. Refused with `unsupported` on a daemon that is not a hub.
    ListSecrets,
    /// On a host, the value an agent's `store_secret` read for the open approval
    /// `approval_id` of `session_id`, for an owner's app to put on the hub; owners only.
    /// Answered with `secret_to_store`; it is neither journaled nor kept, and changes nothing,
    /// so a resend is answered afresh. Refused with `not_found` once the approval is not open
    /// or is not a `store_secret` one.
    GetSecretToStore {
        /// Session that asked.
        session_id: SessionId,
        /// The open `store_secret` approval.
        approval_id: ApprovalId,
    },
    /// On a host, allow an agent's `store_secret` or `request_secret` once the owner's app has
    /// put its value on the host's hub, in `set`: the approval resolves as allowed, the host
    /// deletes a `store_secret`'s file when the agent asked, and the agent learns the secret
    /// is stored. Owners only. Answered with `applied`; refused with `not_found` once the
    /// approval is not open or is neither a `store_secret` nor a `request_secret` one.
    ConfirmSecretStored {
        /// Session that asked.
        session_id: SessionId,
        /// The open `store_secret` or `request_secret` approval.
        approval_id: ApprovalId,
        /// The set the value was put in, which the owner may have picked over the agent's.
        set: String,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// On a hub, list the latest fetches of secrets by hosts, newest first, at most
    /// [`crate::MAX_SECRET_AUDIT_ENTRIES`]; owners only. Answered with `secret_audit`. It
    /// changes nothing, so a resend is answered afresh. Refused with `unsupported` on a daemon
    /// that is not a hub.
    ListSecretAudit {
        /// Only fetches older than this one, by its `id`, to page back; the latest when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
    },
    /// On a hub, schedule a job; owners only. Answered with `schedule`. Refused with
    /// `bad_request` for a cron expression that is not 5 fields, an unknown timezone or an
    /// empty name or prompt, and `unsupported` on a daemon that is not a hub. This and every
    /// other schedule command is refused with `unsupported` while the hub's Scheduled jobs
    /// integration is off (`set_scheduled_jobs`).
    AddSchedule {
        /// The job.
        spec: crate::ScheduleSpec,
    },
    /// On a hub, list every job with its next fire and latest run; owners and members.
    /// Answered with `schedules`. It changes nothing, so a resend is answered afresh. Refused
    /// with `unsupported` on a daemon that is not a hub.
    ListSchedules,
    /// On a hub, a job with its run history, newest first; owners and members. Answered with
    /// `schedule`. It changes nothing, so a resend is answered afresh. Refused with
    /// `not_found` for an unknown job, and `unsupported` on a daemon that is not a hub.
    GetSchedule {
        /// The job.
        schedule_id: crate::ScheduleId,
    },
    /// On a hub, replace what a job runs and when; owners only. Runs already fired keep what
    /// they had. Answered with `schedule`. Refused as `add_schedule` is, and with `not_found`
    /// for an unknown job.
    EditSchedule {
        /// The job.
        schedule_id: crate::ScheduleId,
        /// Every field of it, as `add_schedule` takes them.
        spec: crate::ScheduleSpec,
    },
    /// On a hub, stop a job firing until it is resumed, or with `paused` false, resume it;
    /// owners only. Fires a paused job would have had are not caught up. Answered with
    /// `schedule`. Refused with `not_found` for an unknown job, and `unsupported` on a daemon
    /// that is not a hub.
    PauseSchedule {
        /// The job.
        schedule_id: crate::ScheduleId,
        /// Whether it is paused.
        paused: bool,
    },
    /// On a hub, fire a job now, paused or not; owners only. Answered with `schedule_run`,
    /// the new run, which is recorded `skipped` while the job's previous run is active.
    /// Refused with `not_found` for an unknown job, and `unsupported` on a daemon that is not
    /// a hub.
    RunSchedule {
        /// The job.
        schedule_id: crate::ScheduleId,
    },
    /// On a hub, delete a job and its run history; owners only. Its running run's session
    /// carries on as any other. Answered with `applied`. Refused with `not_found` for an
    /// unknown job, and `unsupported` on a daemon that is not a hub.
    DeleteSchedule {
        /// The job.
        schedule_id: crate::ScheduleId,
    },
    /// On a hub, read whether the Scheduled jobs integration is on; owners and members.
    /// Answered with `scheduled_jobs`. It changes nothing, so a resend is answered afresh.
    /// Refused with `unsupported` on a daemon that is not a hub.
    GetScheduledJobs,
    /// On a hub, turn the Scheduled jobs integration on or off; owners only. While it is on,
    /// its runs and children with `needs` go to the hub's owners' machines marked 24/7
    /// (`always_on` in `set_hub_work`). Turning it on catches up no fire from while it was
    /// off; turning it off takes back the runs offered and not taken, and runs already taken
    /// carry on. Answered with `scheduled_jobs`. Refused with `unsupported` on a daemon that
    /// is not a hub.
    SetScheduledJobs {
        /// Whether it is on.
        enabled: bool,
    },
    /// On a hub, read a tracker integration: whether it is on, and its project connection and
    /// the asking person's own, as status only; owners and members. Answered
    /// with `tracker_integration`. It changes nothing, so a resend is answered afresh. Refused
    /// with `unsupported` on a daemon that is not a hub.
    GetTrackerIntegration {
        /// The tracker.
        tracker: crate::Tracker,
    },
    /// On a hub, turn a tracker integration on or off; owners only. Its tasks run on the
    /// hub's owners' machines marked 24/7, as scheduled runs do. Turning it off runs no new
    /// task; runs already taken carry on. Answered with `tracker_integration`. Refused with
    /// `unsupported` on a daemon that is not a hub.
    SetTrackerIntegration {
        /// The tracker.
        tracker: crate::Tracker,
        /// Whether it is on.
        enabled: bool,
    },
    /// On a hub, connect the asking person's own account to a tracker, or with `project`,
    /// the hub's project connection, owners only; replaces the connection there was. OAuth is
    /// answered with `tracker_authorize`, the address to sign in at, and the connection is
    /// made once the hub receives the callback; an API token with `tracker_integration`.
    /// Refused with `bad_request` for an API token for Basecamp or for the person's own
    /// connection, `not_found` for a secret the hub does not hold, and `unsupported` for OAuth
    /// on a hub whose owner has not set up the tracker's OAuth app, or on a daemon that is not
    /// a hub.
    ConnectTracker {
        /// The tracker.
        tracker: crate::Tracker,
        /// Which connection.
        scope: crate::ConnectionScope,
        /// How it signs in.
        auth: crate::TrackerAuth,
    },
    /// On a hub, remove the asking person's own connection to a tracker, or with `project`
    /// the project connection, owners only, and delete its tokens. Answered with
    /// `tracker_integration`; one already gone is answered the same. Refused with
    /// `unsupported` on a daemon that is not a hub.
    DisconnectTracker {
        /// The tracker.
        tracker: crate::Tracker,
        /// Which connection.
        scope: crate::ConnectionScope,
    },
    /// On a hub, list the projects on a tracker the project connection sees, with their
    /// Basecamp to-do lists: what an owner picks sources from; owners only. Answered with
    /// `tracker_projects`. It changes nothing, so a resend is answered afresh. Refused with
    /// `unsupported` while the integration is off or has no project connection, or on a
    /// daemon that is not a hub.
    ListTrackerProjects {
        /// The tracker.
        tracker: crate::Tracker,
    },
    /// On a hub, read where a herder project takes its tasks from and how they run; owners
    /// and members. A project never set is answered with its defaults. Answered with
    /// `task_settings`. Refused with `unsupported` on a daemon that is not a hub.
    GetTaskSettings {
        /// The herder project.
        project_id: crate::ProjectId,
    },
    /// On a hub, replace where a herder project takes its tasks from and how they run;
    /// owners only. Answered with `task_settings`. Refused with `conflict` for a tracker
    /// project another herder project takes its tasks from, `bad_request` for `at_once` of 0,
    /// and `unsupported` on a daemon that is not a hub.
    SetTaskSettings {
        /// Every field of them.
        settings: crate::ProjectTaskSettings,
    },
    /// On a hub, list the tasks the asking person sees: those assigned to them through their
    /// own connections, and the agent's on the projects they see, each with where it stands;
    /// owners and members. Answered with `tasks`. It changes nothing, so a resend is answered
    /// afresh. Refused with `unsupported` on a daemon that is not a hub.
    ListTasks,
    /// On a hub, run a task now, acting for the asking person, even one herder ran before;
    /// owners and members. It does not count toward its project's `at_once`. Answered with
    /// `task`, the task with its new run. Refused with `bad_request` for a task whose tracker
    /// project feeds no herder project and no `project_id` given, `conflict` while the task's
    /// run is going, `not_found` for a task the person cannot see, and `unsupported` while
    /// the tracker's integration is off, or on a daemon that is not a hub.
    StartTask {
        /// The tracker.
        tracker: crate::Tracker,
        /// The task's id on the tracker.
        task_id: String,
        /// The herder project to run it in; absent runs it in the one its tracker project
        /// feeds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<crate::ProjectId>,
    },
    /// On a hub, create a session on the best machine: the hub picks the host, by the
    /// placement rules of scheduled runs, and that host creates the session as the person
    /// asking and sends it `spec`'s prompt. Answered at once with `placement`: `starting` on
    /// the host picked, or `waiting` with why no machine takes it; the hub's `placements`
    /// then follows it to `placed`, with the session. It goes to a connected machine
    /// marked 24/7 that the person is an owner or member of, or, while none of those is
    /// marked, to any connected machine they are on; whatever the hub's integrations. A resend places a second session. Refused with `unsupported` on a
    /// daemon that is not a hub.
    PlaceSession {
        /// What to create.
        spec: crate::PlacementSpec,
    },
    /// On a hub, list the sessions asked for with `place_session` that wait or were placed in
    /// the last ten minutes, as `placements` sends them. Answered with `placements`. Refused
    /// with `unsupported` on a daemon that is not a hub.
    ListPlacements,
    /// On a hub, stop waiting for a machine for a `place_session` request: the person's own,
    /// or anyone's for an owner. One a host is already creating, or created, goes on. Answered
    /// with `applied`. Refused with `not_found` for no such waiting request, and with
    /// `unsupported` on a daemon that is not a hub.
    CancelPlacement {
        /// The request.
        placement_id: crate::PlacementId,
    },
    /// On a hub, list the provider logins its CLIProxyAPI holds, without their tokens;
    /// owners only. Answered with `provider_logins`. It changes nothing, so a resend is
    /// answered afresh. Refused with `unsupported` on a daemon that is not a hub, or a hub
    /// that runs no CLIProxyAPI.
    ListProviderLogins,
    /// On a hub, have its CLIProxyAPI start signing in to `provider`; owners only. Answered
    /// with `provider_login_started`, the URL to sign in at; the login waits five minutes for
    /// `complete_provider_login`. With `name`, it signs that login in again: once the
    /// provider signs in the same account, the proxy replaces the login's tokens in place, so
    /// it keeps its name, pin, label and fallback mark, and stays the same account on every
    /// host; a different account is refused when the login completes. Refused with
    /// `bad_request` for a provider the proxy cannot sign in to here (it can Claude and
    /// Codex) or that is not the named login's, `not_found` for a `name` the proxy does not
    /// hold, and `unsupported` as `list_provider_logins` is.
    StartProviderLogin {
        /// The provider.
        provider: crate::Provider,
        /// The login to sign in again, by its `name`; absent adds a new login.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// On a hub, finish a login `start_provider_login` started, with the address the
    /// browser was sent to once the owner signed in; owners only. The proxy trades the code in
    /// it for the login, which it keeps. Answered with `provider_logins` once the proxy holds
    /// the login. Refused with `bad_request` for an address with no code, `not_found` for a
    /// login that is not waiting (cancelled, timed out, or finished), `conflict` when the
    /// provider refused it, with its reason, and `unsupported` as `list_provider_logins` is.
    CompleteProviderLogin {
        /// The login, as `provider_login_started` named it.
        login_id: String,
        /// The address the browser was sent to, with the code and state in its query.
        redirect_url: String,
    },
    /// On a hub, stop a login `start_provider_login` started; owners only. Answered with
    /// `applied`. Refused with `not_found` for a login that is not waiting, and `unsupported`
    /// as `list_provider_logins` is.
    CancelProviderLogin {
        /// The login, as `provider_login_started` named it.
        login_id: String,
    },
    /// On a hub, name a provider login, or mark it fallback-only, for every host it is an
    /// account on; owners only. Answered with `provider_logins`. Refused with `bad_request` for
    /// a label longer than 64 characters, `not_found` for a login the proxy does not hold, and
    /// `unsupported` as `list_provider_logins` is.
    SetProviderLogin {
        /// The login, by its `name`.
        name: String,
        /// Its new label; an empty one goes back to its email. Absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Whether it becomes fallback-only; absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback: Option<bool>,
    },
    /// On a hub, have its CLIProxyAPI drop a provider login and its tokens; owners only.
    /// Answered with `applied`. Refused with `not_found` for a login it does not hold, and
    /// `unsupported` as `list_provider_logins` is.
    RemoveProviderLogin {
        /// The login, by its `name`.
        name: String,
    },
    /// Use the git repository at `url` as the skill library: the daemon replaces its checkout
    /// with a clone of it; owners only. The skills of a library that was the machine's own and
    /// that the repository lacks are added to it, committed and pushed. Answered with
    /// `applied`; `skills_status` follows.
    SetSkillsRepo {
        /// The repository's git URL, as `git clone` takes it.
        url: String,
    },
    /// Add a skill to the library, or replace one, with exactly `files`, committed, and pushed
    /// when the library has a repository; owners only. Answered with `applied` once pushed; `skills_status` follows, and the
    /// client sends `pull_skills` to its other machines. Refused with `bad_request` for a name
    /// [`crate::is_valid_skill_name`] refuses, files without a top-level `SKILL.md`, an
    /// invalid path, or files over [`crate::MAX_SKILL_BYTES`] together.
    PutSkill {
        /// The skill's name, its folder in the library.
        name: String,
        /// Every file of the skill's folder.
        files: Vec<crate::SkillFile>,
    },
    /// Remove a skill from the library, committed, and pushed when it has a repository; owners
    /// only. Answered as
    /// `put_skill` is; refused with `not_found` for a skill the library does not have.
    DeleteSkill {
        /// The skill.
        name: String,
    },
    /// Copy a skill folder out of another git repository into the library, named after the
    /// folder, committed, and pushed when the library has a repository; owners only. Answered as `put_skill` is; refused with
    /// `bad_request` when the folder has no `SKILL.md` or its name is not a valid skill name.
    ImportSkill {
        /// The repository to copy it from, as `git clone` takes it.
        git_url: String,
        /// The skill's folder within that repository; its top when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Pull the library into the daemon's checkout now; owners only. Answered with `applied`
    /// once pulled; `skills_status` follows with the new head, or the pull's error. Refused
    /// with `not_found` while the library has no repository.
    PullSkills,
    /// Enable or disable a library skill on this machine only; owners only. A disabled skill
    /// reaches no provider here. Answered with `applied`; `skills_status` follows. Refused with
    /// `not_found` for a skill the library does not have.
    SetSkillEnabled {
        /// The skill.
        name: String,
        /// Whether it is to be enabled.
        enabled: bool,
    },
    /// List the bots this daemon's host holds, as its config's `[[bots]]` entries configure
    /// them; owners only. Answered with `bots`. It changes nothing, so a resend is answered
    /// afresh. Refused with `unsupported` on a hub.
    ListBots,
    /// Add a bot, or replace the one with its `bot_id`, kept as a `[[bots]]` entry of the
    /// daemon's config; owners only. Answered with `applied`. Refused with `bad_request`,
    /// changing nothing, when an id is not valid, Slack's `app_token` is missing or
    /// Telegram's given, a person or channel is listed twice, or an account is unknown or not
    /// of the provider; and with `unsupported` on a hub.
    PutBot {
        /// The bot, as it is to be.
        bot: Box<crate::Bot>,
    },
    /// Remove a bot's `[[bots]]` entry, disconnecting it; owners only. Its tokens stay in the
    /// hub, and sessions keep their links to its threads. Answered with `applied`. Refused
    /// with `not_found` for an unknown bot, and `unsupported` on a hub.
    RemoveBot {
        /// The bot.
        bot_id: BotId,
    },
    /// Say how each bot's connection to its chat stands; owners only. Answered with
    /// `bot_status`. It changes nothing, so a resend is answered afresh. Refused with
    /// `unsupported` on a hub.
    GetBotStatus,
    /// Read what a bot remembers; owners only. Answered with `bot_memory`. It changes nothing,
    /// so a resend is answered afresh. Refused with `not_found` for an unknown bot, and
    /// `unsupported` on a hub.
    GetBotMemory {
        /// The bot.
        bot_id: BotId,
    },
    /// Add a fact to a bot's memory, or change the one `fact_id` names in its place; owners
    /// only. The text is made one line. Answered with `bot_memory`, as it is now. Refused with
    /// `bad_request`, changing nothing, when the text is empty, longer than
    /// `MAX_BOT_FACT_CHARS`, looks like a secret, or the memory would hold more than
    /// `MAX_BOT_FACTS` facts or `MAX_BOT_MEMORY_BYTES`; with `not_found` for an unknown bot
    /// or fact; and with `unsupported` on a hub.
    SetBotFact {
        /// The bot.
        bot_id: BotId,
        /// The fact to change; a new fact when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fact_id: Option<crate::FactId>,
        /// The fact.
        text: String,
    },
    /// Remove a fact from a bot's memory; owners only. Answered with `bot_memory`, as it is
    /// now. Refused with `not_found` for an unknown bot or fact, and `unsupported` on a hub.
    DeleteBotFact {
        /// The bot.
        bot_id: BotId,
        /// The fact.
        fact_id: crate::FactId,
    },
    /// Remove every fact from a bot's memory; owners only. Answered with `bot_memory`, then
    /// empty. Refused with `not_found` for an unknown bot, and `unsupported` on a hub.
    ClearBotMemory {
        /// The bot.
        bot_id: BotId,
    },
    /// On a hub, read the sender's own personal agent: its name, and the hub's default name
    /// and agent prompt; owners and members. Answered with `personal_agent`. It changes
    /// nothing, so a resend is answered afresh. Refused with `unsupported` on a daemon that is
    /// not a hub.
    GetPersonalAgent,
    /// On a hub, name the sender's own personal agent, or with no `name`, give it the hub's
    /// default again; owners and members. The name is made one line. Answered with
    /// `personal_agent`. Refused with `bad_request`, changing nothing, when the name is empty
    /// or longer than `MAX_AGENT_NAME_CHARS`; and with `unsupported` on a daemon that is not
    /// a hub.
    SetPersonalAgentName {
        /// The name; absent returns to the hub's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// On a hub, set the name every personal agent has until its person names it, and the
    /// agent prompt every personal agent gets; owners only. Answered with `personal_agent`,
    /// the sender's own. Refused with `bad_request`, changing nothing, when the name is empty
    /// or longer than `MAX_AGENT_NAME_CHARS`, or the prompt is longer than
    /// `MAX_AGENT_PROMPT_BYTES`; and with `unsupported` on a daemon that is not a hub.
    SetPersonalAgentDefaults {
        /// The default name.
        default_name: String,
        /// The agent prompt; empty for none.
        prompt: String,
    },
    /// On a hub, turn the Personal agent integration on or off; owners only. While it is on,
    /// every person on the hub has a personal agent, run on one of the hub's owners'
    /// machines marked 24/7 (`always_on` in `set_hub_work`); while it is off none runs, and
    /// the hub refuses messages from bots to one. Answered with `personal_agent`, the
    /// sender's own. Refused with `unsupported` on a daemon that is not a hub.
    SetPersonalAgentEnabled {
        /// Whether it is on.
        enabled: bool,
    },
    /// On a hub, read the sender's own personal agent ledger; owners and members. Answered
    /// with `ledger`. It changes nothing, so a resend is answered afresh. Refused with
    /// `unsupported` on a daemon that is not a hub.
    ListLedger,
    /// On a hub, add an entry to the sender's own ledger, or replace every field of the one
    /// `entry_id` names; owners and members. The goal is made one line. Answered with
    /// `ledger_entry`, the entry as kept. Refused with `bad_request`, changing nothing, when
    /// the goal is empty, the entry's text is longer than `MAX_LEDGER_ENTRY_BYTES`, or the
    /// ledger would hold more than `MAX_LEDGER_ENTRIES`; with `not_found` for an entry not in
    /// the sender's ledger; and with `unsupported` on a daemon that is not a hub.
    PutLedgerEntry {
        /// The entry to replace; a new entry when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_id: Option<crate::LedgerEntryId>,
        /// Every field of it.
        entry: crate::LedgerEntrySpec,
    },
    /// On a hub, remove an entry from the sender's own ledger; owners and members. Answered
    /// with `applied`. Refused with `not_found` for an entry not in the sender's ledger, and
    /// `unsupported` on a daemon that is not a hub.
    DeleteLedgerEntry {
        /// The entry.
        entry_id: crate::LedgerEntryId,
    },
    /// On a hub, read what the sender's own personal agent remembers about them; owners and
    /// members. Answered with `personal_memory`. It changes nothing, so a resend is answered
    /// afresh. Refused with `unsupported` on a daemon that is not a hub.
    GetPersonalMemory,
    /// On a hub, add a fact to the sender's own personal memory, or change the one `fact_id`
    /// names in its place; owners and members. The text is made one line. Answered with
    /// `personal_memory`, as it is now. Refused with `bad_request`, changing nothing, when the
    /// text is empty, longer than `MAX_PERSONAL_FACT_CHARS`, looks like a secret, or the
    /// memory would hold more than `MAX_PERSONAL_FACTS`; with `not_found` for a fact not in
    /// the sender's memory; and with `unsupported` on a daemon that is not a hub.
    SetPersonalFact {
        /// The fact to change; a new fact when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fact_id: Option<crate::FactId>,
        /// The fact.
        text: String,
    },
    /// On a hub, remove a fact from the sender's own personal memory; owners and members.
    /// Answered with `personal_memory`, as it is now. Refused with `not_found` for a fact not
    /// in the sender's memory, and `unsupported` on a daemon that is not a hub.
    DeletePersonalFact {
        /// The fact.
        fact_id: crate::FactId,
    },
    /// Start streaming a terminal's output; owners only, and a person with an assertion.
    AttachTerminal {
        /// Target terminal.
        terminal_id: TerminalId,
        /// An assertion over a fresh `passkey_challenge`; required when the caller is a person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assertion: Option<Box<PasskeyAssertion>>,
    },
    /// Stop streaming a terminal's output; the shell keeps running.
    DetachTerminal {
        /// Target terminal.
        terminal_id: TerminalId,
    },
    /// Close a terminal: hang up its program, whether or not this connection is attached;
    /// owners only. It closes as if the program had exited: `terminal_closed` follows, and a
    /// login that has not logged in adds no account and removes the config dir herder created
    /// for it. Answered with `applied`; refused with `not_found` for a terminal that is not
    /// open.
    CloseTerminal {
        /// Target terminal.
        terminal_id: TerminalId,
    },
    /// Change a terminal's size.
    ResizeTerminal {
        /// Target terminal.
        terminal_id: TerminalId,
        /// Width in columns.
        cols: u16,
        /// Height in rows.
        rows: u16,
    },
    /// Write bytes to a terminal's input.
    TerminalInput {
        /// Target terminal.
        terminal_id: TerminalId,
        /// Bytes to write.
        data: Bytes,
    },
    /// On a hub, what it offers devices away from home (`docs/remote-access.md`); any client
    /// device, with the settings for owners only. Answered with `remote_access`. It changes
    /// nothing, so a resend is answered afresh. Refused with `unsupported` on a daemon that is
    /// not a hub.
    GetRemoteAccess,
    /// On a hub, set how it is reached from outside: herder's WireGuard endpoint, and what it
    /// sets up in the owner's Cloudflare account. Owners only. Answered with
    /// `remote_access`, as applied; what it sets up is reported there as it goes. Refused with
    /// `bad_request` for an invalid setting, such as an `endpoint` that is not `host:port` or
    /// an `api_token` no secret of the hub has, and with `unsupported` on a daemon that is not
    /// a hub.
    SetRemoteAccess {
        /// The settings, replacing the hub's.
        settings: Box<crate::RemoteAccessSettings>,
    },
    /// On a hub with herder's WireGuard on, enroll the public half of a WireGuard key this
    /// device generated, replacing any it enrolled before; any client device. Answered with
    /// `wireguard_enrolled`. Revoking the device drops the key. Refused with `bad_request`
    /// for a key that is not 32 bytes of base64, and `unsupported` when WireGuard is off.
    EnrollWireGuard {
        /// The device's WireGuard public key, base64 as WireGuard writes keys.
        public_key: String,
    },
    /// On a hub, drop the WireGuard key this device enrolled, if any; any client device.
    /// Answered with `applied`.
    UnenrollWireGuard,
    /// On a hub with the Durable Object relay up, a fresh token for this device to use it;
    /// any client device. Answered with `relay_token`. Refused with `unsupported` while the
    /// relay is not up.
    GetRelayToken,
    /// On a hub, a short-lived way in through the routes it runs, for a device this one
    /// shares its machines with to sign in from anywhere (`docs/remote-access.md`): a
    /// temporary WireGuard peer while herder's WireGuard is on, a relay token while the
    /// Durable Object relay is up, nothing of a route it does not run. A device of a person,
    /// or of an owner. Answered with `sign_in_pass`. Refused with `forbidden` for any other
    /// device, and `unsupported` on a daemon that is not a hub.
    GetSignInPass,
    /// On a hub, push notifications about sessions to this device through APNs
    /// ([`crate::push`]), replacing any registration it made before; any client device.
    /// Answered with `applied`. Revoking the device drops it. Refused with `bad_request` for
    /// a token that is not hex or an empty topic, and `unsupported` on a daemon that is not a
    /// hub.
    RegisterPush {
        /// Where to push.
        registration: crate::PushRegistration,
    },
    /// On a hub, stop pushing to this device; any client device. Answered with `applied`.
    UnregisterPush,
    /// On a hub, its web artifact settings ([`crate::WebArtifacts`]); owners only. Answered
    /// with `web_artifacts`. It changes nothing, so a resend is answered afresh. Refused with
    /// `unsupported` on a daemon that is not a hub.
    GetWebArtifacts,
    /// On a hub, replace its web artifact settings; owners only. They pass the same
    /// validation as a `[hub.web]` table of the config file, are written to the hub's data
    /// directory atomically, and apply at once: the web listener moves to `listen`,
    /// publications go to the new storage, and hosts connected while publishing turns on
    /// reconnect to start publishing. Answered with `web_artifacts`, as applied. Refused,
    /// changing nothing, with `bad_request` for invalid settings or a listener or storage the
    /// hub cannot open, `conflict` when deployment config manages the settings, and
    /// `internal` when the hub cannot write them; and with `unsupported` on a daemon that is
    /// not a hub.
    SetWebArtifacts {
        /// The settings, replacing the hub's.
        settings: Box<crate::WebArtifactSettings>,
    },
    /// On a hub, check `settings` as if they were enabled, without keeping them; owners only.
    /// The hub requests `<public_url>/healthz` over HTTPS and expects its own web listener to
    /// answer, binding `listen` for the check when it serves elsewhere; and it writes, reads
    /// back and deletes a disposable object in storage. Answered with `web_artifacts_check`.
    /// Refused with `bad_request` for settings that do not validate, and `unsupported` on a
    /// daemon that is not a hub.
    CheckWebArtifacts {
        /// The settings to check: the ones in effect, or ones the owner is about to set.
        settings: Box<crate::WebArtifactSettings>,
    },
    /// On a hub, list the artifacts it publishes, most recently updated first; owners only.
    /// Answered with `published_artifacts`. It changes nothing, so a resend is answered
    /// afresh. Refused with `unsupported` while web artifacts are off, or on a daemon that is
    /// not a hub.
    ListPublishedArtifacts,
    /// On a hub, unpublish an artifact: drop every version of it and then their bytes, so its
    /// latest and exact version links stop serving at once; owners only. The copy in its
    /// herder thread stays. Answered with `applied`. Refused with `not_found` for an artifact
    /// the hub does not publish, and `unsupported` while web artifacts are off, or on a daemon
    /// that is not a hub.
    UnpublishArtifact {
        /// The artifact.
        artifact_id: crate::ArtifactId,
    },
}
