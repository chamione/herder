//! Messages the daemon sends to a client.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccountId, AgentMessage, BrowserSessionId, Bytes, CommandId, DaemonSettings, DeviceId, Event,
    FailoverTotal, HostChallenge, HostId, HostResources, HubFailoverTotal, HubUsageTotal, Item,
    ItemId, PasskeyChallenge, PasskeyCreation, PersonId, PersonInfo, Project, ProjectId, PromptId,
    Provider, SecretAccess, SecretInfo, SecretRef, SecretSet, SecretValue, Seq, SessionId,
    SessionStatus, SessionUsage, TerminalId, Timestamp, UsagePeriod, UsageTotal, UserId,
};

/// What a device without a passkey asks its person to approve; see `approval_request`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRequest {
    /// The request.
    pub request_id: String,
    /// What the device asks to do, e.g. `Open a terminal`.
    pub action: String,
    /// The device asking, by its client, e.g. `herder-tui/0.17.0`.
    pub client: String,
    /// When the request expires, refused.
    #[schemars(with = "crate::TimestampSchema")]
    pub expires_at: Timestamp,
}

/// Metadata for an active browser session. Its cookie and claim secret stay in the
/// browser flow. A session is scoped to the exact web hostname of its issuing hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BrowserSession {
    /// The opaque management ID used with `revoke_browser_session`.
    pub session_id: BrowserSessionId,
    /// The person whose current hub membership and role govern the session. Removing
    /// the person invalidates their sessions and any approvals still awaiting claim.
    pub person_id: PersonId,
    /// The canonical web hostname, without scheme, port, or path.
    pub hostname: String,
    /// The browser, as the hub reads its user agent when the sign-in started, e.g.
    /// `Safari on macOS`. Untrusted and for display only.
    pub client: String,
    /// When the browser claimed the session.
    #[schemars(with = "crate::TimestampSchema")]
    pub created_at: Timestamp,
    /// When the session ceases to authorize browser requests.
    #[schemars(with = "crate::TimestampSchema")]
    pub expires_at: Timestamp,
}

