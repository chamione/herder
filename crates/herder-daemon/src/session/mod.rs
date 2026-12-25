//! Sessions: create, list and drive them, journaling everything that happens.
//!
//! [`SessionManager`] is the daemon's single entry point for session commands, from any
//! client. Each live session is one task (an actor) that owns the session's
//! [`AdapterSession`](herder_adapters::AdapterSession) and takes commands from one ordered
//! queue, so prompts from several clients land in one ordered history. The actor turns
//! adapter events into journal appends and publishes every stored event, plus the ephemeral
//! snapshots and deltas of streaming items, to an [`EventSink`].
//!
//! # Turns and queued prompts
//!
//! The daemon mints turn ids. A prompt sent while a turn runs is accepted and queued: queued
//! prompts start in arrival order, each as soon as the previous turn ends, however it ended.
//! A prompt is journaled (as a `user_message` item) when its turn starts, not when it is
//! queued, so every turn's items stay together in the journal. Queued prompts are saved in the
//! store, apart from the journal, before the prompt is answered and again as each one starts,
//! so a restart neither loses nor repeats one ([`SessionManager::resume`]).
//!
//! [`SessionManager::handle_once`] remembers each accepted command's result in the store, so
//! a client resending a command after a daemon restart gets its first answer instead of
//! applying it twice.
//!
//! # Status
//!
//! `idle` → `running` when a turn starts, or `waiting_for_capacity` first while the host has no
//! room for it (see Resources); `needs_you` while an approval or a question is
//! pending or after a failed turn; `needs_login` while its account needs logging in again (see
//! Signed-out accounts); `error` after the agent exited with an error; `idle` once a turn ends
//! with nothing queued. Every change is journaled as `session_status_changed`.
//!
//! # Signed-out accounts
//!
//! A turn that fails as `auth` marks its account as needing login on this host, with the time
//! (`Account.needs_login`, in every account list). Every session on that account then holds
//! its prompts, the queued ones and those sent meanwhile, instead of starting turns that would
//! fail: it is `needs_login` with them queued. Logging the account in again
//! ([`SessionManager::logged_in_again`]), the next turn on it that completes or a usage report
//! from it clears the mark, and each held session runs its prompts in the order sent, or is
//! `idle` with none. herder never moves a held session to another account itself: failover
//! stays reactive to `limit_reached`, and the user moves it with `switch_account`, after which
//! its prompts run on the new account. The mark is not stored; a restarted daemon learns it again
//! from the next failed turn.
//!
//! # Approvals
//!
//! An approval request is journaled as `approval_requested` and so reaches every subscribed
//! client. A top-level session's requests are routed to the user, a child's to its primary
//! session unless they are the user's to decide ([`routing`]). The session is `needs_you`
//! while any open request is routed or escalated to a user, and back to `running` once none
//! is; a turn may have several open at once. The first answer to an open request wins, a
//! user's `answer_approval` or the primary session's `answer`: it is journaled as
//! `approval_resolved` (`by` the answering user, or `answered_by` the primary with no `by`) and
//! then sent to the agent. A user's later answer is refused as a `conflict` (already
//! resolved), one for an id never requested as `not_found`. When a turn ends, however it ended, its open requests are journaled as
//! `expired` with no `by`, since no answer can reach the agent any more.
//!
//! # Worktrees and archive
//!
//! Creating a session adds its worktree and branch ([`crate::worktree`]). Every other branch
//! checked out in the worktree is journaled as `branch_checked_out` when a turn ends and before
//! the worktree is removed, so the session keeps owning it once the worktree, and the reflog it
//! was read from, are gone. `archive_session` ([`SessionManager::archive`]) stops the session
//! and journals the `archived` status, leaving the worktree as it is: archiving runs no git, so
//! nothing in the worktree can stop it. Archiving a primary archives its children first, deepest
//! first, and refuses with the first child that refuses.
//! [`SessionManager::remove_archived_worktrees`], run
//! every [`SWEEP_INTERVAL`], removes the worktree of each session archived for
//! [`KEEP_ARCHIVED_WORKTREE`], whatever it holds, keeping its branches. An archived session
//! takes no further commands but `unarchive_session`, which goes on in the worktree when it is
//! still there, else adds it back at the path it had, on the session's own branch, and
//! journals the `idle` status.
//!
//! # Chats
//!
//! A chat (`create_session` with `chat`) is a session about no project: it works in a new
//! folder of its own, `<chats>/<slug>` under the data dir, with no worktree or branch, so
//! concurrent chats never share files. Discovery never lists a folder under the data dir as a
//! project, and archive leaves the folder as it is. Accounts, failover and archive work as for
//! any session; a chat cannot be forked.
//!
//! # Images and files
//!
//! A prompt may carry images when its session's adapter takes them
//! ([`herder_adapters::Adapter::accepts_images`]); otherwise it is refused as `unsupported`.
//! It may carry files of any type whatever the adapter. Both are checked and kept when the
//! prompt arrives ([`attachments`]), each file in a folder of the session outside its
//! worktree, and journaled as the attachments of its `user_message`. When its turn starts,
//! the images go to the agent with the prompt's text, and the files' paths in a note appended
//! to it: the CLI runs on this host, so any agent can read them. `get_attachment` reads one
//! back; it changes nothing, so its answer is not remembered ([`changes_nothing`]). A
//! transcript replayed into another CLI keeps each prompt's attachments, and the adapter names
//! every image and file in a line of text: the seed carries no bytes, and the hub keeps none
//! either, so a forked session's earlier attachments are references only.
//!
//! # Checkpoints
//!
//! Once [`SessionManager::checkpoint_turns`] runs, every agent turn's end, however it ended,
//! commits the worktree to `refs/herder/<session>/<turn>` before the next turn starts, then
//! pushes it to `origin` or bundles it in the background ([`checkpoint`]). The setup turn
//! makes none. A checkpoint that fails is logged and never fails the turn.
//!
//! # Setup
//!
//! Once [`SessionManager::set_up_worktrees`] runs, a new session whose project has a
//! `setup_command` runs it with `sh -c` once in its new worktree, in the session's resource
//! scope, before any turn. It is journaled as a turn of its own, made by herder (no `by`): a
//! `tool_call` item named `herder_setup` with `{"command": ...}` as its input, then its
//! `tool_result` with the output's tail, stdout and stderr interleaved, and `turn_completed`.
//! Prompts sent meanwhile queue and start once it succeeded. A non-zero exit, a timeout
//! ([`ProjectsConfig::setup_timeout`]) or an `interrupt` kills the command's process group,
//! fails the turn as `fatal` with the output's last lines and leaves the session `error`; the
//! prompts queued behind it are dropped. A later prompt runs it again, as a turn of its own,
//! before it starts the agent, until it succeeds. `archive_session` is refused while it runs.
//! A daemon restart closes a setup it left running like any open turn; the next prompt runs it
//! again the same way.
//!
//! # Pull requests
//!
//! Once [`SessionManager::track_prs`] runs, each new worktree gets herder's git hooks, archive
//! removes them, and `link_pr` / `unlink_pr` go to the tracker ([`crate::prs`]), which journals
//! pull request events alongside the session's actor.
//!
//! # MCP
//!
//! Once [`SessionManager::serve_mcp`] runs, each start of a session's CLI grants it a fresh
//! token for herder's MCP server ([`crate::mcp`]) and registers that server with the CLI;
//! archive withdraws it.
//!
//! # Skills
//!
//! Once [`SessionManager::deliver_skills`] runs, the skill library commands go to the library
//! ([`crate::skills`]), each start of a session's CLI hands it the enabled library skills
//! ([`herder_adapters::StartRequest::skills`]) and sends the session's skills, and archive
//! clears them.
//!
//! # Tasks
//!
//! Through the MCP server's task tools a session becomes a task's primary and spawns child
//! sessions; each child's turn ends with a report to the primary ([`tasks`]).
//!
//! # Resources
//!
//! Once [`SessionManager::limit_resources`] runs, each start of a session's CLI runs it in a
//! systemd scope of its own ([`crate::resources`]); a child's scope gets the smaller CPU
//! weight.
//!
//! Once [`SessionManager::admit_turns`] runs, every turn needs a permit from
//! [`Admission`] before it starts, whichever session it is in. A turn the host has no room for
//! keeps its prompt queued, journals `waiting_for_capacity`, and starts once its permit
//! arrives, in the order the turns asked; a session with prompts left after a turn asks
//! again, behind every turn already waiting. A turn's end frees its permit, and a turn blocked
//! in `wait_for` lends it to other turns until the call returns ([`tasks`]). `spawn` is refused
//! as `host_busy` while memory, load or pressure binds. Waiting prompts are kept across a
//! restart like every queued prompt: the session stays `waiting_for_capacity` and asks again
//! once the manager resumes.
//!
//! An owner changes the turn limit live from a client ([`crate::settings`]): [`Admission`]
//! applies it at once and the daemon's config file keeps it.
//!
//! When the agent's CLI fails after the kernel's OOM killer or systemd-oomd killed in its scope
//! ([`Scopes::oom_killed`]), the turn fails with an error that says so and the session is
//! `error`; the CLI is stopped, and the next prompt starts a new one seeded with the transcript,
//! as after a restart. A CLI killed between turns, such as while its background agents ran,
//! fails a turn herder starts for it (no `by`, no prompt), so the transcript still says so.
//!
//! Once [`SessionManager::track_containers`] runs, owners can bring down a Compose project
//! that one of a session's tracked containers belongs to.
//!
//! # Questions
//!
//! A question the agent asks is journaled as `question_asked`, routed like an approval request
//! but never beyond the primary's authority, and blocks the turn until a user's
//! `answer_question` or the primary's `answer` answers it, whichever comes first. A turn's end
//! drops its open questions.
//!
//! # Switching model, account and provider
//!
//! `set_model` switches natively through the running CLI and journals `model_switched`.
//! `switch_account` (another account of the session's provider) and `switch_provider` (an
//! account of another provider, on the given model or that provider's default) move the
//! session to a fresh CLI instead: they apply only between turns and are refused as a
//! `conflict` while a turn runs, since a CLI cannot be swapped under a turn; interrupt it or
//! wait for it to end. Prompts are never held back for a switch: one sent after it starts on
//! the new account. The switch stops the current CLI, waiting for it to exit, and journals
//! `account_switched` or `provider_switched` `by` the user; the next prompt starts the target
//! account's CLI seeded with the journal's transcript ([`crate::handoff`]), the same way a
//! restart resumes. An account switch resumes the CLI's own session instead, with its full
//! context and tool state, when its adapter reported the session's id
//! ([`herder_adapters::AdapterEvent::SessionIdentified`], kept in the store with the account it
//! ran on): that session's one transcript file is copied into the new account's config dir
//! ([`crate::handoff::native`]) and the CLI started with [`herder_adapters::StartRequest::resume`].
//! When the copy or that start fails, the transcript is replayed after all.
//!
//! # Failover
//!
//! When a turn fails with `limit_reached`, and only then, the session fails over: it rotates
//! to the available account of its provider with the most room left ([`failover`]), switching
//! the same way, journaling the switch with no
//! `by` since the daemon caused it, and retries the failed turn's prompt there, once, ahead of
//! any queued prompt. The failed turn stays journaled and its partial items are replayed with
//! the transcript. A child does not report the failed turn to its primary, only the retry. The
//! account that hit its limit is passed over by every session until it resets. Failover only
//! moves to an account of the session's own provider and keeps the session's model: the retry
//! starts that account's CLI on it. Every account takes part, but a fallback one
//! ([`AccountConfig::fallback`]) only once no other is available. With no available
//! account, with the session pinned (its `failover_pin`, else [`FailoverConfig::pin`]), or when
//! the retry hits a limit too, the session is `needs_you` with the limit error; when the retry
//! fails otherwise, as when the account rejects the model, it is `needs_you` with that error,
//! and nothing else is tried.
//!
//! # Titles
//!
//! `rename_session`, from an owner or a member, journals `title_changed` with source `user`
//! `by` that user, trimmed as [`herder_protocol::clean_title`] accepts it, and resends the
//! session list. It is refused as `bad_request` for an invalid title and as a `conflict` once
//! the session is read-only; renaming to the user title it already has journals nothing.
//!
//! Once [`SessionManager::generate_titles`] runs, a small model titles sessions from their
//! conversation, automatically as `auto` and at a `retitle_session` as `ai_requested`
//! ([`titles`]). Renames and generated titles are journaled one at a time, so a title generated
//! meanwhile never replaces a rename it should not.
//!
//! `retitle_session`, from an owner or a member, is refused the same way for a read-only
//! session, and as `unsupported` while titles are not generated, are disabled, or no CLI can
//! title the session; it is accepted once the run has started, and a run that fails changes
//! nothing.
//!
//! # Forks
//!
//! Any session, of this host or, through the hub, of another one whose host is up or gone,
//! can be forked here: its history goes on in a new session ([`SessionManager::fork`], see
//! [`fork`]), and the original is left as it is. A copy of a session that another host took
//! over under the same id, as the hub shows it, is stopped and made `moved`, read-only
//! ([`SessionManager::moved_away`]).
//!
//! # Restart
//!
//! Sessions are read from the store. A turn left open by a daemon that stopped is closed with
//! a `transient` `turn_failed` when the manager opens, before any prompt it left queued starts, after expiring its open approvals the
//! same way as at a turn's end: the CLI that asked is gone. The session then carries on by
//! itself: a note from herder saying it restarted is queued ahead of its other prompts, unless
//! the turn was a setup or itself such a resume. A session's adapter starts lazily on its
//! next prompt, seeded with the journal's items, condensed to fit the model
//! ([`crate::handoff`]).