/// A daemon-to-client message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// First message on every connection, answering the client's hello.
    Hello(ServerHello),
    /// Answers the hello of a device the daemon does not know that set `sign_in`, before
    /// `hello`: what its passkey signs for a `sign_in`.
    SignInChallenge {
        /// What an existing passkey signs, for every method but `start_login`.
        challenge: PasskeyChallenge,
        /// What a new passkey is created from, for `claim_ownership` and `accept_invite` with
        /// `register`; absent while the daemon takes neither a claim nor an invite.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        registration: Option<PasskeyCreation>,
        /// On a hub, the challenges of the hosts it relays that answered in time, each minted
        /// for this device's certificate: the device signs them in one batch with
        /// `challenge`, so one assertion signs it in to the hub and then, through the hub, to
        /// each of them. Empty from any other daemon.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hosts: Vec<HostChallenge>,
    },
    /// A device of the person this connection acts for, one that holds no passkey such as a
    /// terminal signed in with `herder login`, asks to do something that needs one: approve it
    /// with `approve_action` and an assertion, or refuse it with `refuse_action`. Sent to the
    /// person's connections that said `passkey` in their hello, and again, after hello, to one
    /// that connects while the request is open.
    ApprovalRequest(ApprovalRequest),
    /// An `approval_request` was approved, refused or expired, on this or another device.
    ApprovalClosed {
        /// The request.
        request_id: String,
    },
    /// Answers `start_login`: the daemon's part of the code the device shows. The device
    /// answers `reveal_login`.
    LoginSeed {
        /// The seed, random text.
        seed: String,
    },
    /// Answers `reveal_login`: the daemon waits for an app of the person to approve the code
    /// ([`crate::login_code`]), which the device now shows, as a `herder://login` link and as
    /// text. `hello` follows once an app approves it, or an error once the request expires.
    LoginRequest {
        /// When the request expires.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
    },
    /// Every session on this daemon; sent after hello and whenever a session is created or
    /// its status, account, project, title or queue changes.
    Sessions {
        /// Sessions with their latest seq.
        sessions: Vec<SessionHead>,
    },
    /// Every host whose sessions a hub lists, with its liveness; sent by a hub only, after
    /// hello and whenever a host connects, disconnects or first replicates. A daemon never
    /// sends it: its sessions all run on its own host.
    Hosts {
        /// The hosts, ordered by host id.
        hosts: Vec<FleetHost>,
    },
    /// What a hub holds and how each host's replication stands; sent by a hub only, after
    /// hello and whenever it changes, at most once every two seconds.
    HubStatus(HubStatus),
    /// Every job on a hub, with its next fire and latest run; sent by a hub only, after hello
    /// and whenever a job or its latest run changes.
    Schedules {
        /// Every job, ordered by name, then id.
        schedules: Vec<crate::ScheduleSummary>,
    },
    /// The sessions asked for with `place_session` that wait or were placed in the last ten
    /// minutes, everyone's; sent by a hub only, after hello and whenever one changes.
    Placements {
        /// The requests, oldest first.
        placements: Vec<crate::Placement>,
    },
    /// Every project with a clone on this daemon's host; sent after hello and whenever any of
    /// it changes. Clients merge the lists of all their daemons by `project_id`.
    Projects {
        /// The projects.
        projects: Vec<Project>,
    },
    /// Every account on this daemon with its usage; sent after hello and whenever any of it changes.
    Accounts {
        /// The accounts; a session whose account hits a limit may rotate to any other of its
        /// provider.
        accounts: Vec<Account>,
        /// How this daemon's sessions fail over.
        failover: FailoverSettings,
    },
    /// Each runnable provider's CLI on this host; sent after hello and whenever the set
    /// changes (a probe, an install finishing, a binary appearing).
    Providers {
        /// The providers herder can run sessions on, in a stable order.
        providers: Vec<ProviderStatus>,
        /// What the host lacks to get a project's code, rechecked every minute; empty when it
        /// has everything, and before the daemon first checked.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        needs: Vec<HostNeed>,
    },
    /// Every open terminal on this daemon; sent to owners only, after hello and whenever the set changes.
    Terminals {
        /// The open terminals.
        terminals: Vec<Terminal>,
    },
    /// The host's load and turn admission; ephemeral, never journaled. Sent after hello, then
    /// whenever it changes, at most once every two seconds.
    HostResources(HostResources),
    /// What one session's processes and containers use; ephemeral, never journaled. Sent after
    /// hello for every session with something running, then whenever its usage changes, at
    /// most once every two seconds per session.
    SessionResources {
        /// The session.
        session_id: SessionId,
        /// Its usage now.
        usage: SessionUsage,
    },
    /// The skill library as this daemon has it; ephemeral, never journaled. Sent after hello,
    /// then whenever it changes.
    SkillsStatus(crate::SkillsStatus),
    /// The skills one session's agent may use: the library's enabled skills and the project's
    /// skills in its worktree; ephemeral, never journaled. Sent after hello for every live
    /// session, then whenever they change. An empty list is sent once, as when the session is
    /// archived, and then no longer to clients that connect later.
    SessionSkills {
        /// The session.
        session_id: SessionId,
        /// Its skills, ordered by name, then library before project, then by path.
        skills: Vec<crate::SessionSkill>,
    },
    /// Where an owner's `update_daemon` stands; ephemeral, never journaled. Sent whenever it
    /// moves on, and its latest stage after hello until the daemon restarts.
    DaemonUpdate {
        /// The stage it reached.
        stage: crate::UpdateStage,
    },
    /// A durable journal event of a subscribed session.
    Event(Event),
    /// The full current state of an in-progress item; later deltas apply on top of it.
    Snapshot {
        /// Session the item belongs to.
        session_id: SessionId,
        /// The item so far.
        item: Item,
    },
    /// Text appended to an in-progress item; ephemeral, never journaled.
    Delta {
        /// Session the item belongs to.
        session_id: SessionId,
        /// Item to append to, introduced by a snapshot.
        item_id: ItemId,
        /// Text to append to the item's text or output.
        text: String,
    },
    /// A terminal's shell exited; sent to owners only, before the terminal list without it.
    TerminalClosed {
        /// The terminal, now gone.
        terminal_id: TerminalId,
        /// The shell's exit status; absent when a signal ended it, as the hang-up on an archive
        /// or a daemon stop usually does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    /// Bytes a terminal wrote; ephemeral, never journaled.
    TerminalOutput {
        /// Terminal that wrote them.
        terminal_id: TerminalId,
        /// The bytes.
        data: Bytes,
    },
    /// A command was applied, or had already been applied under the same id.
    CommandAccepted {
        /// The command.
        command_id: CommandId,
        /// What it produced.
        result: CommandResult,
    },
    /// A command was refused and changed nothing.
    CommandRejected {
        /// The command.
        command_id: CommandId,
        /// Why.
        error: ErrorInfo,
    },
    /// A message that was not a command failed, such as a malformed frame or an unknown session.
    Error {
        /// What went wrong.
        error: ErrorInfo,
        /// Why a sign-in was refused, when its passkey is the reason; the error is then
        /// `forbidden`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<crate::SignInRefusal>,
    },
    /// Answers a [`crate::ClientMessage::Sync`] once everything the daemon sent before it on
    /// this connection is out.
    Synced {
        /// The sync's token.
        token: String,
    },
    /// A message type newer than this build; skip it.
    #[serde(other, skip_serializing)]
    #[schemars(skip)]
    Unknown,
}