mod actor;
pub mod artifact_edit;
pub(crate) mod attachments;
mod bot_agents;
mod bot_memory;
pub mod failover;
pub mod fork;
mod hub_sessions;
pub mod hub_work;
pub(crate) mod journal;
mod merge;
mod personal_agent;
pub mod publish;
pub mod remote_children;
mod request_secret;
mod routing;
mod schedule;
mod setup;
mod store_secret;
mod tasks;
pub mod titles;

pub use routing::{Escalation, Notifier};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use anyhow::Context;
use herder_adapters::{AccountUsage, Adapter};
use herder_protocol::{
    Account, AccountId, Attachment, AttachmentId, Bot, BotFact, BotId, Bytes, CommandBody,
    CommandId, CommandResult, ErrorClass, ErrorCode, ErrorInfo, Event, EventBody, FactId, FollowUp,
    HostId, Image, Item, ItemId, JournalRecord, MAX_PROJECT_ICON_BYTES, MAX_TITLE_CHARS,
    PROJECT_ICON_MEDIA_TYPES, PermissionMode, Project, ProjectId, Provider, ProviderLogin,
    SecretRef, SecretValue, Seq, SessionHead, SessionId, SessionOrigin, SessionStatus,
    SessionSummary, ThreadLink, Timestamp, TitleSource, TurnError, TurnId, UsageWindow, UserId,
    clean_title,
};
use herder_store::{Session, Store};
use jiff::SignedDuration;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use actor::{Actor, Request, SessionCommand, Switch};
pub use failover::FailoverConfig;
use failover::Limits;
use journal::Journal;
use tasks::{TaskTools, Tasks};
use titles::Titler;
pub use titles::{TitleCli, TitleClis, TitlesConfig};

use crate::bots::memory;
use crate::config::ProjectSettings;
use crate::hub::HostSecrets;
use crate::hub::cliproxyapi::KEY_SECRET;
use crate::hub::pin::{self, PinProxy};
use crate::mcp::servers::UserServers;
use crate::mcp::{self, Control, Mcp};
use crate::projects::{self, Overrides};
use crate::prs::{self, PrTracker};
use crate::resources::{Admission, Docker, Scopes};
use crate::skills::Skills;
use crate::stalls::{self, Stalls};
use crate::usage::{self, Usage};
use crate::worktree::{self, Worktree, Worktrees, checkpoint};

/// The bot of an id, as it runs now; `None` for one the host does not hold.
pub type BotOf = Arc<dyn Fn(&BotId) -> Option<Bot> + Send + Sync>;

/// How long an archived session's worktree is kept before it is removed.
pub const KEEP_ARCHIVED_WORKTREE: SignedDuration = SignedDuration::from_hours(3 * 24);

/// How often archived sessions' worktrees are checked for removal.
pub const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Where a session manager publishes what clients should see. Calls for one session arrive in
/// order; implementations must not block.
pub trait EventSink: Send + Sync + 'static {
    /// A durable event, after it is stored.
    fn event(&self, event: &Event);
    /// An item started streaming: its state so far. Later deltas append to it.
    fn snapshot(&self, session_id: &SessionId, item: &Item);
    /// Text appended to a streaming item; ephemeral, never journaled.
    fn delta(&self, session_id: &SessionId, item_id: &ItemId, text: &str);
    /// The session list changed: a session was created, or its status, account or project
    /// changed; carries the new list.
    fn sessions_changed(&self, sessions: &[SessionHead]);
    /// An account's usage changed ([`crate::usage`]); carries every account. Calls arrive in
    /// order.
    fn accounts_changed(&self, accounts: &[Account]);
}

/// A provider account on this host: a login the provider's CLI keeps in a config dir, or an
/// endpoint the CLI is pointed at instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountConfig {
    /// Provider the account belongs to; picks the adapter.
    pub provider: Provider,
    /// Display label chosen by the owner.
    pub label: String,
    /// The account's config dir, handed to the adapter; `None` is the CLI's default location.
    /// An endpoint account always has one, herder's own, holding no login.
    pub config_dir: Option<PathBuf>,
    /// Whether picking an account for the provider passes it over while any of its other
    /// accounts is available ([`failover`]); naming it still runs on it.
    pub fallback: bool,
    /// The API server the CLI runs against instead of a login; `None` for a login account.
    pub endpoint: Option<Endpoint>,
}

/// What starts the id of the account on a hub login. It keeps the word from before the hub
/// was renamed: sessions' journals and the config dirs name their account by it, and an id
/// that changed would leave every session on a hub login without a configured account.
pub(crate) const HUB_LOGIN_PREFIX: &str = "vault-";

/// The account on the hub login pinned as `pin`.
fn hub_login_account(pin: &str) -> AccountId {
    AccountId::new(format!("{HUB_LOGIN_PREFIX}{pin}"))
}

/// Whether `account_id` names the account on a hub login ([`hub_login_account`]).
pub(crate) fn is_hub_login_account(account_id: &AccountId) -> bool {
    account_id.as_str().starts_with(HUB_LOGIN_PREFIX)
}

/// The account on the hub's proxy itself, unpinned, for `provider`: Hub, whose sessions run on
/// whichever of the hub's logins the proxy picks.
pub(crate) fn hub_proxy_account(provider: &Provider) -> AccountId {
    AccountId::new(format!("hub-{}", provider.as_str()))
}

/// Whether `account_id` names the account on the hub's proxy ([`hub_proxy_account`]).
pub(crate) fn is_hub_proxy_account(account_id: &AccountId) -> bool {
    [Provider::Claude, Provider::Codex]
        .iter()
        .any(|provider| hub_proxy_account(provider) == *account_id)
}

/// Whether `account_id` names an account the host's hub gives it: Hub, or a hub login.
pub(crate) fn is_hub_account(account_id: &AccountId) -> bool {
    is_hub_login_account(account_id) || is_hub_proxy_account(account_id)
}

/// What the host fetches endpoint account `account_id`'s key from its hub for, as the hub's
/// audit shows it: `endpoint:<id>` in lowercase, or `endpoint` for an id too long for that.
fn key_purpose(account_id: &AccountId) -> String {
    let purpose = format!("endpoint:{}", account_id.as_str().to_ascii_lowercase());
    if herder_protocol::is_valid_secret_purpose(&purpose) {
        purpose
    } else {
        "endpoint".to_owned()
    }
}

/// An API server an endpoint account's CLI is pointed at, such as a CLIProxyAPI or a local
/// model server, which holds the provider credentials outside herder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// Its base URL, `http` or `https`.
    pub url: String,
    /// Its client key; never a provider login token, never sent to clients or logged.
    pub key: EndpointKey,
}

/// Where an endpoint account's client key is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointKey {
    /// In the daemon's config.
    Held(SecretValue),
    /// In a secret on the host's hub, granted to the host for its own use, such as the key
    /// the hub's CLIProxyAPI minted for it; fetched when a CLI starts on the account.
    Secret(SecretRef),
}

/// Every account sessions may run on, by id.
pub type Accounts = BTreeMap<AccountId, AccountConfig>;

/// One adapter per provider; sessions pick theirs by provider.
#[derive(Clone, Default)]
pub struct Adapters(HashMap<Provider, Arc<dyn Adapter>>);

impl Adapters {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the adapter that runs `provider`'s sessions, replacing any earlier one.
    pub fn register(&mut self, provider: Provider, adapter: Arc<dyn Adapter>) {
        self.0.insert(provider, adapter);
    }

    pub(crate) fn get(&self, provider: &Provider) -> Option<Arc<dyn Adapter>> {
        self.0.get(provider).cloned()
    }
}

/// Mints the id of each new turn.
pub type TurnIds = Box<dyn Fn() -> TurnId + Send + Sync>;

/// Turn ids as ULIDs, the daemon's default.
pub fn ulid_turn_ids() -> TurnIds {
    Box::new(|| TurnId::new(ulid::Ulid::generate().to_string()))
}

/// What a session manager runs on.
pub struct Setup {
    /// The journal.
    pub store: Store,
    /// Adapters by provider.
    pub adapters: Adapters,
    /// Accounts sessions may run on.
    pub accounts: Accounts,
    /// Where events go.
    pub sink: Arc<dyn EventSink>,
    /// Turn id minting; [`ulid_turn_ids`] outside tests.
    pub turn_ids: TurnIds,
    /// Where session worktrees go.
    pub worktrees: Worktrees,
    /// Where the images prompts carry are kept, a directory per session.
    pub attachments: PathBuf,
    /// Where chats work, a folder per chat.
    pub chats: PathBuf,
}

impl Inner {
    /// The account `account_id`, as it is now.
    pub(crate) fn account(&self, account_id: &AccountId) -> Option<AccountConfig> {
        self.accounts_lock().get(account_id).cloned()
    }

    fn accounts_lock(&self) -> std::sync::RwLockReadGuard<'_, Accounts> {
        // Every update is one insert or removal, so a poisoned map is consistent.
        self.accounts.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Creates, lists and drives every session on this host. Cheap to clone.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}

struct Inner {
    journal: Journal,
    adapters: Adapters,
    /// Grows as accounts are added ([`SessionManager::add_account`]), shrinks as an owner
    /// removes them ([`SessionManager::remove_account`]), and follows the hub's logins
    /// ([`SessionManager::use_hub_logins`]).
    accounts: RwLock<Accounts>,
    /// The accounts the hub gives the host: its logins, with each login's name on the hub,
    /// and Hub for each of their providers, with no name.
    hub_logins: RwLock<BTreeMap<AccountId, String>>,
    account_settings: Mutex<()>,
    turn_ids: TurnIds,
    worktrees: Worktrees,
    /// Where prompts' images are kept ([`attachments`]).
    attachments: PathBuf,
    /// Where chats work, a folder per chat.
    chats: PathBuf,
    actors: Mutex<HashMap<SessionId, mpsc::UnboundedSender<SessionCommand>>>,
    /// Pull request tracking, once started.
    prs: OnceLock<Arc<PrTracker>>,
    /// Stall watching, once started.
    stalls: OnceLock<Arc<Stalls>>,
    /// herder's MCP server, once started.
    mcp: OnceLock<Arc<Mcp>>,
    /// The user's MCP servers, once set.
    mcp_servers: OnceLock<Arc<UserServers>>,
    /// The daemon as agents drive it through `overview` and `command`, once set.
    control: OnceLock<Arc<dyn Control>>,
    /// The hub's secrets, for `secrets` and `herder secret run`, once set.
    secrets: OnceLock<Arc<HostSecrets>>,
    /// The host's bots, for what their sessions know and `remember` and `forget`, once set.
    bots: OnceLock<BotOf>,
    /// Children's reports and requests waiting for their primaries.
    tasks: Tasks,
    /// Where children's requests that go to the user are announced, once set.
    notifier: OnceLock<Arc<dyn Notifier>>,
    /// The scopes sessions' CLIs run in, once set.
    scopes: OnceLock<Arc<Scopes>>,
    /// The containers sessions started, once tracked.
    docker: OnceLock<Arc<Docker>>,
    /// Every account's limit windows.
    usage: Usage,
    /// Asks the usage poller, once started, for fresh usage.
    refresh_usage: Arc<usage::Refresh>,
    /// What admits turns within the host's capacity, once set.
    admission: OnceLock<Arc<Admission>>,
    /// How sessions fail over, once set; the default otherwise.
    failover: OnceLock<FailoverConfig>,
    /// Accounts that hit a limit, until they reset.
    limits: Limits,
    /// This host and its projects' settings, once set.
    projects: OnceLock<(HostId, Arc<Overrides>)>,
    /// Where turn-end checkpoints go, once set.
    checkpoints: OnceLock<checkpoint::Config>,
    /// The skill library CLIs get, once set.
    skills: OnceLock<Arc<Skills>>,
    /// What generates session titles, once set.
    titler: OnceLock<Titler>,
    /// Held while a title is checked and journaled, so renames and generated titles apply one
    /// at a time.
    titling: Mutex<()>,
    /// Where artifacts are uploaded for their public links, once set; without one, none is.
    publisher: OnceLock<Arc<dyn publish::Publisher>>,
    pub(crate) hub_publications: crate::hub::artifacts::HostPublications,
    /// The artifact edits the hub routes here; unset on a host that runs none.
    artifact_edits: OnceLock<Arc<artifact_edit::ArtifactEdits>>,
    /// The scheduled runs the hub hands this host; unset on a host that takes none.
    hub_work: OnceLock<Arc<hub_work::HubWork>>,
    /// Children on other machines: this host's primaries' and the children it runs for
    /// primaries elsewhere.
    remote: Arc<remote_children::RemoteChildren>,
    /// Where forks find sessions, updated when the hub link changes ([`SessionManager::fork_from`]).
    forks: std::sync::RwLock<Option<Arc<fork::Forks>>>,
    /// Histories clients relay for forks, until the fork takes them.
    uploads: fork::Uploads,
    shutdown: CancellationToken,
}

impl Inner {
    /// Merges `windows` into the account's usage and, when that changed it, publishes every
    /// account.
    /// An account reporting its usage is logged in.
    pub(super) fn report_usage(&self, account_id: &AccountId, windows: Vec<UsageWindow>) {
        let worked = self.limits.worked(account_id);
        match self.usage.report(account_id, windows) {
            Some(usage) => self.publish_accounts(&usage),
            None if worked => self.publish_accounts(&self.usage.all()),
            None => {}
        }
    }

    /// Takes a usage probe's answer, as [`Self::report_usage`] does a session's report.
    fn probed_usage(&self, account_id: &AccountId, usage: herder_adapters::AccountUsage) {
        let worked = self.limits.worked(account_id);
        match self.usage.probed(account_id, usage) {
            Some(usage) => self.publish_accounts(&usage),
            None if worked => self.publish_accounts(&self.usage.all()),
            None => {}
        }
    }