/// Opening message of the daemon on a connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ServerHello {
    /// The daemon's [`crate::PROTOCOL_VERSION`]; the client disconnects on a mismatch.
    pub protocol_version: u32,
    /// The host this daemon runs on.
    pub host_id: HostId,
    /// Display name of the host.
    pub host_name: String,
    /// The user this connection is authenticated as.
    pub user_id: UserId,
    /// The paired device this connection comes from.
    pub device_id: DeviceId,
    /// The user's role on this daemon.
    pub role: Role,
    /// The person this connection acts for, whose id is also its `user_id`; absent for a
    /// per-daemon user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<PersonId>,
    /// The daemon's herder version, as `herder --version` prints it; absent from daemons
    /// before `update_daemon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herder_version: Option<String>,
    /// Addresses the daemon listens on, as `host:port`, then its
    /// [`crate::DaemonSettings::public_addresses`] (`host:port`, or a tunnel's `wss://` URL,
    /// `docs/public-access.md`), as its invite links name them. A client adds each one new
    /// since the last hello to the machine's addresses and drops each one the daemon stopped
    /// naming, so it follows the daemon to a new address with nothing to type. Empty from a
    /// daemon that does not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// Whether the daemon reads binary frames of compressed messages ([`crate::deflate`]),
    /// and sends them after this hello to a client whose hello said `deflate`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deflate: bool,
}

/// A host that replicates to a hub, as the hub lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FleetHost {
    /// The host.
    pub host_id: HostId,
    /// Display name of the host, from its latest replication hello.
    pub host_name: String,
    /// Whether the host's replication connection is open. A host silent for the hub's
    /// liveness timeout is offline; its sessions stay listed, read-only as all on a hub are.
    pub online: bool,
    /// When the hub last heard from the host; for an online host, as of when it connected
    /// or the list was last sent.
    #[schemars(with = "crate::TimestampSchema")]
    pub last_seen: Timestamp,
    /// What the host's copies take on the hub; absent from a hub that does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<HostUsage>,
    /// Whether the hub relays clients to the host now: it is online and takes relayed
    /// connections. A client paired with both then reaches the host through the hub, with
    /// [`crate::RelayRoute::Machine`] (see [`crate::relay`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
    /// SHA-256 of the certificate the host's daemon serves clients with, lowercase hex, as
    /// its latest replication hello said; absent until it said. A device the host trusts
    /// adds the host with it, its `addresses` and the route through the hub, and connects
    /// (`docs/remote-access.md`, A new machine joins every device of yours).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Where the host's daemon tells devices to reach it, as its latest replication hello
    /// said ([`ServerHello::addresses`]); empty until it said.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
}

/// What one host's copies take on the hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostUsage {
    /// Sessions of the host the hub holds.
    pub sessions: u32,
    /// Bytes of the host's images the hub holds.
    pub attachment_bytes: u64,
    /// Most bytes of images the hub keeps for the host; absent when the host backs up no
    /// images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments_cap: Option<u64>,
}

/// The disk the hub keeps its database on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubVolume {
    /// Size of the volume, in bytes.
    pub total_bytes: u64,
    /// Bytes in use, by the hub or anything else.
    pub used_bytes: u64,
}

impl HubVolume {
    /// Share of the volume in use above which clients warn that the hub is filling up.
    pub const WARN_RATIO: f64 = 0.8;

    /// Share of the volume in use, from 0 to 1.
    pub fn used_ratio(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        self.used_bytes as f64 / self.total_bytes as f64
    }

    /// Whether more than [`Self::WARN_RATIO`] of the volume is in use.
    pub fn nearly_full(&self) -> bool {
        self.used_ratio() > Self::WARN_RATIO
    }
}

/// What a hub holds, in total and per host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubStatus {
    /// Sessions the hub lists: every host's, without copies another host took over.
    pub sessions: u64,
    /// Journal events held, of every copy.
    pub events: u64,
    /// Size of the hub's database, in bytes.
    pub storage_bytes: u64,
    /// Each host that replicated here, ordered by host id; the same hosts as
    /// [`ServerMessage::Hosts`].
    pub hosts: Vec<HostReplication>,
}

/// How far one host's replication to a hub got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostReplication {
    /// The host.
    pub host_id: HostId,
    /// Sessions of the host held, without copies another host took over.
    pub sessions: u64,
    /// Journal events of the host held.
    pub events: u64,
    /// When the newest event held of the host happened, by the host's clock; absent until one
    /// is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub last_event_at: Option<Timestamp>,
    /// How far the hub was behind the host when it last stored a batch from it: the age of
    /// that batch's newest event, in milliseconds. Absent until the host sent a batch since
    /// the hub started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<u64>,
}

/// A user's role on a daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Full control, including terminals.
    Owner,
    /// Drives sessions; never sees or opens a terminal.
    Member,
}

/// A per-daemon user of an install no person claimed yet, with their devices, as `claimed`
/// lists the leftovers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserInfo {
    /// The user.
    pub user_id: UserId,
    /// Their name, unique on the daemon.
    pub name: String,
    /// What they may do.
    pub role: Role,
    /// Their paired devices, oldest first; empty once every one is revoked.
    pub devices: Vec<UserDevice>,
}

/// A paired device of a user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserDevice {
    /// The device.
    pub device_id: DeviceId,
    /// The client it last connected with, from its hello, e.g. `herder-ios/0.6.0`; an app adds
    /// the name of its device, as `herder-macos/0.29.0 (Tomas’s MacBook Pro)`.
    pub client: String,
    /// SHA-256 of its certificate, lowercase hex: what another machine of the person trusts
    /// it by ([`crate::DeviceCard`]). Empty from a daemon that does not say.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    /// When it paired.
    #[schemars(with = "crate::TimestampSchema")]
    pub paired_at: Timestamp,
    /// When it last connected; absent if it has not since the daemon started keeping track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub last_seen: Option<Timestamp>,
    /// Whether it has a connection open now.
    pub online: bool,
    /// Whether it is a host that only replicates to this hub and reads nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_only: bool,
}

/// A session as lists show it, and the seq of its latest event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionHead {
    /// The session.
    pub session_id: SessionId,
    /// Host the session runs on, one of the hub's [`ServerMessage::Hosts`]; set by a hub
    /// only, as a daemon's sessions all run on its own host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// Seq of its latest event.
    pub head_seq: Seq,
    /// Where the session stands.
    pub status: SessionStatus,
    /// Primary session of the task this session is a child of; absent for a top-level session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    /// Host the parent runs on when it lives on another machine; absent when the parent, if
    /// any, is a session of the same host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_host: Option<HostId>,
    /// Short label of the session's task, shown in the task tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The session's current title, from its latest `title_changed`; absent until it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A sentence or two on what the session is about, from its latest `summary_changed`;
    /// absent until it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Project of the session's repository, as resolved under the daemon's current config;
    /// absent until the daemon's project discovery has seen the repository, and for a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Whether the session is a chat, about no project.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat: bool,
    /// Account the session runs on now.
    pub account_id: AccountId,
    /// How many of this session's children are `needs_you` or `needs_login`; 0 for a child.
    pub children_need_you: u32,
    /// Prompts waiting for the running turn to end, in the order they will run; a prompt
    /// leaves it as its turn starts. A hub lists none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<QueuedPrompt>,
    /// Chat threads linked to the session, in the order they were linked. A hub lists none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<crate::ThreadLink>,
    /// The bot that started the session; absent when the apps or an agent did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::SessionOrigin>,
    /// The person whose personal agent the session is; absent for any other session. Its
    /// children are the agent's hidden helpers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_agent: Option<crate::PersonId>,
    /// The scheduled run whose session this is; absent for any other session. The apps list
    /// it only in its job's run history while it does not need its user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_run: Option<crate::RunRef>,
}

/// A prompt waiting in a session's queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedPrompt {
    /// The prompt, for `remove_queued`, `move_queued`, `send_queued_now` and `merge_queued`.
    pub prompt_id: PromptId,
    /// Prompt text.
    pub text: String,
    /// How many images it carries.
    pub images: u32,
    /// How many files it carries.
    #[serde(default)]
    pub files: u32,
    /// User who sent it; absent when an agent did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<UserId>,
    /// The session whose agent sent it, as on the `user_message` it becomes; absent for a
    /// user's prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_message: Option<AgentMessage>,
}

/// Whether a provider's CLI is on this host, and whether herder can install or update it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderStatus {
    /// The provider.
    pub provider: Provider,
    /// Whether its CLI ran `--version` successfully.
    pub installed: bool,
    /// The first line of `--version`, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The newest release its vendor publishes, present only when it is newer than
    /// `version`; checked a few times a day, and never for Cursor, which publishes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// The binary herder would run, as a path or a name on `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Whether this OS has an install recipe herder will run in a terminal.
    pub can_install: bool,
    /// Whether herder can update it the way it was installed: Homebrew, npm or bun, else the
    /// CLI's own updater.
    pub can_update: bool,
}

/// Something a host lacks to get a project's code, which its owner sets up there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostNeed {
    /// Apple's developer tools, which git comes with on macOS (`xcode-select -p` fails):
    /// `install_developer_tools` asks the host to install them.
    DeveloperTools,
    /// git, on any other OS: installed with the host's package manager.
    Git,
    /// Access to GitHub: neither SSH (`ssh -T git@github.com`) nor a signed-in `gh`
    /// authenticates. A public repository still clones over HTTPS.
    Github,
}