    /// Notes that `account_id` works, and publishes every account when it needed logging in
    /// until now: its sessions' held prompts start.
    pub(super) fn worked(&self, account_id: &AccountId) {
        if self.limits.worked(account_id) {
            self.publish_accounts(&self.usage.all());
        }
    }

    /// Publishes every account, with `usage`.
    fn publish_accounts(&self, usage: &crate::usage::Known) {
        self.journal
            .sink()
            .accounts_changed(&self.account_list(usage));
    }

    /// Every account, with `usage`, as clients see them.
    fn account_list(&self, usage: &crate::usage::Known) -> Vec<Account> {
        let needs_login = self.limits.logins().borrow().clone();
        let proxy = self.secrets.get().and_then(|secrets| secrets.cliproxyapi());
        // The accounts first, then the hub's logins: the order `set_hub_logins` writes them
        // in. The other order deadlocks with it.
        let accounts = self.accounts_lock();
        let hub_logins = self
            .hub_logins
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        crate::accounts::list(
            &accounts,
            usage,
            &needs_login,
            &hub_logins,
            proxy.as_deref(),
        )
    }

    /// Notes that `account_id` hit its limit just now; failover passes it over until it resets.
    /// Whether failover passes `account_id` over now: it hit its limit, could not reach its
    /// endpoint lately, or needs logging in again.
    pub(super) fn limited(&self, account_id: &AccountId) -> bool {
        self.limits.limited(account_id, Timestamp::now())
    }

    pub(super) fn limit_hit(&self, account_id: &AccountId) {
        let usage = self.usage.all();
        let windows = usage.windows.get(account_id).map_or(&[][..], Vec::as_slice);
        self.limits.hit(account_id, windows, Timestamp::now());
    }

    /// Notes what the turn that ended with `end` on `account_id` says about the account: a
    /// completed turn means it works, a failed login that it needs logging in again, which
    /// clients see and failover passes it over for, until it works again; a spent limit that
    /// it waits for its reset.
    pub(super) fn turn_ended_on(&self, account_id: &AccountId, end: &EventBody) {
        match end {
            EventBody::TurnCompleted { .. } => self.worked(account_id),
            // An endpoint account has no login to need: its endpoint refused its key.
            EventBody::TurnFailed { error, .. }
                if error.class == ErrorClass::Auth
                    && self
                        .account(account_id)
                        .is_some_and(|account| account.endpoint.is_none()) =>
            {
                if self.limits.logged_out(account_id, Timestamp::now()) {
                    self.publish_accounts(&self.usage.all());
                }
            }
            EventBody::TurnFailed { error, .. } if error.class == ErrorClass::LimitReached => {
                self.limit_hit(account_id);
            }
            EventBody::TurnFailed { error, .. } if error.class == ErrorClass::Unreachable => {
                self.unreachable(account_id);
            }
            _ => {}
        }
    }

    /// Why `account_id`, which is not an account now, cannot run a turn. Hub or a hub login on
    /// a host linked to a hub is `unreachable`: the host has yet to have it from the hub, as just
    /// after the daemon starts, or the hub no longer lists it, so failover moves the session
    /// or it retries once the hub may be reached again; the message says why the hub has not
    /// answered when it has not. Any other is `fatal`.
    pub(super) fn missing_account(&self, account_id: &AccountId) -> TurnError {
        let secrets = self.secrets.get().filter(|secrets| secrets.linked());
        if let Some(secrets) = secrets
            && is_hub_account(account_id)
        {
            return TurnError {
                class: ErrorClass::Unreachable,
                message: secrets.hub_account_missing(account_id.as_str()),
            };
        }
        TurnError {
            class: ErrorClass::Fatal,
            message: format!("account {account_id} is not configured"),
        }
    }

    /// `account`, account `account_id`, ready for its CLI to start: an endpoint account whose
    /// key is a hub secret gets the key, fetched for the host's own use from the host's
    /// hub, or from memory for a few minutes after. A hub that cannot be reached, with no
    /// key in memory, fails as `unreachable`, as an endpoint that cannot be, so failover moves
    /// the session; a hub that refuses the key fails for its owner.
    pub(super) async fn ready_to_start(
        &self,
        account_id: &AccountId,
        mut account: AccountConfig,
    ) -> Result<AccountConfig, TurnError> {
        let Some(endpoint) = &mut account.endpoint else {
            return Ok(account);
        };
        let EndpointKey::Secret(secret) = &endpoint.key else {
            return Ok(account);
        };
        let fetched = match self.secrets.get() {
            Some(secrets) => {
                secrets
                    .fetch_for_host(&key_purpose(account_id), std::slice::from_ref(secret))
                    .await
            }
            None => Err(tasks::no_hub()),
        };
        match fetched.map(|mut fetched| fetched.pop()) {
            Ok(Some(fetched)) => {
                endpoint.key = EndpointKey::Held(fetched.value);
                Ok(account)
            }
            Ok(None) => Err(TurnError {
                class: ErrorClass::Fatal,
                message: format!("the hub sent no value for {secret}"),
            }),
            Err(error) => {
                let class = match error.code {
                    herder_protocol::SecretErrorCode::HubUnreachable => ErrorClass::Unreachable,
                    _ => ErrorClass::Fatal,
                };
                Err(TurnError {
                    class,
                    message: format!(
                        "cannot get the client key of account {account_id} from the hub \
                         secret {secret}: {}",
                        error.message
                    ),
                })
            }
        }
    }

    /// Notes that `account_id` could not reach its endpoint just now; failover passes it over
    /// until the returned time ([`failover::UNREACHABLE`]).
    pub(super) fn unreachable(&self, account_id: &AccountId) -> Timestamp {
        self.limits.unreachable(account_id, Timestamp::now())
    }

    /// Latest future reset among exhausted windows; unknown reset times need user action.
    pub(super) fn limit_reset(&self, account_id: &AccountId) -> Option<Timestamp> {
        self.usage
            .all()
            .windows
            .get(account_id)?
            .iter()
            .filter(|window| window.used_percent >= 100.0)
            .filter_map(|window| window.resets_at)
            .filter(|at| *at > Timestamp::now())
            .max()
    }

    /// The available account of `provider` with the most room left, other than `except`.
    pub(super) fn available_account(
        &self,
        provider: &Provider,
        except: Option<&AccountId>,
    ) -> Option<AccountId> {
        let accounts = self.accounts_lock();
        let choice = failover::Choice {
            accounts: &accounts,
            adapters: &self.adapters,
            usage: &self.usage.all().windows,
            limits: &self.limits,
            now: Timestamp::now(),
        };
        failover::best(&choice, provider, except)
    }

    /// The setup command of `repo`'s project and how long it may run, if it has one.
    pub(super) async fn setup_command(&self, repo: &Path) -> Option<(String, std::time::Duration)> {
        let (host, overrides) = self.projects.get()?.clone();
        let config = overrides.config();
        let timeout = config.setup_timeout;
        let repo = repo.to_owned();
        let project =
            tokio::task::spawn_blocking(move || projects::of_repo(&host, &repo, &config.entries))
                .await
                .ok()??;
        Some((project.setup_command?, timeout))
    }

    /// Whether sessions stay on their account when it hits a limit.
    pub(super) fn pinned(&self) -> bool {
        self.failover.get().is_some_and(|config| config.pin)
    }
}

impl SessionManager {
    /// Opens the manager on `setup`, closing turns left open by a previous daemon and queueing
    /// their resume. Sessions stop
    /// their adapters once `shutdown` is cancelled.
    pub async fn open(setup: Setup, shutdown: CancellationToken) -> anyhow::Result<Self> {
        let journal = Journal::new(setup.store, setup.sink);
        let tasks = Tasks::default();
        let remote = Arc::new(remote_children::RemoteChildren::default());
        for session in journal.sessions().await? {
            if matches!(
                session.status,
                SessionStatus::Running
                    | SessionStatus::NeedsYou
                    | SessionStatus::WaitingForCapacity
            ) {
                actor::close_abandoned_turn(
                    &journal,
                    &tasks,
                    &remote,
                    &session,
                    "the daemon stopped during this turn",
                    SessionStatus::NeedsYou,
                    true,
                )
                .await?;
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                journal,
                adapters: setup.adapters,
                accounts: RwLock::new(setup.accounts),
                hub_logins: RwLock::default(),
                account_settings: Mutex::new(()),
                turn_ids: setup.turn_ids,
                worktrees: setup.worktrees,
                attachments: setup.attachments,
                chats: setup.chats,
                actors: Mutex::new(HashMap::new()),
                prs: OnceLock::new(),
                stalls: OnceLock::new(),
                mcp: OnceLock::new(),
                mcp_servers: OnceLock::new(),
                control: OnceLock::new(),
                bots: OnceLock::new(),
                secrets: OnceLock::new(),
                tasks,
                notifier: OnceLock::new(),
                scopes: OnceLock::new(),
                usage: Usage::default(),
                refresh_usage: Arc::default(),
                admission: OnceLock::new(),
                docker: OnceLock::new(),
                failover: OnceLock::new(),
                limits: Limits::default(),
                projects: OnceLock::new(),
                checkpoints: OnceLock::new(),
                skills: OnceLock::new(),
                titler: OnceLock::new(),
                titling: Mutex::new(()),
                publisher: OnceLock::new(),
                hub_publications: Default::default(),
                artifact_edits: OnceLock::new(),
                hub_work: OnceLock::new(),
                remote,
                forks: std::sync::RwLock::new(None),
                uploads: fork::Uploads::default(),
                shutdown,
            }),
        })
    }

    /// Applies a command from `by`, from whichever client sent it. Effects arrive at the sink.
    ///
    /// Command-id idempotency is the caller's ([`Self::handle_once`]): this applies every call.
    pub async fn handle(
        &self,
        by: UserId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        self.handle_from(by, command, None, None).await
    }

    /// Refuses to promote `session_id` unless it is a helper: a child, on this host, of a
    /// personal agent's session.
    async fn promotable(&self, session_id: &SessionId) -> Result<(), ErrorInfo> {
        let not_helper = || {
            error(
                ErrorCode::BadRequest,
                "only a personal agent's helper, one of its children, is promoted",
            )
        };
        let session = self
            .inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| error(ErrorCode::NotFound, format!("no session {session_id}")))?;
        let (Some(parent), None) = (session.parent, session.parent_host) else {
            return Err(not_helper());
        };
        let parent = self
            .inner
            .journal
            .session(parent)
            .await
            .map_err(internal)?
            .ok_or_else(not_helper)?;
        if parent.personal_agent.is_none() {
            return Err(not_helper());
        }
        Ok(())
    }

    /// Applies a command as [`Self::handle`] does; a session it creates records that `origin`,
    /// the bot that started it, did, or that it is `schedule_run`'s session.
    pub async fn handle_from(
        &self,
        by: UserId,
        command: CommandBody,
        origin: Option<SessionOrigin>,
        schedule_run: Option<herder_protocol::RunRef>,
    ) -> Result<CommandResult, ErrorInfo> {
        // Restoring an archived session must not race a login-directory edit.
        let _settings = if matches!(&command, CommandBody::UnarchiveSession { .. }) {
            Some(self.inner.account_settings.lock().await)
        } else {
            None
        };
        let (session_id, request) = match command {
            CommandBody::CreateSession {
                repo,
                project_id,
                chat,
                branch,
                account_id,
                provider,
                model,
                permission_mode,
                failover_pin,
            } => {
                let (repo, project) = if chat {
                    if repo.is_some() || project_id.is_some() || branch.is_some() {
                        return Err(error(
                            ErrorCode::BadRequest,
                            "a chat is about no repository: drop `repo`, `project_id` and \
                             `branch`",
                        ));
                    }
                    (String::new(), None)
                } else {
                    self.resolve_repo(repo, project_id)?
                };
                let account_id = self.pick_account(account_id, provider, project.as_ref())?;
                let permission_mode = permission_mode
                    .or(project.and_then(|project| project.default_permission_mode))
                    .unwrap_or(PermissionMode::Ask);
                let request = CreateRequest {
                    repo,
                    branch,
                    account_id,
                    model,
                    permission_mode,
                    parent: None,
                    task: None,
                    failover_pin,
                    chat,
                    origin,
                    remote: None,
                    personal_agent: None,
                    schedule_run,
                };
                let (session_id, _) = self.create_session(Some(by), request).await?;
                return Ok(CommandResult::SessionCreated { session_id });
            }
            CommandBody::SendPrompt {
                session_id,
                text,
                images,
                files,
            } => (
                session_id,
                Request::SendPrompt {
                    text,
                    images,
                    files,
                    queued: None,
                    prompt_id: None,
                },
            ),
            CommandBody::GetAttachment {
                session_id,
                attachment_id,
                preview,
            } => return self.attachment(&session_id, &attachment_id, preview).await,
            CommandBody::UnarchiveSession { session_id } => (session_id, Request::Unarchive),
            CommandBody::PromoteSession { session_id } => {
                self.promotable(&session_id).await?;
                (session_id, Request::Promote)
            }
            CommandBody::ListDirectory { path } => {
                return tokio::task::spawn_blocking(move || crate::browse::list(&path))
                    .await
                    .map_err(|err| error(ErrorCode::Internal, format!("{err}")))?;
            }
            CommandBody::AddProject { path } => return self.add_project(&path).await,
            CommandBody::CloneProject { url, path } => {
                return self.clone_project(&url, path.as_deref()).await;
            }
            CommandBody::InstallDeveloperTools => {
                crate::needs::install_developer_tools().await?;
                return Ok(CommandResult::Applied);
            }
            CommandBody::UploadHistory { session_id, part } => {
                self.upload_history(by, session_id, part).await?;
                return Ok(CommandResult::Applied);
            }
            CommandBody::ForkSession {
                session_id,
                account_id,
                relay,
            } => {
                let request = fork::Request {
                    session_id,
                    account_id,
                };
                let forked = self.fork(request, relay, by).await?;
                return Ok(CommandResult::SessionForked {
                    session_id: forked.session_id,
                    account_id: forked.account_id,
                    forked_from: forked.forked_from,
                    from_host_id: forked.from_host_id,
                });
            }
            CommandBody::SetProjectSettings {
                project_id,
                name,
                default_permission_mode,
                default_account,
                setup_command,
                icon_background,
                private_artifacts,
            } => {
                let settings = ProjectSettings {
                    name,
                    default_permission_mode,
                    default_account,
                    setup_command,
                    icon_background,
                    private_artifacts,
                };
                return self.set_project_settings(&project_id, settings).await;
            }
            CommandBody::RemoveProject { project_id } => {
                return self.remove_project(&project_id).await;
            }
            CommandBody::UseHubAccounts => return self.use_hub_accounts().await,
            CommandBody::GetHubWork => {
                let work = self.hub_work().ok_or_else(no_hub_work)?;
                return Ok(CommandResult::HubWork {
                    settings: work.settings(),
                });
            }
            CommandBody::SetHubWork { settings } => {
                let work = self.hub_work().ok_or_else(no_hub_work)?;
                return Ok(CommandResult::HubWork {
                    settings: work.set(settings).await?,
                });
            }
            CommandBody::SetProjectIcon { project_id, icon } => {
                return self.set_project_icon(&project_id, icon).await;
            }
            CommandBody::GetProjectIcon { project_id } => {
                return self.project_icon(&project_id).await;
            }
            CommandBody::Interrupt { session_id } => (session_id, Request::Interrupt),
            CommandBody::RemoveQueued {
                session_id,
                prompt_id,
            } => (session_id, Request::RemoveQueued { prompt_id }),
            CommandBody::MoveQueued {
                session_id,
                prompt_id,
                before,
            } => (session_id, Request::MoveQueued { prompt_id, before }),
            CommandBody::SendQueuedNow {
                session_id,
                prompt_id,
            } => (session_id, Request::SendQueuedNow { prompt_id }),
            CommandBody::MergeQueued {
                session_id,
                prompt_ids,
            } => (session_id, Request::MergeQueued { prompt_ids }),
            CommandBody::SetModel { session_id, model } => {
                (session_id, Request::SetModel { model })
            }
            CommandBody::SetPermissionMode { session_id, mode } => {
                (session_id, Request::SetPermissionMode { mode })
            }
            CommandBody::AnswerApproval {
                session_id,
                approval_id,
                decision,
            } => (
                session_id,
                Request::AnswerApproval {
                    approval_id,
                    decision,
                },
            ),
            CommandBody::GetSecretToStore {
                session_id,
                approval_id,
            } => (session_id, Request::GetSecretToStore { approval_id }),
            CommandBody::ConfirmSecretStored {
                session_id,
                approval_id,
                set,
                ..
            } => (
                session_id,
                Request::ConfirmSecretStored { approval_id, set },
            ),
            CommandBody::AnswerQuestion {
                session_id,
                question_id,
                answer,
                images,
                files,
            } => (
                session_id,
                Request::AnswerQuestion {
                    question_id,
                    answer,
                    images,
                    files,
                },
            ),
            CommandBody::ArchiveSession { session_id } => {
                return self.archive(by, session_id).await;
            }
            CommandBody::RenameSession { session_id, title } => {
                return self.rename(by, session_id, &title).await;
            }
            CommandBody::RetitleSession { session_id } => {
                return self.retitle(by, session_id).await;
            }
            CommandBody::LinkPr { session_id, number } => {
                return self.prs()?.link(by, session_id, number).await;
            }
            CommandBody::UnlinkPr { session_id, number } => {
                return self.prs()?.unlink(by, session_id, number).await;
            }
            CommandBody::ComposeDown {
                session_id,
                project,
            } => return self.compose_down(&session_id, &project).await,
            CommandBody::SwitchAccount {
                session_id,
                account_id,
            } => (
                session_id,
                Request::Switch {
                    account_id,
                    to: Switch::Account,
                },
            ),
            CommandBody::SwitchProvider {
                session_id,
                account_id,
                model,
            } => (
                session_id,
                Request::Switch {
                    account_id,
                    to: Switch::Provider { model },
                },
            ),
            CommandBody::OpenTerminal { .. }
            | CommandBody::SetAccountSettings { .. }
            | CommandBody::AddAccount { .. }
            | CommandBody::AddEndpointAccount { .. }
            | CommandBody::RemoveAccount { .. }
            | CommandBody::InstallProvider { .. }
            | CommandBody::LogInAccount { .. }
            | CommandBody::AttachTerminal { .. }
            | CommandBody::DetachTerminal { .. }
            | CommandBody::CloseTerminal { .. }
            | CommandBody::ResizeTerminal { .. }
            | CommandBody::TerminalInput { .. }
            | CommandBody::RevokeDevice { .. }
            | CommandBody::PasskeyChallenge
            | CommandBody::ListPeople
            | CommandBody::Invite { .. }
            | CommandBody::SetPersonRole { .. }
            | CommandBody::RevokePerson { .. }
            | CommandBody::ClaimUsers { .. }
            | CommandBody::DecideLeftover { .. }
            | CommandBody::MergePerson { .. }
            | CommandBody::ApproveAction { .. }
            | CommandBody::RefuseAction { .. }
            | CommandBody::AddPasskey { .. }
            | CommandBody::RemovePasskey { .. }
            | CommandBody::InspectBrowserLogin { .. }
            | CommandBody::ApproveBrowserLogin { .. }
            | CommandBody::ListBrowserSessions
            | CommandBody::RevokeBrowserSession { .. }
            | CommandBody::ApproveLogin { .. }
            | CommandBody::TrustDevice { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "the session manager does not handle this command yet",
                ));
            }
            // The daemon's settings answer these ([`crate::settings`]).
            CommandBody::GetSettings
            | CommandBody::SetSettings { .. }
            | CommandBody::SetResourceLimits { .. }
            | CommandBody::RestartDaemon
            | CommandBody::UpdateDaemon { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this daemon's settings are not changed from a client",
                ));
            }
            // The daemon's bots answer these ([`crate::bots`]).
            CommandBody::ListBots
            | CommandBody::PutBot { .. }
            | CommandBody::RemoveBot { .. }
            | CommandBody::GetBotStatus
            | CommandBody::GetBotMemory { .. }
            | CommandBody::SetBotFact { .. }
            | CommandBody::DeleteBotFact { .. }
            | CommandBody::ClearBotMemory { .. } => {
                return Err(error(ErrorCode::Unsupported, "this daemon holds no bots"));
            }
            // Each connection answers it itself, ahead of its queued replays.
            CommandBody::GetLatestEvents { .. } | CommandBody::ShowSessions { .. } => {
                return Err(error(ErrorCode::BadRequest, "not a command of a session"));
            }
            // The daemon's hub link answers these ([`crate::hub::Link`]).
            CommandBody::GetHubLink
            | CommandBody::LinkHub { .. }
            | CommandBody::SetHubLink { .. }
            | CommandBody::UnlinkHub
            | CommandBody::InstallHub => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this daemon cannot back up to a hub",
                ));
            }
            command @ (CommandBody::PutSkill { .. }
            | CommandBody::DeleteSkill { .. }
            | CommandBody::ImportSkill { .. }
            | CommandBody::SetSkillEnabled { .. }) => {
                let skills = self.inner.skills.get().ok_or_else(|| {
                    error(ErrorCode::Unsupported, "this daemon has no skill library")
                })?;
                return skills.command(command).await;
            }
            CommandBody::PairHubHost { .. } | CommandBody::RevokeHubHost { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this daemon is not a hub; pair hosts on the hub",
                ));
            }
            CommandBody::ListProviderLogins
            | CommandBody::StartProviderLogin { .. }
            | CommandBody::CompleteProviderLogin { .. }
            | CommandBody::CancelProviderLogin { .. }
            | CommandBody::SetProviderLogin { .. }
            | CommandBody::RemoveProviderLogin { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: provider logins live in the CLIProxyAPI next \
                     to the hub it is linked to; manage them on that hub's page in the \
                     herder app",
                ));
            }
            CommandBody::GetHubUsage { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: what each hub login used, on every machine, \
                     is added up on the hub it is linked to; ask it there, or ask this machine \
                     for its own usage with get_usage_summary",
                ));
            }
            CommandBody::GetRemoteAccess
            | CommandBody::SetRemoteAccess { .. }
            | CommandBody::EnrollWireGuard { .. }
            | CommandBody::UnenrollWireGuard
            | CommandBody::GetRelayToken
            | CommandBody::GetSignInPass
            | CommandBody::RegisterPush { .. }
            | CommandBody::UnregisterPush => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: herder's WireGuard and the Cloudflare relay \
                     and tunnel are set up on the hub it is linked to",
                ));
            }
            CommandBody::GetWebArtifacts
            | CommandBody::SetWebArtifacts { .. }
            | CommandBody::CheckWebArtifacts { .. }
            | CommandBody::ListPublishedArtifacts
            | CommandBody::UnpublishArtifact { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: web artifacts are set up and published on the \
                     hub it is linked to",
                ));
            }
            CommandBody::CreateSecretSet { .. }
            | CommandBody::DeleteSecretSet { .. }
            | CommandBody::PutSecret { .. }
            | CommandBody::DeleteSecret { .. }
            | CommandBody::GrantSecretSet { .. }
            | CommandBody::RevokeSecretSet { .. }
            | CommandBody::ListSecrets
            | CommandBody::ListSecretAudit { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: secrets live on the hub it is linked to; \
                     manage them on that hub's Secrets tab in the herder app, or have an \
                     agent store a file's contents with store_secret or ask the user for a \
                     value with request_secret",
                ));
            }
            CommandBody::AddSchedule { .. }
            | CommandBody::ListSchedules
            | CommandBody::GetSchedule { .. }
            | CommandBody::EditSchedule { .. }
            | CommandBody::PauseSchedule { .. }
            | CommandBody::RunSchedule { .. }
            | CommandBody::DeleteSchedule { .. }
            | CommandBody::GetScheduledJobs
            | CommandBody::SetScheduledJobs { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: scheduled jobs live on the hub it is linked to",
                ));
            }
            CommandBody::GetTrackerIntegration { .. }
            | CommandBody::SetTrackerIntegration { .. }
            | CommandBody::ConnectTracker { .. }
            | CommandBody::DisconnectTracker { .. }
            | CommandBody::ListTrackerProjects { .. }
            | CommandBody::GetTaskSettings { .. }
            | CommandBody::SetTaskSettings { .. }
            | CommandBody::ListTasks
            | CommandBody::StartTask { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: Basecamp and Jira tasks live on the hub it is \
                     linked to",
                ));
            }
            CommandBody::GetPersonalAgent
            | CommandBody::SetPersonalAgentName { .. }
            | CommandBody::SetPersonalAgentDefaults { .. }
            | CommandBody::SetPersonalAgentEnabled { .. }
            | CommandBody::ListLedger
            | CommandBody::PutLedgerEntry { .. }
            | CommandBody::DeleteLedgerEntry { .. }
            | CommandBody::GetPersonalMemory
            | CommandBody::SetPersonalFact { .. }
            | CommandBody::DeletePersonalFact { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: personal agents live on the hub it is linked to",
                ));
            }
            CommandBody::PlaceSession { .. }
            | CommandBody::ListPlacements
            | CommandBody::CancelPlacement { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this machine is not a hub: ask the hub it is linked to for a session on \
                     the best machine",
                ));
            }
            // Every user sees every session, children included, so owners and members get
            // the same totals.
            CommandBody::GetUsageSummary { period } => {
                let since = period.start(Timestamp::now());
                let totals = self
                    .inner
                    .journal
                    .usage_totals(since)
                    .await
                    .map_err(internal)?;
                let failovers = self
                    .inner
                    .journal
                    .failover_totals(since)
                    .await
                    .map_err(internal)?;
                return Ok(CommandResult::UsageSummary {
                    period,
                    since,
                    totals,
                    failovers,
                });
            }
        };
        self.send(session_id, Some(by), request).await
    }

    /// Applies `by`'s command `command_id` once, across daemon restarts too: a resend of a
    /// command accepted before is answered with its first result and not applied again. A
    /// rejected command changed nothing, so it is not remembered and a resend is tried afresh.
    ///
    /// The result is remembered after the command applied and before it is answered, so a
    /// daemon that stops in between can still apply a resend twice.
    pub async fn handle_once(
        &self,
        by: UserId,
        command_id: CommandId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        if changes_nothing(&command) {
            return self.handle(by, command).await;
        }
        let journal = &self.inner.journal;
        let remembered = journal
            .command_result(by.clone(), command_id.clone())
            .await
            .map_err(internal)?;
        if let Some(result) = remembered {
            return Ok(result);
        }
        let result = self.handle(by.clone(), command).await?;
        if let Err(err) = journal
            .record_command_result(by, command_id.clone(), result.clone())
            .await
        {
            warn!(%command_id, "cannot remember an accepted command: {err:#}");
        }
        Ok(result)
    }

    /// Starts every session a previous daemon left prompts queued in, so they run without
    /// waiting for a command: call it once everything sessions run on is set up. The prompts
    /// start in order as the host admits them.
    pub async fn resume(&self) -> anyhow::Result<()> {
        for session_id in self.inner.journal.sessions_with_queued_prompts().await? {
            if let Err(err) = self.actor(&session_id).await {
                warn!(%session_id, "cannot resume the queued prompts: {}", err.message);
            }
        }
        Ok(())
    }

    /// Starts pull request tracking ([`crate::prs`]) for every session, until the manager's
    /// shutdown; once per manager.
    pub async fn track_prs(&self, config: prs::Config) -> anyhow::Result<Arc<PrTracker>> {
        let inner = &self.inner;
        if inner.prs.get().is_some() {
            anyhow::bail!("pull requests are tracked already");
        }
        let tracker = PrTracker::start(
            inner.journal.clone(),
            config,
            self.prompter(),
            self.on_merged(),
            inner.shutdown.clone(),
        )
        .await?;
        let _ = inner.prs.set(Arc::clone(&tracker));
        Ok(tracker)
    }

    /// Starts watching every session for stalls ([`crate::stalls`]) until the manager's
    /// shutdown; once per manager.
    pub fn watch_stalls(&self, config: stalls::Config) -> anyhow::Result<Arc<Stalls>> {
        let inner = &self.inner;
        if inner.stalls.get().is_some() {
            anyhow::bail!("stalls are watched already");
        }
        let watcher = Stalls::start(
            inner.journal.clone(),
            config,
            self.prompter(),
            inner.shutdown.clone(),
        );
        let _ = inner.stalls.set(Arc::clone(&watcher));
        Ok(watcher)
    }

    /// Sends follow-up prompts to idle sessions, while the manager lives.
    fn prompter(&self) -> prs::Prompter {
        let manager = Arc::downgrade(&self.inner);
        Box::new(move |session_id, text, follow_up| {
            let manager = manager.upgrade().map(|inner| Self { inner });
            Box::pin(async move {
                match manager {
                    Some(manager) => manager.follow_up(session_id, text, follow_up).await,
                    None => false,
                }
            })
        })
    }

    /// Tells the manager of merged pull requests, while it lives.
    fn on_merged(&self) -> prs::OnMerged {
        let manager = Arc::downgrade(&self.inner);
        Box::new(move |session_id| {
            let manager = manager.upgrade().map(|inner| Self { inner });
            Box::pin(async move {
                if let Some(manager) = manager {
                    manager.pr_merged(&session_id).await;
                }
            })
        })
    }

    /// One of `session_id`'s pull requests was merged: a child that is done is archived
    /// ([`tasks`]). Only a live child's actor is asked; nothing starts for anything else.
    pub async fn pr_merged(&self, session_id: &SessionId) {
        let live_child = matches!(
            self.inner.journal.session(session_id.clone()).await,
            Ok(Some(session))
                if session.parent.is_some() && session.status == SessionStatus::Idle
        );
        if live_child
            && let Err(err) = self
                .send(session_id.clone(), None, Request::ArchiveIfDone)
                .await
        {
            warn!(%session_id, "cannot archive the merged child: {}", err.message);
        }
    }

    /// Starts herder's MCP server ([`crate::mcp`]) with the task tools ([`tasks`]) until the
    /// manager's shutdown, and registers it with every session's CLI from its next start; once
    /// per manager.
    pub fn serve_mcp(&self, config: mcp::Config) -> anyhow::Result<()> {
        let inner = &self.inner;
        if inner.mcp.get().is_some() {
            anyhow::bail!("the MCP server runs already");
        }
        let tools = Arc::new(TaskTools {
            inner: Arc::downgrade(inner),
        });
        let _ = inner
            .mcp
            .set(Mcp::start(config, tools, inner.shutdown.clone())?);
        Ok(())
    }

    /// Lets agents drive the daemon through `control` with the `overview` and `command`
    /// tools; once per manager. Without it, those tools are unsupported.
    pub fn serve_control(&self, control: Arc<dyn Control>) -> anyhow::Result<()> {
        self.inner
            .control
            .set(control)
            .map_err(|_| anyhow::anyhow!("agents drive the daemon already"))
    }

    /// Lets sessions use the secrets their host's hub grants it, through `secrets`; once per
    /// manager. Without it, sessions have no secrets.
    pub fn use_secrets(&self, secrets: Arc<HostSecrets>) -> anyhow::Result<()> {
        self.inner
            .secrets
            .set(secrets)
            .map_err(|_| anyhow::anyhow!("sessions use secrets already"))
    }

    /// Tells the sessions each bot of `bots` starts what the bot knows, and gives them
    /// `remember` and `forget`; once per manager. Without it, no session is a bot's.
    pub fn serve_bots(&self, bots: BotOf) -> anyhow::Result<()> {
        self.inner
            .bots
            .set(bots)
            .map_err(|_| anyhow::anyhow!("sessions know their bots already"))
    }

    /// The facts the bot `bot_id` remembers.
    pub async fn bot_facts(&self, bot_id: &BotId) -> Result<Vec<BotFact>, ErrorInfo> {
        self.inner
            .journal
            .bot_facts(bot_id.clone())
            .await
            .map_err(internal)
    }

    /// Applies `change` to the facts the bot `bot_id` remembers; resolves to the fact it set,
    /// if any, and the facts as they are now, or to why it was refused, changing nothing.
    pub async fn change_bot_facts(
        &self,
        bot_id: &BotId,
        change: memory::Change,
    ) -> Result<Result<(Option<FactId>, Vec<BotFact>), memory::Refused>, ErrorInfo> {
        self.inner
            .journal
            .change_bot_facts(bot_id.clone(), move |facts| change.apply(facts))
            .await
            .map_err(internal)
    }

    /// Gives every session's CLI the user's MCP servers `servers` from its next start, as they
    /// are at each start; once per manager. Without it, CLIs get herder's own server only.
    pub fn use_mcp_servers(&self, servers: Arc<UserServers>) -> anyhow::Result<()> {
        self.inner
            .mcp_servers
            .set(servers)
            .map_err(|_| anyhow::anyhow!("sessions use MCP servers already"))
    }

    /// Runs every session's CLI in a scope of `scopes` from its next start; once per manager.
    /// Without it, CLIs run without resource limits.
    pub fn limit_resources(&self, scopes: Arc<Scopes>) -> anyhow::Result<()> {
        self.inner
            .scopes
            .set(scopes)
            .map_err(|_| anyhow::anyhow!("resources are limited already"))
    }

    /// Lets owners bring down the Compose projects `docker` tracks for sessions; once per
    /// manager. Without it, `compose_down` is unsupported.
    pub fn track_containers(&self, docker: Arc<Docker>) -> anyhow::Result<()> {
        self.inner
            .docker
            .set(docker)
            .map_err(|_| anyhow::anyhow!("containers are tracked already"))
    }

    /// Starts every turn from now on only once `admission` admits it; once per manager.
    /// Without it, turns start as soon as their session is free.
    pub fn admit_turns(&self, admission: Arc<Admission>) -> anyhow::Result<()> {
        self.inner
            .admission
            .set(admission)
            .map_err(|_| anyhow::anyhow!("turns are admitted already"))
    }

    /// Titles and summarizes sessions as `config` says, with the CLI `clis` names for each
    /// provider ([`titles`]); once per manager. Without it, sessions get only the titles users
    /// type, no summaries, and `retitle_session` is unsupported.
    pub fn generate_titles(&self, config: TitlesConfig, clis: TitleClis) -> anyhow::Result<()> {
        self.inner
            .titler
            .set(Titler::new(config, clis))
            .map_err(|_| anyhow::anyhow!("titles are generated already"))
    }

    /// Fails sessions over as `config` says ([`failover`]); once per manager. Without it,
    /// sessions are not pinned.
    pub fn configure_failover(&self, config: FailoverConfig) -> anyhow::Result<()> {
        self.inner
            .failover
            .set(config)
            .map_err(|_| anyhow::anyhow!("failover is configured already"))
    }

    /// Runs the setup command of its project, as `projects` on `host` resolves it, in every new
    /// session's worktree from now on, and lets owners change `projects` with `add_project` and
    /// `set_project_settings`; once per manager. Without it, worktrees get no setup and those
    /// commands are unsupported.
    pub fn manage_projects(&self, host: HostId, projects: Arc<Overrides>) -> anyhow::Result<()> {
        self.inner
            .projects
            .set((host, projects))
            .map_err(|_| anyhow::anyhow!("projects are managed already"))
    }

    /// The bytes of `attachment`, an image or file a prompt of `session_id` carried.
    pub(crate) async fn attachment_data(
        &self,
        session_id: &SessionId,
        attachment: &Attachment,
    ) -> Result<Bytes, ErrorInfo> {
        attachments::load(&self.inner.attachments, session_id, attachment).await
    }

    /// The bytes of the image or file `attachment_id` a prompt of `session_id` carried, or
    /// with `preview` a published artifact's preview ([`crate::hub::preview::for_app`]).
    async fn attachment(
        &self,
        session_id: &SessionId,
        attachment_id: &AttachmentId,
        preview: bool,
    ) -> Result<CommandResult, ErrorInfo> {
        self.inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| not_found(session_id))?;
        let fetched =
            attachments::fetch(&self.inner.attachments, session_id, attachment_id).await?;
        crate::hub::preview::answer(
            fetched.media_type,
            fetched.data,
            fetched.name.filter(|_| preview),
        )
        .await
    }

    /// Declares the repository at `path` as a project ([`Overrides::add`]).
    async fn add_project(&self, path: &str) -> Result<CommandResult, ErrorInfo> {
        let (host, overrides) = self.projects()?;
        let repo = crate::browse::absolute(path)?;
        let added = tokio::task::spawn_blocking(move || {
            if !repo.is_dir() {
                return Err(error(
                    ErrorCode::BadRequest,
                    format!("{} is not a folder", repo.display()),
                ));
            }
            overrides.add(&host, &repo).map_err(internal)
        })
        .await
        .map_err(|err| error(ErrorCode::Internal, format!("{err}")))?;
        let project_id = added?;
        Ok(CommandResult::ProjectAdded { project_id })
    }

    /// Clones `url` into the new folder `path`, else into the projects dir ([`crate::projects::clone::folder`]),
    /// and declares the clone as a project
    /// ([`Self::add_project`]).
    async fn clone_project(
        &self,
        url: &str,
        path: Option<&str>,
    ) -> Result<CommandResult, ErrorInfo> {
        let (_, overrides) = self.projects()?;
        let repo = match path {
            Some(path) => crate::browse::absolute(path)?,
            None => {
                let dir = overrides.config().dir;
                if !dir.is_absolute() {
                    return Err(error(
                        ErrorCode::Unsupported,
                        "this host has no projects dir",
                    ));
                }
                crate::projects::clone::folder(&dir, url).ok_or_else(|| {
                    error(
                        ErrorCode::BadRequest,
                        format!("{url:?} names no repository to clone"),
                    )
                })?
            }
        };
        crate::projects::clone::clone(url, &repo).await?;
        let path = repo
            .to_str()
            .ok_or_else(|| error(ErrorCode::BadRequest, "the clone's path is not UTF-8"))?;
        self.add_project(path).await
    }

    /// Replaces the settings of `project_id`, one of the listed projects
    /// ([`Overrides::set`]).
    async fn set_project_settings(
        &self,
        project_id: &ProjectId,
        settings: ProjectSettings,
    ) -> Result<CommandResult, ErrorInfo> {
        let (_, overrides) = self.projects()?;
        let project = self.listed_project(project_id)?;
        if let Some(account_id) = &settings.default_account
            && self.inner.account(account_id).is_none()
        {
            return Err(error(
                ErrorCode::NotFound,
                format!("account {account_id} does not exist"),
            ));
        }
        if let Some(colour) = &settings.icon_background
            && !crate::config::is_rgb_hex(colour)
        {
            return Err(error(
                ErrorCode::BadRequest,
                format!("icon_background {colour:?} is not a #rrggbb colour"),
            ));
        }
        tokio::task::spawn_blocking(move || overrides.set(&project, settings).map_err(internal))
            .await
            .map_err(|err| error(ErrorCode::Internal, format!("{err}")))??;
        Ok(CommandResult::Applied)
    }

    /// Removes `project_id`, one of the listed projects, unless a session not archived runs in
    /// one of its clones ([`Overrides::remove`]).
    async fn remove_project(&self, project_id: &ProjectId) -> Result<CommandResult, ErrorInfo> {
        let (_, overrides) = self.projects()?;
        let project = self.listed_project(project_id)?;
        let live = self
            .inner
            .journal
            .sessions()
            .await
            .map_err(internal)?
            .into_iter()
            .filter(|session| {
                session.status != SessionStatus::Archived && project.paths.contains(&session.repo)
            })
            .count();
        if live > 0 {
            return Err(error(
                ErrorCode::Conflict,
                format!(
                    "project {project_id} has {live} live session{}; archive {} first",
                    if live == 1 { "" } else { "s" },
                    if live == 1 { "it" } else { "them" },
                ),
            ));
        }
        tokio::task::spawn_blocking(move || overrides.remove(&project).map_err(internal))
            .await
            .map_err(|err| error(ErrorCode::Internal, format!("{err}")))??;
        Ok(CommandResult::Applied)
    }

    /// Keeps `icon` as the uploaded icon of `project_id`, one of the listed projects, or
    /// deletes its upload when `None` ([`Overrides::set_icon`]).
    async fn set_project_icon(
        &self,
        project_id: &ProjectId,
        icon: Option<Image>,
    ) -> Result<CommandResult, ErrorInfo> {
        let (_, overrides) = self.projects()?;
        let project = self.listed_project(project_id)?;
        if let Some(icon) = &icon {
            if !PROJECT_ICON_MEDIA_TYPES.contains(&icon.media_type.as_str()) {
                return Err(error(
                    ErrorCode::BadRequest,
                    format!(
                        "a project icon must be one of {}, not {}",
                        PROJECT_ICON_MEDIA_TYPES.join(", "),
                        icon.media_type
                    ),
                ));
            }
            if icon.data.0.is_empty() || icon.data.0.len() > MAX_PROJECT_ICON_BYTES {
                return Err(error(
                    ErrorCode::BadRequest,
                    format!(
                        "a project icon must have 1 to {MAX_PROJECT_ICON_BYTES} bytes, not {}",
                        icon.data.0.len()
                    ),
                ));
            }
        }
        tokio::task::spawn_blocking(move || {
            let icon = icon
                .as_ref()
                .map(|icon| (icon.media_type.as_str(), icon.data.0.as_slice()));
            overrides
                .set_icon(&project.project_id, icon)
                .map_err(internal)
        })
        .await
        .map_err(|err| error(ErrorCode::Internal, format!("{err}")))??;
        Ok(CommandResult::Applied)
    }

    /// The icon of `project_id`, one of the listed projects, read afresh ([`projects::icon`]).
    async fn project_icon(&self, project_id: &ProjectId) -> Result<CommandResult, ErrorInfo> {
        let (_, overrides) = self.projects()?;
        let project = self.listed_project(project_id)?;
        let icon = tokio::task::spawn_blocking(move || {
            projects::icon(&project, &overrides.config().entries, overrides.icons())
        })
        .await
        .map_err(|err| error(ErrorCode::Internal, format!("{err}")))?
        .ok_or_else(|| {
            error(
                ErrorCode::NotFound,
                format!("project {project_id} has no icon"),
            )
        })?;
        Ok(CommandResult::ProjectIcon {
            icon: icon.hash,
            media_type: icon.media_type.to_owned(),
            data: Bytes(icon.data),
        })
    }

    /// `project_id` as discovery last listed it.
    fn listed_project(&self, project_id: &ProjectId) -> Result<Project, ErrorInfo> {
        self.inner
            .journal
            .projects()
            .list
            .iter()
            .find(|project| project.project_id == *project_id)
            .cloned()
            .ok_or_else(|| {
                error(
                    ErrorCode::NotFound,
                    format!("project {project_id} has no clone on this host"),
                )
            })
    }

    fn projects(&self) -> Result<(HostId, Arc<Overrides>), ErrorInfo> {
        self.inner
            .projects
            .get()
            .cloned()
            .ok_or_else(|| error(ErrorCode::Unsupported, "projects are not managed here"))
    }

    /// Checkpoints every session's worktree at each turn's end from now on, into `config`;
    /// once per manager. Without it, no checkpoints are made.
    pub fn checkpoint_turns(&self, config: checkpoint::Config) -> anyhow::Result<()> {
        self.inner
            .checkpoints
            .set(config)
            .map_err(|_| anyhow::anyhow!("checkpoints are configured already"))
    }

    /// Hands `skills`' enabled skills to every session's CLI from its next start, and answers
    /// the skill library commands with it; once per manager. Without it, they are
    /// unsupported.
    pub fn deliver_skills(&self, skills: Arc<Skills>) -> anyhow::Result<()> {
        self.inner
            .skills
            .set(skills)
            .map_err(|_| anyhow::anyhow!("skills are delivered already"))?;
        self.skill_accounts();
        Ok(())
    }

    /// The skill library, once [`SessionManager::deliver_skills`] ran.
    pub fn skills(&self) -> Option<&Arc<Skills>> {
        self.inner.skills.get()
    }

    /// Hands the skills every account's config dir, where its CLI reads the user's skills.
    fn skill_accounts(&self) {
        let Some(skills) = self.inner.skills.get() else {
            return;
        };
        let env: BTreeMap<String, String> = std::env::vars().collect();
        let accounts = self
            .inner
            .accounts_lock()
            .iter()
            .filter_map(|(account_id, account)| {
                herder_adapters::transcript::config_dir(
                    &account.provider,
                    account.config_dir.as_deref(),
                    &env,
                )
                .map(|dir| (account_id.clone(), dir))
            })
            .collect();
        skills.set_accounts(accounts);
    }

    /// Sends the skills of every session not archived, as the daemon starts, before any of
    /// their CLIs does.
    pub async fn list_skills(&self) -> anyhow::Result<()> {
        let Some(skills) = self.inner.skills.get() else {
            return Ok(());
        };
        for session in self.inner.journal.sessions().await? {
            if session.status != herder_protocol::SessionStatus::Archived {
                skills
                    .session_started(
                        &session.session_id,
                        &session.provider,
                        &session.account_id,
                        Path::new(&session.worktree),
                    )
                    .await;
            }
        }
        Ok(())
    }

    /// Publishes the skill library afresh in the background, as when a client opens; it
    /// arrives as a `skills_status`.
    pub fn refresh_skills(&self) {
        if let Some(skills) = self.inner.skills.get() {
            let skills = Arc::clone(skills);
            tokio::spawn(async move { skills.refresh().await });
        }
    }

    /// The providers this manager runs sessions of.
    pub fn providers(&self) -> Vec<Provider> {
        self.inner.adapters.0.keys().cloned().collect()
    }

    pub(crate) fn hub_publications(&self) -> &crate::hub::artifacts::HostPublications {
        &self.inner.hub_publications
    }

    /// Overrides hub publication for this manager, once.
    pub fn publish_with(&self, publisher: Arc<dyn publish::Publisher>) -> anyhow::Result<()> {
        self.inner
            .publisher
            .set(publisher)
            .map_err(|_| anyhow::anyhow!("artifacts have a publisher already"))
    }

    /// Announces every child request that goes to the user instead of its primary session to
    /// `notifier` from now on ([`routing`]); once per manager. Without one, nothing is
    /// announced beyond the journal.
    pub fn notify_escalations(&self, notifier: Arc<dyn Notifier>) -> anyhow::Result<()> {
        self.inner
            .notifier
            .set(notifier)
            .map_err(|_| anyhow::anyhow!("escalations have a notifier already"))
    }

    /// Brings down Compose project `project`, if one of `session_id`'s tracked containers
    /// belongs to it.
    async fn compose_down(
        &self,
        session_id: &SessionId,
        project: &str,
    ) -> Result<CommandResult, ErrorInfo> {
        let docker = self
            .inner
            .docker
            .get()
            .ok_or_else(|| error(ErrorCode::Unsupported, "containers are not tracked here"))?;
        let tracked = docker
            .containers(session_id)
            .iter()
            .any(|container| container.compose_project.as_deref() == Some(project));
        if !tracked {
            return Err(error(
                ErrorCode::NotFound,
                format!("session {session_id} has no containers of compose project {project}"),
            ));
        }
        docker.compose_down(project).await.map_err(|err| {
            warn!(session_id = %session_id, project, "{err:#}");
            error(ErrorCode::Internal, format!("{err:#}"))
        })?;
        info!(session_id = %session_id, project, "brought the compose project down");
        Ok(CommandResult::Applied)
    }

    fn prs(&self) -> Result<&PrTracker, ErrorInfo> {
        self.inner.prs.get().map(|prs| &**prs).ok_or_else(|| {
            error(
                ErrorCode::Unsupported,
                "pull request tracking is not running",
            )
        })
    }

    /// Archives `session_id` for `by`: stops it and makes it read-only, leaving its worktree
    /// for [`Self::remove_archived_worktrees`]. Refuses while a turn or the setup command runs.
    /// Its children, and theirs, are archived first, deepest first; one that refuses stops the
    /// archive there, leaving `session_id` live.
    pub async fn archive(
        &self,
        by: UserId,
        session_id: SessionId,
    ) -> Result<CommandResult, ErrorInfo> {
        let mut descendants = Vec::new();
        let mut parents = vec![session_id.clone()];
        while let Some(parent) = parents.pop() {
            for child in self
                .inner
                .journal
                .children(parent)
                .await
                .map_err(internal)?
            {
                parents.push(child.session_id.clone());
                descendants.push(child);
            }
        }
        for child in descendants.into_iter().rev() {
            if child.status == SessionStatus::Archived {
                continue;
            }
            self.send(child.session_id.clone(), Some(by.clone()), Request::Archive)
                .await
                .map_err(|err| {
                    let name = child.title.as_deref().unwrap_or(child.session_id.as_str());
                    error(err.code, format!("child session {name}: {}", err.message))
                })?;
        }
        self.send(session_id, Some(by), Request::Archive).await
    }

    /// Removes the worktree of every session archived at least `after` ago whose worktree is
    /// still there, keeping its branches. A failure is logged; the next sweep tries again.
    pub async fn remove_archived_worktrees(&self, after: SignedDuration) -> anyhow::Result<()> {
        let journal = &self.inner.journal;
        let now = Timestamp::now();
        for session in journal.sessions().await? {
            // A session without a branch works in the user's own folder: nothing to remove.
            if session.status != SessionStatus::Archived
                || session.branch.is_none()
                || !Path::new(&session.worktree).exists()
            {
                continue;
            }
            let archived_at = journal
                .all(session.session_id.clone())
                .await?
                .into_iter()
                .rev()
                .find_map(|event| {
                    matches!(
                        event.body,
                        EventBody::SessionStatusChanged {
                            status: SessionStatus::Archived,
                            ..
                        }
                    )
                    .then_some(event.at)
                });
            if !archived_at.is_some_and(|at| now.duration_since(at) >= after) {
                continue;
            }
            let session_id = session.session_id;
            match self
                .send(session_id.clone(), None, Request::RemoveWorktree)
                .await
            {
                Ok(_) => info!(%session_id, "removed the archived session's worktree"),
                Err(err) => {
                    warn!(%session_id, "cannot remove the archived worktree: {}", err.message)
                }
            }
        }
        Ok(())
    }

    /// Runs [`Self::remove_archived_worktrees`] now and every [`SWEEP_INTERVAL`] until
    /// `shutdown`.
    pub async fn sweep_archived_worktrees(self, shutdown: CancellationToken) {
        let mut every = tokio::time::interval(SWEEP_INTERVAL);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = every.tick() => {}
            }
            if let Err(err) = self.remove_archived_worktrees(KEEP_ARCHIVED_WORKTREE).await {
                warn!("cannot sweep archived worktrees: {err:#}");
            }
        }
    }

    /// Sets the title of `session_id` as `by` chose it.
    pub async fn rename(
        &self,
        by: UserId,
        session_id: SessionId,
        title: &str,
    ) -> Result<CommandResult, ErrorInfo> {
        let title = clean_title(title).ok_or_else(|| {
            error(
                ErrorCode::BadRequest,
                format!("a title is one line of 1 to {MAX_TITLE_CHARS} characters"),
            )
        })?;
        let _titling = self.inner.titling.lock().await;
        let session = self.writable(&session_id).await?;
        if session.title.as_deref() != Some(title)
            || session.title_source != Some(TitleSource::User)
        {
            let body = EventBody::TitleChanged {
                title: title.to_owned(),
                source: TitleSource::User,
            };
            self.inner
                .journal
                .record(session_id, Some(by), body)
                .await
                .map_err(internal)?;
        }
        Ok(CommandResult::Applied)
    }

    /// Links the chat thread `thread` to `session_id`, as a bot does for a thread a message in
    /// its chat started.
    pub async fn link_thread(
        &self,
        session_id: &SessionId,
        thread: ThreadLink,
    ) -> Result<(), ErrorInfo> {
        self.writable(session_id).await?;
        self.inner
            .journal
            .record(session_id.clone(), None, EventBody::ThreadLinked { thread })
            .await
            .map_err(internal)?;
        Ok(())
    }

    /// The projects discovery last found.
    pub fn project_list(&self) -> Vec<Project> {
        self.inner.journal.projects().list.clone()
    }

    /// Starts generating the title of `session_id` again from its conversation, as `by`
    /// asked ([`titles`]).
    pub async fn retitle(
        &self,
        by: UserId,
        session_id: SessionId,
    ) -> Result<CommandResult, ErrorInfo> {
        let session = self.writable(&session_id).await?;
        titles::request(&self.inner, by, &session)
            .map_err(|why| error(ErrorCode::Unsupported, why))?;
        Ok(CommandResult::Applied)
    }

    /// The session, if it exists and may change: neither archived nor moved.
    async fn writable(&self, session_id: &SessionId) -> Result<Session, ErrorInfo> {
        let session = self
            .inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| not_found(session_id))?;
        if matches!(
            session.status,
            SessionStatus::Archived | SessionStatus::Moved
        ) {
            return Err(error(
                ErrorCode::Conflict,
                format!("session {session_id} is read-only"),
            ));
        }
        Ok(session)
    }

    /// Every branch `session_id` owns, its own first, in the order first checked out: the
    /// journaled ones, then any its worktree has checked out since the last turn ended.
    pub async fn branches(&self, session_id: &SessionId) -> Result<Vec<String>, ErrorInfo> {
        let journal = &self.inner.journal;
        let session = journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| not_found(session_id))?;
        let mut owned = journal
            .branches(session_id.clone())
            .await
            .map_err(internal)?;
        let checked_out =
            worktree::branches(Path::new(&session.worktree), session.branch.as_deref())
                .await
                .map_err(worktree_error)?;
        for branch in checked_out {
            if !owned.contains(&branch) {
                owned.push(branch);
            }
        }
        Ok(owned)
    }

    /// The worktree of `session_id`, for a terminal; refused once the session is read-only.
    pub async fn worktree(&self, session_id: &SessionId) -> Result<PathBuf, ErrorInfo> {
        let session = self
            .inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| not_found(session_id))?;
        if matches!(
            session.status,
            SessionStatus::Archived | SessionStatus::Moved
        ) {
            return Err(error(
                ErrorCode::Conflict,
                format!("session {session_id} is read-only and has no worktree"),
            ));
        }
        Ok(PathBuf::from(session.worktree))
    }

    /// Every session's worktree, archived ones included: what they started there outlives them.
    pub async fn worktrees(&self) -> anyhow::Result<Vec<(SessionId, PathBuf)>> {
        Ok(self
            .inner
            .journal
            .sessions()
            .await?
            .into_iter()
            .map(|session| (session.session_id, PathBuf::from(session.worktree)))
            .collect())
    }

    /// Every account sessions may run on, as clients see them.
    pub fn accounts(&self) -> Vec<Account> {
        self.inner.account_list(&self.inner.usage.all())
    }

    /// Runs every login of the hub's CLIProxyAPI as an account, as the hub sends them, until
    /// the manager's shutdown; once per manager, after [`Self::use_secrets`]. Each runs its CLI
    /// in a config dir of its own under `dir`, through a [`PinProxy`] that pins its requests to
    /// the login, with the host's client key [`KEY_SECRET`] from the hub. Its label, fallback
    /// mark, email and usage are the hub's; a login the hub no longer lists is no longer an
    /// account. A login whose account id an account of the config has keeps that one.
    pub async fn use_hub_logins(&self, dir: PathBuf) -> anyhow::Result<()> {
        let secrets = self
            .inner
            .secrets
            .get()
            .cloned()
            .context("hub logins need the hub's secrets")?;
        let upstream: pin::Upstream = {
            let secrets = Arc::clone(&secrets);
            Arc::new(move || secrets.proxy_target())
        };
        let proxy = PinProxy::start(upstream, self.inner.shutdown.clone()).await?;
        let mut logins = secrets.provider_logins();
        let manager = self.clone();
        let shutdown = self.inner.shutdown.clone();
        tokio::spawn(async move {
            loop {
                let listed = logins.borrow_and_update().clone();
                manager.set_hub_logins(&listed, &proxy, &dir);
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    changed = logins.changed() => if changed.is_err() { return },
                }
            }
        });
        Ok(())
    }

    /// Makes the accounts on the hub's logins `logins` ([`hub_login_account`]), and Hub for each
    /// of their providers ([`hub_proxy_account`]), run through `proxy`, with config dirs under
    /// `dir`.
    pub(crate) fn set_hub_logins(&self, logins: &[ProviderLogin], proxy: &PinProxy, dir: &Path) {
        let inner = &self.inner;
        let Ok(key) = KEY_SECRET.parse::<SecretRef>() else {
            return warn!("{KEY_SECRET} cannot name a secret");
        };
        let mut wanted: BTreeMap<AccountId, (AccountConfig, String, AccountUsage)> =
            BTreeMap::new();
        for login in logins {
            if login.pin.is_empty() || !matches!(login.provider, Provider::Claude | Provider::Codex)
            {
                continue;
            }
            let account_id = hub_login_account(&login.pin);
            let config_dir = dir.join(account_id.as_str());
            if let Err(err) = std::fs::create_dir_all(&config_dir) {
                warn!(%account_id, "cannot make the hub login's config dir: {err}");
                continue;
            }
            let account = AccountConfig {
                provider: login.provider.clone(),
                label: login
                    .label
                    .clone()
                    .or_else(|| login.email.clone())
                    .unwrap_or_else(|| login.name.clone()),
                config_dir: Some(config_dir),
                fallback: login.fallback,
                endpoint: Some(Endpoint {
                    url: proxy.url(&login.pin),
                    key: EndpointKey::Secret(key.clone()),
                }),
            };
            let usage = AccountUsage {
                email: login.email.clone(),
                windows: login.usage.clone(),
            };
            wanted.insert(account_id, (account, login.name.clone(), usage));
        }
        // Hub, for each provider with a login: the proxy itself, which picks the login.
        let mut providers: Vec<Provider> = Vec::new();
        for (account, ..) in wanted.values() {
            if !providers.contains(&account.provider) {
                providers.push(account.provider.clone());
            }
        }
        for provider in providers {
            let account_id = hub_proxy_account(&provider);
            let config_dir = dir.join(account_id.as_str());
            if let Err(err) = std::fs::create_dir_all(&config_dir) {
                warn!(%account_id, "cannot make Hub's config dir: {err}");
                continue;
            }
            let account = AccountConfig {
                provider,
                label: "Hub".to_owned(),
                config_dir: Some(config_dir),
                fallback: false,
                endpoint: Some(Endpoint {
                    url: proxy.unpinned_url(),
                    key: EndpointKey::Secret(key.clone()),
                }),
            };
            // No usage of its own: its logins' is the hub's.
            wanted.insert(
                account_id,
                (account, String::new(), AccountUsage::default()),
            );
        }
        let mut changed = false;
        // What the listing does to usage, done once the account locks are let go: listing the
        // accounts holds the usage lock while it takes them, so taking it under them deadlocks.
        let mut gone = Vec::new();
        let mut probed = Vec::new();
        {
            let mut accounts = inner
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let mut hub = inner
                .hub_logins
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            hub.retain(|account_id, _| {
                let keep = wanted.contains_key(account_id);
                if !keep {
                    accounts.remove(account_id);
                    gone.push(account_id.clone());
                    changed = true;
                }
                keep
            });
            for (account_id, (account, name, usage)) in wanted {
                if accounts.contains_key(&account_id) && !hub.contains_key(&account_id) {
                    warn!(%account_id, "an account of the config has this hub login's id; keeping it");
                    continue;
                }
                if accounts.get(&account_id) != Some(&account) {
                    accounts.insert(account_id.clone(), account);
                    changed = true;
                }
                hub.insert(account_id.clone(), name);
                probed.push((account_id, usage));
            }
        }
        for account_id in &gone {
            inner.usage.forget(account_id);
        }
        // The hub's usage is all there is of it: it replaces what was known.
        for (account_id, usage) in probed {
            inner.usage.forget(&account_id);
            inner.usage.probed(&account_id, usage);
        }
        // Usage moves on every listing, so the list goes out each time.
        inner.publish_accounts(&inner.usage.all());
        if changed {
            self.skill_accounts();
            self.refresh_skills();
        }
    }

    /// How the account `account_id` runs, if it is one.
    pub(crate) fn account(&self, account_id: &AccountId) -> Option<AccountConfig> {
        self.inner.account(account_id)
    }

    /// Serializes directory edits with new sessions. Existing sessions retain their login;
    /// directory changes are allowed only when every session on the machine is archived.
    pub(crate) async fn configure_account(
        &self,
        account_id: &AccountId,
        save: impl FnOnce(&AccountConfig, bool) -> Result<AccountConfig, ErrorInfo>,
    ) -> Result<(), ErrorInfo> {
        let inner = &self.inner;
        let _settings = inner.account_settings.lock().await;
        let previous = inner
            .account(account_id)
            .ok_or_else(|| error(ErrorCode::NotFound, "account does not exist"))?;
        if inner
            .hub_logins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(account_id)
        {
            return Err(error(
                ErrorCode::BadRequest,
                "this account is one of the hub's logins: rename it, or mark it fallback, on \
                 the hub's Logins page",
            ));
        }
        let may_change_directory = inner
            .journal
            .sessions()
            .await
            .map_err(internal)?
            .iter()
            .all(|session| session.status == herder_protocol::SessionStatus::Archived);
        let account = save(&previous, may_change_directory)?;
        if account.config_dir != previous.config_dir {
            inner.usage.forget(account_id);
        }
        inner
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account_id.clone(), account);
        inner.journal.sink().accounts_changed(&self.accounts());
        inner.refresh_usage.stale();
        self.skill_accounts();
        self.refresh_skills();
        Ok(())
    }

    /// Lets sessions run on a newly added account, announces the new account list and asks for
    /// its usage; `false`, changing nothing, when the id is taken.
    pub fn add_account(&self, account_id: AccountId, account: AccountConfig) -> bool {
        let inner = &self.inner;
        {
            let mut accounts = inner
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if accounts.contains_key(&account_id) {
                return false;
            }
            accounts.insert(account_id, account);
        }
        inner.journal.sink().accounts_changed(&self.accounts());
        inner.refresh_usage.stale();
        self.skill_accounts();
        self.refresh_skills();
        true
    }

    /// Drops `account_id` from the accounts sessions may run on, once `save` dropped it from the
    /// daemon config, and forgets its usage; then announces the new account list. Refused, calling no `save`, for an unknown account,
    /// one of the hub's logins, and while unarchived sessions run on it; those are named.
    /// Serialized with new and unarchived sessions, so none starts on it meanwhile.
    pub(crate) async fn remove_account(
        &self,
        account_id: &AccountId,
        save: impl FnOnce() -> Result<(), ErrorInfo>,
    ) -> Result<(), ErrorInfo> {
        let inner = &self.inner;
        let _settings = inner.account_settings.lock().await;
        if inner.account(account_id).is_none() {
            return Err(error(
                ErrorCode::BadRequest,
                format!("account {account_id} does not exist"),
            ));
        }
        if inner
            .hub_logins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(account_id)
        {
            return Err(error(
                ErrorCode::BadRequest,
                format!(
                    "account {account_id} is one of the hub's logins: remove the login on the \
                     hub's Logins page"
                ),
            ));
        }
        let using: Vec<String> = inner
            .journal
            .sessions()
            .await
            .map_err(internal)?
            .into_iter()
            .filter(|session| {
                session.account_id == *account_id
                    && session.status != herder_protocol::SessionStatus::Archived
            })
            .map(|session| match session.title {
                Some(title) => format!("{title:?} ({})", session.session_id),
                None => session.session_id.to_string(),
            })
            .collect();
        if !using.is_empty() {
            return Err(error(
                ErrorCode::Conflict,
                format!(
                    "{} unarchived session{} run{} on account {account_id}; archive {} first: {}",
                    using.len(),
                    if using.len() == 1 { "" } else { "s" },
                    if using.len() == 1 { "s" } else { "" },
                    if using.len() == 1 { "it" } else { "them" },
                    using.join(", "),
                ),
            ));
        }
        save()?;
        inner
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(account_id);
        inner.usage.forget(account_id);
        inner.journal.sink().accounts_changed(&self.accounts());
        inner.refresh_usage.stale();
        self.skill_accounts();
        self.refresh_skills();
        Ok(())
    }

    /// Removes every account of the host's own that its hub already provides
    /// ([`Account::provided_by_hub`]) from the config file and from the accounts sessions may
    /// run on, pointing projects that default to one at the hub login taking its place, and
    /// announces the new list. Config dirs stay on disk, unread. Sessions on them keep
    /// running; the next turn of each moves to another account ([`actor`]).
    async fn use_hub_accounts(&self) -> Result<CommandResult, ErrorInfo> {
        let inner = &self.inner;
        let _settings = inner.account_settings.lock().await;
        let replaced: BTreeMap<AccountId, AccountId> = self
            .accounts()
            .into_iter()
            .filter_map(|account| Some((account.account_id, account.provided_by_hub?)))
            .collect();
        if replaced.is_empty() {
            return Err(error(
                ErrorCode::BadRequest,
                "the hub provides none of this machine's accounts",
            ));
        }
        let (_, overrides) = self.projects()?;
        let saved = replaced.clone();
        tokio::task::spawn_blocking(move || overrides.use_hub_accounts(&saved))
            .await
            .map_err(|err| error(ErrorCode::Internal, format!("{err}")))?
            .map_err(|err| {
                error(
                    ErrorCode::Conflict,
                    format!("cannot use the hub's accounts: {err:#}"),
                )
            })?;
        {
            let mut accounts = inner
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            for account_id in replaced.keys() {
                accounts.remove(account_id);
            }
        }
        for account_id in replaced.keys() {
            inner.usage.forget(account_id);
        }
        info!(accounts = ?replaced.keys().collect::<Vec<_>>(), "accounts the hub provides removed");
        inner.journal.sink().accounts_changed(&self.accounts());
        inner.refresh_usage.stale();
        self.skill_accounts();
        self.refresh_skills();
        Ok(CommandResult::Applied)
    }

    /// Starts probing every account's usage ([`crate::usage`]) until the manager's shutdown.
    /// Call it once per manager.
    pub fn track_usage(&self, config: usage::Config) -> anyhow::Result<()> {
        let inner = &self.inner;
        std::fs::create_dir_all(&config.dir)
            .with_context(|| format!("creating {}", config.dir.display()))?;
        let weak = Arc::downgrade(inner);
        let accounts = weak.clone();
        tokio::spawn(usage::poll(
            config,
            move || {
                accounts
                    .upgrade()
                    .map(|inner| inner.accounts_lock().clone())
                    .unwrap_or_default()
            },
            Arc::clone(&inner.refresh_usage),
            move |account_id, usage| {
                if let Some(inner) = weak.upgrade() {
                    inner.probed_usage(account_id, usage);
                }
            },
            inner.shutdown.clone(),
        ));
        Ok(())
    }

    /// Asks for fresh usage of every account not read lately ([`usage::Config::fresh`]), as
    /// when a client opens; it arrives as an account list change.
    pub fn refresh_usage(&self) {
        self.inner.refresh_usage.stale();
    }

    /// `account_id` was logged in again ([`crate::login`]): it no longer needs logging in, so
    /// its sessions' held prompts start and failover may choose it again, and its usage is read
    /// at once, however lately it was read.
    pub fn logged_in_again(&self, account_id: &AccountId) {
        self.inner.worked(account_id);
        self.inner.refresh_usage.account(account_id);
    }

    /// Every session with its latest seq, ordered by session id.
    pub async fn sessions(&self) -> anyhow::Result<Vec<SessionHead>> {
        self.inner.journal.heads().await
    }

    /// Resolves each session's project from the clones in `projects`, and sends the session
    /// list again when that changes a session's project.
    pub async fn set_projects(&self, projects: &[Project]) {
        let journal = &self.inner.journal;
        if !journal.set_projects(projects) {
            return;
        }
        match journal.heads().await {
            Ok(heads) => journal.sink().sessions_changed(&heads),
            Err(err) => warn!("cannot list sessions after the projects changed: {err:#}"),
        }
    }

    /// The repository of every session, each once.
    pub async fn repos(&self) -> anyhow::Result<Vec<PathBuf>> {
        let sessions = self.inner.journal.sessions().await?;
        let repos: BTreeSet<PathBuf> = sessions.into_iter().map(|s| s.repo.into()).collect();
        Ok(repos.into_iter().collect())
    }

    /// Up to `limit` events of `session_id` after `after_seq`, oldest first; for subscriptions.
    pub async fn read_since(
        &self,
        session_id: &SessionId,
        after_seq: u64,
        limit: usize,
    ) -> anyhow::Result<Vec<Event>> {
        self.inner
            .journal
            .read_since(session_id.clone(), after_seq, limit)
            .await
    }

    /// The account a `create_session` runs on: `account_id`, which must be of `provider` when
    /// both are given; else the available account of `provider` with the most room left; else
    /// the default account of `project`; else the available account with the most room left of
    /// the first provider, in account order, that has one.
    fn pick_account(
        &self,
        account_id: Option<AccountId>,
        provider: Option<Provider>,
        project: Option<&Project>,
    ) -> Result<AccountId, ErrorInfo> {
        let inner = &self.inner;
        match (account_id, provider) {
            (Some(account_id), Some(provider)) => {
                let account = inner.account(&account_id).ok_or_else(|| {
                    error(
                        ErrorCode::NotFound,
                        format!("account {account_id} does not exist"),
                    )
                })?;
                if account.provider != provider {
                    return Err(error(
                        ErrorCode::BadRequest,
                        format!(
                            "account {account_id} runs {}, not {}",
                            account.provider.as_str(),
                            provider.as_str()
                        ),
                    ));
                }
                Ok(account_id)
            }
            (Some(account_id), None) => Ok(account_id),
            (None, Some(provider)) => {
                if let Some(account_id) = inner.available_account(&provider, None) {
                    return Ok(account_id);
                }
                let any = inner
                    .accounts_lock()
                    .values()
                    .any(|account| account.provider == provider);
                Err(if any {
                    error(
                        ErrorCode::Conflict,
                        format!(
                            "every {} account is at its limit; try again once one resets",
                            provider.as_str()
                        ),
                    )
                } else {
                    error(
                        ErrorCode::NotFound,
                        format!("there is no {} account here", provider.as_str()),
                    )
                })
            }
            (None, None) => {
                if let Some(account_id) =
                    project.and_then(|project| project.default_account.clone())
                {
                    return Ok(account_id);
                }
                let providers: Vec<Provider> = inner
                    .accounts_lock()
                    .values()
                    .map(|account| account.provider.clone())
                    .collect();
                providers
                    .iter()
                    .find_map(|provider| inner.available_account(provider, None))
                    .ok_or_else(|| {
                        error(
                            ErrorCode::Conflict,
                            "no account is available; try again once one resets",
                        )
                    })
            }
        }
    }

    /// The repository a `create_session` names, by path or by project, and its project.
    fn resolve_repo(
        &self,
        repo: Option<String>,
        project_id: Option<ProjectId>,
    ) -> Result<(String, Option<Project>), ErrorInfo> {
        let projects = self.inner.journal.projects();
        match (repo, project_id) {
            (Some(repo), None) => {
                let project = projects.of_repo(&repo).cloned();
                Ok((repo, project))
            }
            (None, Some(project_id)) => {
                let project = projects
                    .list
                    .iter()
                    .find(|project| project.project_id == project_id)
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NotFound,
                            format!("project {project_id} has no clone on this host"),
                        )
                    })?;
                let repo = project.paths.first().cloned().ok_or_else(|| {
                    error(
                        ErrorCode::NotFound,
                        format!("project {project_id} has no clone on this host"),
                    )
                })?;
                Ok((repo, Some(project.clone())))
            }
            _ => Err(error(
                ErrorCode::BadRequest,
                "name the repository by exactly one of `repo` and `project_id`",
            )),
        }
    }

    /// Up to `limit` events of `session_id` after `after_seq`, exactly as stored; for
    /// replicating to the hub.
    pub async fn read_records_since(
        &self,
        session_id: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> anyhow::Result<Vec<JournalRecord>> {
        self.inner
            .journal
            .records_since(session_id.clone(), after_seq, limit)
            .await
    }

    /// Every session as the hub's fleet index lists it, ordered by session id.
    pub async fn summaries(&self, host: &HostId) -> anyhow::Result<Vec<SessionSummary>> {
        self.inner.journal.summaries(host).await
    }

    /// Creates a session with its worktree; returns its id and branch, `None` for a session that
    /// works in its folder itself.
    async fn create_session(
        &self,
        by: Option<UserId>,
        request: CreateRequest,
    ) -> Result<(SessionId, Option<String>), ErrorInfo> {
        let inner = &self.inner;
        let _settings = inner.account_settings.lock().await;
        let account = inner.account(&request.account_id).ok_or_else(|| {
            error(
                ErrorCode::NotFound,
                format!("account {} does not exist", request.account_id),
            )
        })?;
        if inner.adapters.get(&account.provider).is_none() {
            return Err(error(
                ErrorCode::Unsupported,
                format!("no adapter runs {} sessions", account.provider.as_str()),
            ));
        }
        let session_id = match &request.remote {
            Some(remote) => remote.session_id.clone(),
            None => SessionId::new(ulid::Ulid::generate().to_string()),
        };
        let (repo, worktree) = if request.chat {
            let folder = inner.chats.join(worktree::slug(&session_id));
            tokio::fs::create_dir_all(&folder).await.map_err(|err| {
                error(
                    ErrorCode::Internal,
                    format!("cannot create {}: {err}", folder.display()),
                )
            })?;
            let worktree = Worktree {
                path: folder.clone(),
                branch: None,
            };
            (folder, worktree)
        } else {
            let (repo, slug) = (Path::new(&request.repo), worktree::slug(&session_id));
            let worktree = match &request.remote {
                Some(remote) => {
                    inner
                        .worktrees
                        .restore(repo, &slug, Some(&remote.checkpoint))
                        .await
                }
                None => inner.worktrees.create(repo, &slug, request.branch).await,
            }
            .map_err(worktree_error)?;
            (PathBuf::from(&request.repo), worktree)
        };
        let account_id = request.account_id.clone();
        let body = EventBody::SessionCreated {
            repo: repo.to_string_lossy().into_owned(),
            worktree: worktree.path.to_string_lossy().into_owned(),
            branch: worktree.branch.clone(),
            provider: account.provider.clone(),
            account_id: request.account_id,
            // Empty until the adapter reports the provider's default.
            model: request.model.unwrap_or_default(),
            permission_mode: request.permission_mode,
            parent: request.parent,
            parent_host: request.remote.map(|remote| remote.parent_host),
            task: request.task,
            failover_pin: request.failover_pin,
            chat: request.chat,
            origin: request.origin,
            personal_agent: request.personal_agent,
            schedule_run: request.schedule_run,
        };
        inner
            .journal
            .record(session_id.clone(), by, body)
            .await
            .map_err(internal)?;
        if let Some(prs) = inner.prs.get()
            && worktree.branch.is_some()
        {
            prs.install(&session_id, &worktree.path).await;
        }
        // So `$` lists them before the first prompt starts the CLI.
        if let Some(skills) = inner.skills.get() {
            skills
                .session_started(&session_id, &account.provider, &account_id, &worktree.path)
                .await;
        }
        // Before the reply, so the session's first prompt queues behind the setup. A session
        // in the folder itself has no new worktree to set up.
        if worktree.branch.is_some()
            && let Some((command, timeout)) = inner.setup_command(&repo).await
        {
            self.send(
                session_id.clone(),
                None,
                Request::SetUp { command, timeout },
            )
            .await?;
        }
        Ok((session_id, worktree.branch))
    }

    /// Sends `session_id` a prompt from its primary's agent; returns whether it waits behind a
    /// running turn.
    async fn prompt(&self, session_id: &SessionId, text: String) -> Result<bool, ErrorInfo> {
        let child = self
            .inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| error(ErrorCode::NotFound, "session does not exist"))?;
        let caller = child
            .parent
            .ok_or_else(|| error(ErrorCode::Forbidden, "not a child session"))?;
        let message = self
            .agent_message(&caller, ulid::Ulid::generate().to_string())
            .await?;
        Ok(self
            .deliver_agent_message(session_id, text, message)
            .await?
            .queued)
    }

    /// Sends the session the follow-up prompt `text` if it is idle; whether it was sent.
    async fn follow_up(&self, session_id: SessionId, text: String, follow_up: FollowUp) -> bool {
        self.send(session_id, None, Request::FollowUp { text, follow_up })
            .await
            .is_ok()
    }

    async fn deliver_agent_message(
        &self,
        session_id: &SessionId,
        text: String,
        message: herder_protocol::AgentMessage,
    ) -> Result<herder_tasktools::SendSessionOutput, ErrorInfo> {
        let (done, response) = oneshot::channel();
        self.send(
            session_id.clone(),
            None,
            Request::SendAgentMessage {
                text,
                message,
                done,
            },
        )
        .await?;
        response
            .await
            .map_err(|_| error(ErrorCode::Internal, "the session stopped"))
    }

    async fn send(
        &self,
        session_id: SessionId,
        by: Option<UserId>,
        request: Request,
    ) -> Result<CommandResult, ErrorInfo> {
        let (reply, answer) = oneshot::channel();
        let command = SessionCommand {
            by,
            // The span of the command this request carries out, if the daemon shares them.
            trace: herder_telemetry::traceparent(),
            request,
            reply,
        };
        self.actor(&session_id)
            .await?
            .send(command)
            .map_err(|_| error(ErrorCode::Internal, "the daemon is shutting down"))?;
        answer
            .await
            .map_err(|_| error(ErrorCode::Internal, "the session stopped"))?
    }

    /// The running actor of `session_id`, started on first use.
    async fn actor(
        &self,
        session_id: &SessionId,
    ) -> Result<mpsc::UnboundedSender<SessionCommand>, ErrorInfo> {
        let inner = &self.inner;
        let mut actors = inner.actors.lock().await;
        if let Some(actor) = actors.get(session_id).filter(|actor| !actor.is_closed()) {
            return Ok(actor.clone());
        }
        let session = inner
            .journal
            .session(session_id.clone())
            .await
            .map_err(internal)?
            .ok_or_else(|| not_found(session_id))?;
        let (commands, queue) = mpsc::unbounded_channel();
        let actor = Actor::new(session, self.inner.clone());
        tokio::spawn(actor.run(queue, inner.shutdown.clone()));
        actors.insert(session_id.clone(), commands.clone());
        Ok(commands)
    }
}