/// A provider login on this host, used through its own config dir.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Account {
    /// The account.
    pub account_id: AccountId,
    /// Provider the account belongs to.
    pub provider: Provider,
    /// Display label chosen by the owner.
    pub label: String,
    /// Config directory on the host; absent for the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<String>,
    /// API base URL the provider's CLI is pointed at instead of a login, such as a
    /// CLIProxyAPI or a local model server; absent for an account that logs in. The server
    /// behind it holds the provider credentials; herder holds only that server's client key,
    /// which it never sends to clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The secret on the host's hub an endpoint account's client key is fetched from, when
    /// the host does not keep the key itself; never the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_secret: Option<SecretRef>,
    /// Email address the provider login is signed in as, as its CLI last reported it; absent
    /// until it reports one, and for a login without one, such as an API key. Accounts with
    /// the same provider and email share one login, and so its limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Every limit window the provider last reported; empty until it reports one.
    pub usage: Vec<UsageWindow>,
    /// Whether the account is fallback-only: sessions started by provider, failover and
    /// titles pick it only while every other account of its provider is unavailable. Naming
    /// it, or a project defaulting to it, still runs on it.
    #[serde(default)]
    pub fallback: bool,
    /// The hub login it runs on, by its `name` on the hub, for an account the host's hub
    /// gives it: one per login of the hub's CLIProxyAPI. Such an account is the hub's: its
    /// label, fallback mark and usage are the login's, set on the hub with
    /// `set_provider_login`, and it leaves the list when the hub drops the login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_login: Option<String>,
    /// Whether it is the hub's proxy itself, unpinned: the account, named Hub, a host linked
    /// to a hub whose CLIProxyAPI holds logins has for each provider those logins serve. Its
    /// sessions run on whichever of them the proxy picks, one with room; the host adds it and
    /// removes it with the logins, and its client key never leaves the host.
    #[serde(default)]
    pub hub_proxy: bool,
    /// Since when the account needs logging in again on this host: a turn on it failed as
    /// `auth`. Its sessions hold their prompts meanwhile (`needs_login`); herder never moves
    /// them to another account by itself. Cleared by logging in again, or by the next turn on
    /// it that completes; absent while the account works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub needs_login: Option<Timestamp>,
    /// The hub login that already provides this account, for one of the host's own accounts
    /// its hub makes redundant: an endpoint account pointed at the hub's own CLIProxyAPI, or a
    /// login signed in as the email of one of the hub's logins of its provider.
    /// `use_hub_accounts` removes every such account. Absent for the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provided_by_hub: Option<AccountId>,
}

/// How a daemon's sessions fail over when their account hits a limit: they rotate to the
/// available account of their provider with the most room left, unless pinned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FailoverSettings {
    /// Whether sessions stay on their account by default; a session created with
    /// `failover_pin` overrides it.
    pub pin: bool,
}

/// Usage of one provider limit window, such as a five-hour or weekly limit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageWindow {
    /// Window name, in the provider's own naming.
    pub window: String,
    /// Share of the window's limit used, from 0 to 100.
    pub used_percent: f64,
    /// When the window resets; absent when the provider does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::TimestampSchema>")]
    pub resets_at: Option<Timestamp>,
}

/// An open terminal on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Terminal {
    /// The terminal.
    pub terminal_id: TerminalId,
    /// What the terminal runs.
    pub purpose: TerminalPurpose,
}

/// What a terminal runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalPurpose {
    /// A shell in a session's worktree.
    Shell {
        /// Session whose worktree the shell runs in.
        session_id: SessionId,
    },
    /// A provider's own login for an account being added or logged in again.
    Login {
        /// The account being added or logged in again.
        account_id: AccountId,
    },
    /// A provider's documented installer or updater, run for the owner.
    Install {
        /// The provider being installed or updated.
        provider: Provider,
    },
}