/// A `create_session` command, or a `spawn`.
struct CreateRequest {
    /// The repository; ignored for a chat, which gets a folder of its own.
    repo: String,
    branch: Option<String>,
    account_id: AccountId,
    model: Option<String>,
    permission_mode: herder_protocol::PermissionMode,
    /// The primary session, for a child.
    parent: Option<SessionId>,
    /// The child's task label.
    task: Option<String>,
    /// The session's own failover pin.
    failover_pin: Option<bool>,
    /// Whether the session is a chat.
    chat: bool,
    /// The bot that started the session.
    origin: Option<SessionOrigin>,
    /// For a child whose primary is on another machine: what the hub's spawn named.
    remote: Option<RemoteSpawn>,
    /// The person whose personal agent the session is.
    personal_agent: Option<herder_protocol::PersonId>,
    /// The scheduled run whose session this is.
    schedule_run: Option<herder_protocol::RunRef>,
}

/// What a child whose primary is on another machine is created with
/// ([`remote_children`]).
struct RemoteSpawn {
    /// The child's id, which the primary's host chose.
    session_id: SessionId,
    /// The primary's host.
    parent_host: HostId,
    /// The checkpoint commit of the primary's worktree the child's worktree starts from,
    /// fetched already.
    checkpoint: String,
}

/// Whether `command` only reads: it changes nothing, so its answer, which may be large or
/// carry a secret's value, is never remembered and a resend is answered afresh.
pub fn changes_nothing(command: &CommandBody) -> bool {
    matches!(
        command,
        CommandBody::GetAttachment { .. }
            | CommandBody::GetLatestEvents { .. }
            | CommandBody::ShowSessions { .. }
            | CommandBody::ListDirectory { .. }
            | CommandBody::GetProjectIcon { .. }
            | CommandBody::GetHubLink
            | CommandBody::GetUsageSummary { .. }
            | CommandBody::GetHubUsage { .. }
            | CommandBody::ListBots
            | CommandBody::GetBotStatus
            | CommandBody::GetBotMemory { .. }
            | CommandBody::ListPeople
            | CommandBody::GetSecretToStore { .. }
    )
}

/// The refusal of hub work's settings on a daemon that takes no work from a hub.
fn no_hub_work() -> ErrorInfo {
    error(
        ErrorCode::Unsupported,
        "this daemon takes no work from a hub",
    )
}

fn error(code: ErrorCode, message: impl Into<String>) -> ErrorInfo {
    ErrorInfo {
        code,
        message: message.into(),
    }
}

fn internal(err: anyhow::Error) -> ErrorInfo {
    warn!("session command failed: {err:#}");
    error(ErrorCode::Internal, format!("{err:#}"))
}

fn not_found(session_id: &SessionId) -> ErrorInfo {
    error(
        ErrorCode::NotFound,
        format!("session {session_id} does not exist"),
    )
}

fn worktree_error(err: worktree::Error) -> ErrorInfo {
    let code = match err {
        worktree::Error::BadRequest(_) => ErrorCode::BadRequest,
        worktree::Error::Conflict(_) => ErrorCode::Conflict,
        worktree::Error::Git(_) => {
            warn!("git failed: {err}");
            ErrorCode::Internal
        }
    };
    error(code, err.to_string())
}