/// What an accepted command produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandResult {
    /// Applied; the effects arrive as events.
    Applied,
    /// A session was created.
    SessionCreated {
        /// The new session.
        session_id: SessionId,
    },
    /// A terminal was opened, by `open_terminal`, `add_account`, `install_provider`
    /// or `log_in_account`, and this connection attached to it.
    TerminalOpened {
        /// The new terminal.
        terminal_id: TerminalId,
    },
    /// The bytes of an image or file, answering `get_attachment`.
    Attachment {
        /// The image's or file's media type.
        media_type: String,
        /// The image's or file's bytes.
        data: Bytes,
    },
    /// A session's latest events, answering `get_latest_events`: oldest first, the last
    /// [`crate::LATEST_EVENTS`] at most, as many of them as fit [`crate::LATEST_EVENTS_BYTES`]
    /// of JSON but always the latest. Their seqs are the journal's, so a client folds them
    /// as the replay reaches them; an event this daemon cannot encode is left out.
    LatestEvents {
        /// The events.
        events: Vec<Event>,
    },
    /// A folder's entries, answering `list_directory`.
    Directory {
        /// The folder, as an absolute path with `~` expanded.
        path: String,
        /// Its entries, ordered by name.
        entries: Vec<DirectoryEntry>,
    },
    /// A session was forked onto this daemon's host, answering `fork_session`; the fork is in
    /// the session list.
    SessionForked {
        /// The new session.
        session_id: SessionId,
        /// The account it runs on.
        account_id: AccountId,
        /// The session it was forked from.
        forked_from: SessionId,
        /// The host that session ran on.
        from_host_id: HostId,
    },
    /// A repository is a project of this daemon, answering `add_project` or `clone_project`;
    /// the project list with it follows.
    ProjectAdded {
        /// The project the repository belongs to.
        project_id: ProjectId,
    },
    /// A project's icon, answering `get_project_icon`.
    ProjectIcon {
        /// The SHA-256 of `data` as lowercase hex, as a project's `icon` names it.
        icon: String,
        /// One of [`crate::PROJECT_ICON_MEDIA_TYPES`].
        media_type: String,
        /// The image file's bytes, at most [`crate::MAX_PROJECT_ICON_BYTES`].
        data: Bytes,
    },
    /// The tokens and cost of the turns completed on this daemon's host over a period, and
    /// each account's limit hits and failovers, answering `get_usage_summary`.
    UsageSummary {
        /// The period asked for.
        period: UsagePeriod,
        /// When it starts, as [`UsagePeriod::start`] has it at the time of the answer.
        #[schemars(with = "crate::TimestampSchema")]
        since: Timestamp,
        /// One total per account and model with a turn in the period, ordered by account,
        /// then model.
        totals: Vec<UsageTotal>,
        /// One total per account with a limit hit or failover in the period, ordered by
        /// account; empty from a daemon that does not count them.
        #[serde(default)]
        failovers: Vec<FailoverTotal>,
    },
    /// What each of a hub's provider logins was used for over a period, on every host that
    /// replicates to it, answering `get_hub_usage`.
    HubUsage {
        /// The period asked for.
        period: UsagePeriod,
        /// When it starts, as [`UsagePeriod::start`] has it at the time of the answer.
        #[schemars(with = "crate::TimestampSchema")]
        since: Timestamp,
        /// One total per login, host, model and UTC day with a turn in the period, ordered by
        /// pin, host, day, then model.
        totals: Vec<HubUsageTotal>,
        /// One total per login and host with a limit hit or failover in the period, ordered
        /// by pin, then host.
        failovers: Vec<HubFailoverTotal>,
    },
    /// Which hub the daemon is linked to, answering `get_hub_link`.
    HubLink {
        /// Whether the daemon is a hub, which hosts link to.
        is_hub: bool,
        /// The hub the daemon is linked to; absent when it is linked to none, as a hub
        /// never is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hub: Option<LinkedHub>,
        /// How full a hub's disk is, as of the answer; absent from a daemon, and when the
        /// hub cannot tell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume: Option<HubVolume>,
        /// Whether a hub is installed on this machine, next to the daemon, as
        /// `install_hub` or `herder hub install` installs one.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        local_hub: bool,
    },
    /// The daemon's settings, answering `get_settings` and `set_settings`.
    Settings {
        /// The settings the config file holds.
        settings: Box<DaemonSettings>,
        /// Whether some of them are not in effect until the daemon restarts.
        restart_required: bool,
        /// Directory holding everything the daemon keeps; set where it starts, not here.
        data_dir: String,
        /// Whether the daemon is a hub; set where it starts, not here.
        is_hub: bool,
    },
    /// Whether a host takes work from its hub, and in what permission mode, answering
    /// `get_hub_work` and `set_hub_work`.
    HubWork {
        /// The settings, as in effect.
        settings: crate::HubWorkSettings,
    },
    /// The window in which the caller claims the hub `install_hub` ran as its first owner,
    /// with `claim_ownership` and this code; the hub's, not this daemon's.
    OwnershipClaim {
        /// The claim code.
        code: String,
        /// SHA-256 of the hub's TLS certificate, lowercase hex.
        fingerprint: String,
        /// Addresses the hub advertises as `host:port`, or a tunnel's `wss://` URL, most
        /// likely reachable first.
        addresses: Vec<String>,
        /// When the window closes.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
    },
    /// A challenge for the caller's passkey, answering `passkey_challenge`.
    PasskeyChallenge {
        /// What the passkey signs.
        challenge: PasskeyChallenge,
        /// What a new passkey is created from: for a person, another passkey of theirs, for
        /// `add_passkey` with `register`; for a per-daemon owner, who is no person yet, their
        /// first, for `claim_users` with `register`. None for anyone else.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        registration: Option<PasskeyCreation>,
    },
    /// This daemon's people, answering `list_people`.
    People {
        /// Oldest first.
        people: Vec<PersonInfo>,
    },
    /// An invite that lets someone join this daemon as a person, answering `invite`:
    /// everything a `herder://invite` link names.
    Invite {
        /// The token, for `accept_invite`.
        invite: String,
        /// The role the invitee gets.
        role: Role,
        /// SHA-256 of the daemon's TLS certificate, lowercase hex.
        fingerprint: String,
        /// Addresses the daemon advertises as `host:port`, or a tunnel's `wss://` URL, most
        /// likely reachable first.
        addresses: Vec<String>,
        /// When the invite stops working.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
    },
    /// The caller's users became a person, answering `claim_users`.
    Claimed {
        /// The person they became.
        person_id: PersonId,
        /// Users that were machines, made hosts, by name.
        hosts: Vec<String>,
        /// Users that need a decision, with `decide_leftover`.
        leftovers: Vec<UserInfo>,
    },
    /// The device signed in as the caller, answering `approve_login`.
    LoginApproved {
        /// The device, now listed under the caller.
        device_id: DeviceId,
        /// Its client, from its hello, e.g. `herder-tui/0.7.0`.
        client: String,
    },
    /// The pending browser sign-in, answering `inspect_browser_login`.
    BrowserLoginRequest {
        /// The hub's canonical web hostname, without scheme, port, or path.
        hostname: String,
        /// The browser asking, as the hub reads its user agent, e.g. `Safari on macOS`.
        /// Untrusted and for display only.
        client: String,
        /// When the request can no longer be approved or claimed.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
    },
    /// The caller's visible active sessions, answering `list_browser_sessions`.
    BrowserSessions {
        /// Session metadata in the caller's scope.
        sessions: Vec<BrowserSession>,
    },
    /// A one-time code that pairs a host with this hub to replicate and only that,
    /// answering `pair_hub_host`.
    HostPairing {
        /// The code, for `link_hub`.
        code: String,
        /// When the code stops working.
        #[schemars(with = "crate::TimestampSchema")]
        expires_at: Timestamp,
    },
    /// A hub's secrets without their values, answering `list_secrets`.
    Secrets {
        /// Every set, ordered by name.
        sets: Vec<SecretSet>,
        /// Every secret, ordered by set, then name.
        secrets: Vec<SecretInfo>,
    },
    /// The value an agent's `store_secret` read, answering `get_secret_to_store`.
    SecretToStore {
        /// The value, for the owner's app to put on the hub.
        value: SecretValue,
    },
    /// The bots this daemon's host holds, answering `list_bots`.
    Bots {
        /// Every bot, in the order the config file has them.
        bots: Vec<crate::Bot>,
    },
    /// How each bot's connection stands, answering `get_bot_status`.
    BotStatus {
        /// One per bot, in the order `bots` lists them.
        bots: Vec<crate::BotStatus>,
    },
    /// What a bot remembers, answering `get_bot_memory`, `set_bot_fact`, `delete_bot_fact` and
    /// `clear_bot_memory`.
    BotMemory {
        /// The bot.
        bot_id: crate::BotId,
        /// Its memory.
        memory: crate::BotMemory,
    },
    /// The sender's personal agent, answering `get_personal_agent`, `set_personal_agent_name`,
    /// `set_personal_agent_defaults` and `set_personal_agent_enabled`.
    PersonalAgent {
        /// The agent.
        agent: crate::PersonalAgent,
    },
    /// The sender's personal agent ledger, answering `list_ledger`.
    Ledger {
        /// Every entry, most recently changed first.
        entries: Vec<crate::LedgerEntry>,
    },
    /// A ledger entry as kept, answering `put_ledger_entry`.
    LedgerEntry {
        /// The entry.
        entry: crate::LedgerEntry,
    },
    /// What the sender's personal agent remembers about them, answering
    /// `get_personal_memory`, `set_personal_fact` and `delete_personal_fact`.
    PersonalMemory {
        /// Every fact, oldest first; an edited fact keeps its place.
        facts: Vec<crate::PersonalFact>,
    },
    /// The provider logins a hub's CLIProxyAPI holds, answering `list_provider_logins` and
    /// `complete_provider_login`.
    ProviderLogins {
        /// Every login, ordered by provider, then label.
        logins: Vec<crate::ProviderLogin>,
    },
    /// A provider login a hub's CLIProxyAPI started, answering `start_provider_login`.
    ProviderLoginStarted {
        /// The login, for `complete_provider_login` and `cancel_provider_login`.
        login_id: String,
        /// Where the owner signs in, in a browser.
        url: String,
    },
    /// The latest fetches of secrets by hosts, answering `list_secret_audit`.
    SecretAudit {
        /// The fetches, newest first; fewer than [`crate::MAX_SECRET_AUDIT_ENTRIES`] when no
        /// older ones are left.
        entries: Vec<SecretAccess>,
    },
    /// A hub's Scheduled jobs integration, answering `get_scheduled_jobs` and
    /// `set_scheduled_jobs`.
    ScheduledJobs {
        /// The integration, as in effect.
        integration: crate::ScheduledJobs,
    },
    /// A hub's tracker integration, answering `get_tracker_integration`,
    /// `set_tracker_integration`, `disconnect_tracker`, and `connect_tracker` with an API
    /// token.
    TrackerIntegration {
        /// The integration, as in effect for the asking person.
        integration: crate::TrackerIntegration,
    },
    /// Where to sign in to connect a tracker with OAuth, answering `connect_tracker`.
    TrackerAuthorize {
        /// The tracker's authorize address, to open in a browser.
        url: String,
    },
    /// The projects on a tracker, answering `list_tracker_projects`.
    TrackerProjects {
        /// The projects, ordered by name.
        projects: Vec<crate::TrackerProject>,
    },
    /// A herder project's task settings, answering `get_task_settings` and
    /// `set_task_settings`.
    TaskSettings {
        /// The settings, as in effect.
        settings: crate::ProjectTaskSettings,
    },
    /// The tasks the asking person sees, answering `list_tasks`.
    Tasks {
        /// The tasks, by section, then herder project, those of no herder project last, then
        /// tracker and title.
        tasks: Vec<crate::TrackerTask>,
    },
    /// A task and where it stands, answering `start_task`.
    Task {
        /// The task.
        task: crate::TrackerTask,
    },
    /// A hub's jobs, answering `list_schedules`.
    Schedules {
        /// Every job, ordered by name, then id.
        schedules: Vec<crate::ScheduleSummary>,
    },
    /// A job and its run history, answering `add_schedule`, `get_schedule`, `edit_schedule`
    /// and `pause_schedule`.
    Schedule {
        /// The job.
        schedule: Box<crate::ScheduleSummary>,
        /// Its runs, newest first.
        runs: Vec<crate::ScheduleRun>,
    },
    /// The run `run_schedule` fired.
    ScheduleRun {
        /// The run.
        run: crate::ScheduleRun,
    },
    /// A session asked for with `place_session`, answering it.
    Placement {
        /// The request and where it stands.
        placement: crate::Placement,
    },
    /// The sessions asked for with `place_session` that wait or were placed in the last ten
    /// minutes, answering `list_placements`.
    Placements {
        /// The requests, oldest first.
        placements: Vec<crate::Placement>,
    },
    /// What a hub offers devices away from home, answering `get_remote_access` and
    /// `set_remote_access`.
    RemoteAccess {
        /// The offer, and for owners the settings.
        remote_access: Box<crate::RemoteAccess>,
    },
    /// This device's enrollment with the hub's WireGuard endpoint, answering
    /// `enroll_wireguard`.
    WireGuardEnrolled {
        /// What the device needs, with the private key it kept, to reach the hub.
        enrollment: crate::WireGuardEnrollment,
    },
    /// A token for the hub's Durable Object relay, answering `get_relay_token`.
    RelayToken {
        /// The relay and the token.
        grant: crate::RelayGrant,
    },
    /// A short-lived way in to the hub, answering `get_sign_in_pass`.
    SignInPass {
        /// What the hub runs of it.
        pass: crate::SignInPass,
    },
    /// A hub's web artifact settings, answering `get_web_artifacts` and
    /// `set_web_artifacts`.
    WebArtifacts {
        /// The settings, and where they come from.
        web_artifacts: Box<crate::WebArtifacts>,
    },
    /// What checking web artifact settings found, answering `check_web_artifacts`.
    WebArtifactsCheck {
        /// Each check's outcome.
        check: crate::WebArtifactsCheck,
    },
    /// The artifacts a hub publishes, answering `list_published_artifacts`.
    PublishedArtifacts {
        /// Every published artifact, most recently updated first.
        artifacts: Vec<crate::PublishedArtifact>,
    },
}

/// The hub a host is linked to, as its `[hub]` table names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkedHub {
    /// The hub's address, as `host:port`.
    pub address: String,
    /// SHA-256 of the hub's TLS certificate, lowercase hex.
    pub fingerprint: String,
    /// Whether the host replicates its sessions to the hub.
    pub backup: bool,
    /// Whether the host's sessions fetch secrets from the hub.
    pub secrets: bool,
    /// Where the host reaches the hub's CLIProxyAPI, as the hub last said in its hello;
    /// absent when the hub runs none, holds no client key for the host, or has not answered
    /// since the daemon started. A client adds an endpoint account on the hub's provider
    /// logins with this `endpoint` and `key_secret` `CLIPROXYAPI_KEY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cliproxyapi: Option<String>,
}

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryEntry {
    /// File name of the entry.
    pub name: String,
    /// Whether it is a folder, following symlinks.
    pub is_dir: bool,
    /// Whether it is a folder at the top of a git repository or worktree.
    pub is_repo: bool,
}

/// A failure reported to the client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorInfo {
    /// What kind of failure.
    pub code: ErrorCode,
    /// Human-readable detail.
    pub message: String,
}

/// Kind of failure reported to the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The message was malformed or invalid.
    BadRequest,
    /// The user's role does not allow it.
    Forbidden,
    /// A referenced session, account, approval, question or terminal does not exist.
    NotFound,
    /// Not possible in the current state, e.g. a prompt while a turn runs.
    Conflict,
    /// The provider cannot do it.
    Unsupported,
    /// The session is read-only here: a hub's copy of a session that runs on another host,
    /// which the message names.
    ReadOnly,
    /// The daemon failed.
    Internal,
    /// The caller is a person and this needs a fresh assertion by their passkey: ask for a
    /// `passkey_challenge` and send the command again with one.
    AssertionRequired,
    /// The host lacks git: Apple's developer tools on macOS ([`HostNeed::DeveloperTools`]),
    /// else git itself ([`HostNeed::Git`]). The message is the host's own words.
    NeedsDeveloperTools,
    /// The host cannot get a repository from GitHub ([`HostNeed::Github`]). The message is
    /// git's own words.
    NeedsGithub,
    /// Something this needs cannot be reached now, such as the hub a host forwards a skill
    /// library write to; nothing changed, so it may be sent again later.
    Unavailable,
}
