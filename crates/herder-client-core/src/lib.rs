//! Shared client core for the TUI and the native apps: paired machines, one connection
//! supervisor per machine, a cache of what each daemon sent, and command dispatch.
//!
//! [`Client`] is the whole surface. It is shaped for foreign-language bindings (UniFFI, for
//! the Swift and Kotlin apps): every method takes and returns owned plain data (strings,
//! protocol types, the records and enums below), and streams are objects with an async
//! `next`, never a Rust `Stream`, generic or lifetime. [`auth`] is Rust-only plumbing for
//! whatever else connects to a daemon as a device.
//!
//! The surface is versioned by [`CLIENT_API_VERSION`] and frozen: `API.md` beside this crate
//! is the reviewed reference, and a test compares the surface with `public-api.txt`.
//!
//! # Machines
//!
//! A machine is a daemon this device signed in to, keyed by the daemon's [`HostId`]. The
//! profile, `<config_dir>/machines.json`, holds each machine's addresses, the pinned SHA-256
//! of its certificate, and the device key this device presents to it (one key per machine).
//! [`Client::sign_in`] and [`Client::log_in`] add a machine, [`Client::rename`]
//! changes the name it is shown by on this device, [`Client::set_addresses`] the addresses it
//! is reached at, [`Client::set_address_headers`] what a proxy in front of one of them wants,
//! [`Client::reconnect`] connects again now, and [`Client::forget`] removes it.
//!
//! Clients may share a config dir at once, as the Mac app and the TUI on one Mac do: each
//! change merges into the profile as the file holds it, under a lock, and each client re-reads
//! the file within a second of a change and starts, updates or stops machines to match.
//! The offline cache is shared too; whichever client saves last wins, as it is only a cache.
//!
//! [`Client::share`] makes the `herder://fleet` link of every machine and of the person, by
//! name and passkeys, which another device of theirs signs in to each with one of those
//! passkeys: it carries no code and grants nothing by itself. The new device gets its own key on
//! each, revocable on its own.
//!
//! # Connections
//!
//! Each machine has one supervisor task, the only thing that connects or retries. It races
//! the machine's addresses in their order of preference, each with a 300 ms head start over the
//! next, and keeps the first that answers. Pairing saves the link's addresses private network
//! ones first and Tailscale ones last; after that the user's order holds. The address that
//! answered last goes first in the next race, so a dead address listed before it costs later
//! connections nothing, until the user orders the addresses or asks to reconnect. A
//! connection that works is kept: only new addresses move it, to one that comes before its
//! own, once that answers. After a failure or a lost connection it waits a capped,
//! jittered exponential backoff (250 ms doubling to 30 s) and tries again, forever. One
//! connection of a race says hello, and connections that keep ending within 30 s of being
//! made are made less and less often, as failed attempts are.
//! [`Machine::connection`] says where it stands, and [`Client::synced`] waits until a
//! connection is up and the daemon has sent its lists and the replay of every subscription.
//!
//! A connection is pinged as soon as it is up and every 10 s after; [`Machine::quality`]
//! holds the round trips of the last 20 pongs, how many pongs did not come back before the
//! next ping, when the connection was established and how often it was re-established. A
//! connection whose daemon shows no sign of life for 5 s after a ping counts as lost. Any
//! byte the daemon sends or takes is such a sign, not only the pong: a connection busy with
//! a long replay or a large upload is not mistaken for a dead one, and what it sends never
//! keeps it from reading. A command and a subscription probe the connection they are sent
//! on, so a dead one is found 5 s after the user asks something of it.
//!
//! # Gateway
//!
//! On a device that runs a herder daemon of the user's (a Mac with herder's background
//! service, a Linux box with `herder service install`), that daemon owns every outside
//! connection, and the client opens none of its own to another machine: each socket a race
//! would open, to any address and through any route, the client asks the daemon for instead,
//! over loopback, and the daemon opens it by its own routes, the WireGuard configs imported in
//! the profile and herder's WireGuard on the hub among them. The client's TLS to the machine
//! runs inside, end to end, so the daemon carries ciphertext only. The races, the route kinds
//! and [`Machine::address`] are as before. The client finds the daemon by the note it writes in
//! the profile they share, `gateway.json`: which machine it is, its port at loopback, its
//! certificate and a key for the clients sharing the profile, read again before every
//! connection; the client needs no sign-in to it. While it does not answer, the client
//! connects directly, as where none runs (an iPhone, a Mac with only the app), and
//! [`Client::gateway`] says so.
//!
//! # Flaky networks
//!
//! A lost connection is ridden out. For 5 s the machine still reads `Connected`, with its
//! address, quality and live values as they were, while the supervisor reconnects; a
//! connection made within that time takes over unseen, counted in
//! [`ConnectionQuality::reconnects`]. Only a machine still without a connection after 5 s
//! reads `Disconnected` or `Connecting`. A [`Client::reconnect`] that fails shows at once.
//! The lists are never emptied by a drop, a subscription's updates only extend its events,
//! and the items streaming stay as they were until the daemon's snapshots replace them.
//!
//! # App lifecycle
//!
//! An app calls [`Client::suspend`] when it goes to the background and [`Client::wake`] when
//! it returns. Suspended, the client saves its offline cache and stops retrying lost
//! connections; connections that are up stay up for as long as the OS lets the process run.
//! Waking reconnects every disconnected machine at once and checks every connected one: a
//! connection silent for longer than 15 s, as after a long suspension in which the OS may
//! have killed the socket without either end noticing, is replaced right away; any other is
//! pinged and replaced if the daemon shows no sign of life for 5 s. Subscriptions resume
//! from the last seq held, so a suspension of any length shows no gap.
//!
//! An app also calls [`Client::wake`] when the device's network changes. A machine that is
//! connecting then races its addresses again, beside the attempt under way: that one may be
//! stuck on the network there was before, and is not waited for.
//!
//! # Resources
//!
//! [`Machine::resources`] and [`Machine::session_usage`] hold the latest figures the daemon
//! pushed, at most every two seconds each, and a hub's [`Machine::hub`] its latest status;
//! they are live only while connected, so they are cleared when the machine no longer reads
//! `Connected`. So are [`Machine::skills`] and [`Machine::session_skills`], the skill library
//! and each session's skills as the daemon last sent them, [`Machine::update`] and
//! [`Machine::approvals`]. A connection that took over from a lost one unseen shows the
//! values of the one before until the daemon has sent all of its own, which then replace
//! them: none blinks empty, and none stays stale.
//!
//! # Skills
//!
//! The client keeps every machine where this device's user is owner on one skill library: the
//! repository last set with `set_skills_repo` through [`Client::send`], else the one the first
//! such machine reports. When a connection comes up and the daemon's [`Machine::skills`] names
//! another repository, or none, as on a machine paired since, the client sends it
//! `set_skills_repo` once on that connection. A repository set from another device on a
//! connected machine becomes the library. After one machine accepts a write (`put_skill`,
//! `delete_skill`, `import_skill`), every other one is sent `pull_skills`, at once if connected,
//! else once it connects again. Each machine's [`Machine::skills`] says where it stands:
//! `head`, `last_pull` and `pull_error`. The library is kept in memory only: a new [`Client`]
//! learns it from its machines, which report it without credentials.
//!
//! # Sessions
//!
//! The client caches, per session, every durable event it received and the items streaming
//! now (built from snapshots and deltas). While a session has subscribers the daemon streams
//! it; each new connection resumes it from the last seq held, and events are deduplicated by
//! seq, so a reconnect never shows a gap or a duplicate.
//!
//! A reconnect resumes every subscription, and the daemon replays them one after the other;
//! a session's live events wait for its replay. An app says which sessions it shows with
//! [`Client::show_sessions`] whenever that changes: their replays go first, on the connection
//! up then and on each new one, so a prompt sent in the open session shows there a round
//! trip later, however much the other sessions have to catch up.
//!
//! # Offline cache
//!
//! What each machine last said is saved in `<config_dir>/cache/`, private to the user: the
//! role, the session, fleet host, project and account lists, and every event of the 20 listed
//! sessions with the newest events. [`Client::open`] does not wait for it: each machine's
//! supervisor reads its cache off the async runtime, then shows it in [`Client::machines`],
//! offline too, with a [`Client::changes`] notification, before it first connects; until then
//! the machine is `Connecting`. A subscription's first update waits for the cache and carries
//! every cached event; the subscription resumes after them. Live data always wins: the cache
//! is read only when a machine's supervisor starts, the daemon's lists replace the cached
//! ones, and its events extend the cached ones by seq. The cache is saved every 30 s while
//! something changed, when a connection ends, and on [`Client::suspend`]. Streaming items,
//! terminals and resource figures are live only and never cached.
//!
//! # Commands
//!
//! [`Client::send`] mints the command id. A command waits for a connection; if the connection
//! drops before the daemon answers, it is resent with the same id on the next one, and the
//! daemon applies an id once. The daemon remembers ids in memory only, so a command whose
//! answer was lost to a daemon restart can apply twice.
//!
//! # Terminals
//!
//! [`Client::open_terminal`] and [`Client::attach_terminal`] return a [`TerminalStream`]: the
//! terminal's output, starting with the daemon's scrollback, then its exit. The daemon attaches
//! terminals per connection, so each new connection re-attaches every stream and replays the
//! scrollback after a [`TerminalEvent::Reattached`]. Input and resizes are best effort: sent
//! once if connected, dropped otherwise, except that the latest size is re-sent on re-attach.
//! Dropping the stream detaches. Terminals are owner-only; for a member both calls fail with
//! [`Error::Rejected`] carrying `forbidden`.
//!
//! # Passkeys
//!
//! On a machine where this device acts as a person, opening or attaching a terminal and every
//! change to secrets need a fresh passkey assertion. A client opened with an
//! [`Authenticator`] ([`Client::open_with_passkey`]), as the apps are with Face ID, sends such
//! a command without one first: the daemon runs it when it needs none, such as a re-attach of
//! a terminal this device had, and otherwise refuses it with `assertion_required`, and the
//! client asks for a challenge, has the authenticator sign it and sends the command again.
//! Its machines list what the person's devices without a passkey ask to approve
//! ([`Machine::approvals`]; [`Client::approve_action`], [`Client::refuse_action`]). A client
//! without one, such as the TUI, has the daemon ask those devices instead: the command is
//! answered once one of them approves it, or refused once refused or expired.
//!
//! Every passkey challenge the client hands out, a `passkey_challenge` answer from
//! [`Client::send`] or [`PendingSignIn::challenge`], is bound already to the connection it came
//! on: to the machine's certificate this device pinned and to this device's key
//! ([`herder_protocol::bind_passkey_challenge`]). An app signs it as it is; the machine refuses
//! it from any other device, and a fake machine's challenge signs nobody in on a real one.
//!
//! # Browsers
//!
//! The crate builds for `wasm32-unknown-unknown`, where a browser is a device like any other
//! (`docs/specs/web-app.md`). Its tasks and timers run on the browser's event loop instead of
//! a tokio runtime. Its only way out is the browser's WebSocket, so it reaches a machine at a
//! `wss://` address, a tunnel's or one through which a hub is reached. The pinned mutual TLS,
//! the WebSocket and the hello run inside that WebSocket's binary frames, as through a tunnel
//! natively, and hub relay works on top. The profile, with each machine's device key, is kept
//! in the browser's IndexedDB, in the database `config_dir` names, for the page's origin;
//! signing in waits until it is loaded. What a browser cannot have is left out there: direct
//! TCP, the gateway, WireGuard, a front door's sign-in, which the browser does with the proxy's
//! own cookie, headers on a tunnel's upgrade, the offline cache and diagnostics.

#![warn(missing_docs)]

mod address;
pub mod auth;
mod cache;
mod catalog;
mod demo;
mod diagnostics;
mod discover;
mod fork;
mod front_door;
mod gateway;
mod link;
mod offline;
mod profile;
mod relay;
mod rt;
mod sign_in;
mod skills;
mod supervisor;
mod telemetry;
mod terminal;
mod tunnel;
#[cfg(target_arch = "wasm32")]
mod web;
pub mod wireguard;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use herder_protocol::{
    Account, AccountId, ApprovalRequest, Command, CommandBody, CommandId, CommandResult, ErrorCode,
    ErrorInfo, Event, FailoverSettings, FleetHost, HostId, HostResources, HubStatus, Item,
    PasskeyAssertion, PasskeyChallenge, PersonId, Project, Provider, PushRegistration, RelayGrant,
    Role, SessionHead, SessionId, SessionSkill, SessionUsage, SignInPass, SignInRefusal,
    SkillsStatus, Terminal, TerminalId, Timestamp, UpdateStage, UserId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, warn};

use auth::DeviceKey;
pub use catalog::{
    CatalogEntry, CatalogModel, ProviderHint, ProviderHintKind, catalog_entry, next_account_id,
    offered_models, provider_catalog, provider_hints,
};
pub use demo::{Demo, DemoAnswer, DemoMachine};
pub use diagnostics::{Diagnostics, set_diagnostics};
pub use gateway::GatewayState;
pub use link::{FleetLink, FleetMachine, FleetPerson, LoginUri, OwnUri};
use profile::SavedMachine;
use rt::time::Instant;
pub use sign_in::PendingSignIn;
use supervisor::{Subscription, Supervisor};
pub use terminal::{TerminalEvent, TerminalStream};
pub use wireguard::{WireGuardKind, WireGuardTunnel};

/// The version of this crate's public API, `API.md`. It goes up by one with every change
/// that can break a client: anything removed, renamed or changed in what is listed there.
/// Additions keep it.
pub const CLIENT_API_VERSION: u32 = 36;

/// An account to add with [`Client::add_account`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAccount {
    /// Id of the new account; unique on its machine.
    pub account_id: AccountId,
    /// Provider to log in to.
    pub provider: Provider,
    /// Display label; the id when absent.
    pub label: Option<String>,
    /// Config dir on the machine, absolute or starting with `~/`; the daemon picks one in the
    /// home directory when absent.
    pub config_dir: Option<String>,
}

/// Why a client call failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The link is not a valid `herder://` link of its kind.
    #[error("{message}")]
    InvalidLink {
        /// What is wrong with it.
        message: String,
    },
    /// No paired machine has this host id.
    #[error("no paired machine {host_id}")]
    UnknownMachine {
        /// The host id asked for.
        host_id: HostId,
    },
    /// The daemon refused the command; nothing changed.
    #[error("{}", .info.message)]
    Rejected {
        /// The daemon's error; `info.code` says why.
        info: ErrorInfo,
    },
    /// The machine refused a sign-in by passkey, for `refusal`: its error is `forbidden`.
    #[error("{message}")]
    SignInRefused {
        /// Why: another passkey it knows the person by, an unknown person, or no user
        /// verification.
        refusal: SignInRefusal,
        /// The machine's words for it.
        message: String,
    },
    /// No address of the machine answered; see [`Client::reconnect`].
    #[error("no address answered: {message}")]
    Unreachable {
        /// Why each address did not answer.
        message: String,
    },
    /// Something on this device failed: the profile file, a device key, or no async runtime.
    #[error("{message}")]
    Local {
        /// What failed.
        message: String,
    },
    /// The client or the machine's supervisor stopped.
    #[error("the client is closed")]
    Closed,
    /// The client shows a demo ([`Client::open_demo`]), which has no daemon: nothing is sent.
    #[error("this is a demo; nothing is sent")]
    Demo,
}

/// A paired machine and what its daemon last said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    /// The daemon's host id.
    pub host_id: HostId,
    /// The name it was given with [`Client::rename`], else the daemon's host name.
    pub name: String,
    /// Addresses in order of preference: connecting races them, each with a head start over
    /// the next, the one that answered last first. Each is `host:port`, the `wss://` URL of
    /// a tunnel to the machine, or `hub://<host id>`, the route through that hub, one of
    /// this client's machines, which the client adds, last, once the hub says it relays to
    /// the machine (`FleetHost::relay`). Set with [`Client::set_addresses`].
    pub addresses: Vec<String>,
    /// The address the current connection uses; `None` while not connected. While it is a
    /// `hub://` one, the client moves back to an address before it once one answers.
    pub address: Option<String>,
    /// SHA-256 of the pinned daemon certificate, lowercase hex.
    pub fingerprint: String,
    /// Where the connection stands.
    pub connection: ConnectionState,
    /// How the connection performs.
    pub quality: ConnectionQuality,
    /// This device's user's role, from the latest hello; `None` until the first connection.
    pub role: Option<Role>,
    /// The user this device is authenticated as there, from the latest hello: a person's id
    /// once claimed, else the per-daemon user's, which `claim_users` takes in `also`; `None`
    /// until the first connection.
    pub user_id: Option<UserId>,
    /// The person this device acts for there, from the latest hello; `None` until the first
    /// connection.
    pub person_id: Option<PersonId>,
    /// The daemon's herder version, from the latest hello; `None` until the first connection,
    /// and from daemons too old to update from a client (before `UpdateDaemon`).
    pub herder_version: Option<String>,
    /// The daemon's sessions, as last listed. A hub's are every host's, each naming its
    /// host in `host_id`, and all read-only.
    pub sessions: Vec<SessionHead>,
    /// The hosts a hub lists sessions of, with their liveness, as last listed; empty for a
    /// daemon, whose sessions all run on its own host. A machine with hosts is a hub.
    pub hosts: Vec<FleetHost>,
    /// The projects with a clone on the daemon's host, as last listed; merge them across
    /// machines by `project_id`.
    pub projects: Vec<Project>,
    /// The daemon's accounts, as last listed.
    pub accounts: Vec<Account>,
    /// How the daemon's sessions fail over, as sent with the accounts.
    pub failover: FailoverSettings,
    /// Each runnable provider's CLI on the machine, as last listed.
    pub providers: Vec<herder_protocol::ProviderStatus>,
    /// What the machine lacks to get a project's code, as last listed with its providers.
    #[serde(default)]
    pub needs: Vec<herder_protocol::HostNeed>,
    /// Open terminals, as last listed; owners only, so empty for members.
    pub terminals: Vec<Terminal>,
    /// The host's load and turn admission, as last sent; `None` while not connected.
    pub resources: Option<HostResources>,
    /// What each session with processes or containers uses, as last sent; empty while not
    /// connected.
    pub session_usage: HashMap<SessionId, SessionUsage>,
    /// What a hub holds and how far each host's replication got, as last sent; `None` for a
    /// daemon, and while not connected.
    pub hub: Option<HubStatus>,
    /// The skill library as the daemon has it, as last sent; `None` until it sends it, and
    /// while not connected.
    pub skills: Option<SkillsStatus>,
    /// The skills each live session's agent may use, as last sent; empty while not connected.
    pub session_skills: HashMap<SessionId, Vec<SessionSkill>>,
    /// Where an owner's `update_daemon` stands, as last sent; `None` until one starts, and
    /// while not connected, so after the restart it ends with.
    pub update: Option<UpdateStage>,
    /// What this person's devices without a passkey, such as a terminal signed in with
    /// `herder login`, ask to do on the machine, oldest first: approve one with
    /// [`Client::approve_action`], or refuse it. Empty while not connected, and for a client
    /// opened without an [`Authenticator`], which the daemon sends none.
    pub approvals: Vec<ApprovalRequest>,
    /// On a hub, everyone's sessions asked for on the best machine with `place_session`
    /// that wait or were placed in the last ten minutes, oldest first, as last sent; empty
    /// for a daemon, and while not connected.
    #[serde(default)]
    pub placements: Vec<herder_protocol::Placement>,
    /// For each tunnel address that sends headers on its upgrade, their names, lowercase:
    /// what a proxy in front of it wants, set with [`Client::set_address_headers`]. Their
    /// values stay in the profile.
    #[serde(default)]
    pub address_headers: HashMap<String, Vec<String>>,
    /// The one address of `addresses` dialled, when the user pinned one with
    /// [`Client::set_route`].
    #[serde(default)]
    pub pinned_address: Option<String>,
    /// The addresses of `addresses` the user disabled with [`Client::set_route`]: never
    /// dialled.
    #[serde(default)]
    pub disabled_addresses: Vec<String>,
    /// The tunnel addresses behind a login proxy that a person signs in to with a browser
    /// ([`Client::begin_front_door_sign_in`]): those signed in to, and those whose proxy
    /// turned the upgrade away to its login.
    #[serde(default)]
    pub front_doors: Vec<FrontDoor>,
}

/// A tunnel address behind a login proxy, such as Cloudflare Access with an identity
/// provider, that a person signs in to with a browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontDoor {
    /// The address, one of the machine's tunnel URLs.
    pub address: String,
    /// When the token of the latest sign-in expires; `None` before the first, or for a
    /// token that does not say.
    pub expires_at: Option<Timestamp>,
    /// Whether the person signs in now: the proxy turned the latest upgrade away to its
    /// login, or the token expired. An app offers "Sign in", or "Sign in again" once
    /// `expires_at` is known.
    pub sign_in: bool,
}

/// A browser sign-in to the login proxy in front of a tunnel address, under way: open
/// [`FrontDoorSignIn::url`] in a browser, and wait for [`FrontDoorSignIn::finish`].
pub struct FrontDoorSignIn {
    client: Client,
    host_id: HostId,
    address: String,
    url: String,
    /// Taken by the one [`FrontDoorSignIn::finish`].
    begun: tokio::sync::Mutex<Option<front_door::Begun>>,
}

impl FrontDoorSignIn {
    /// The page the person signs in on, to open in a browser: on Apple platforms an
    /// `ASWebAuthenticationSession`, closed once [`Self::finish`] returns.
    pub fn url(&self) -> String {
        self.url.clone()
    }

    /// Waits up to ten minutes for the person to sign in, then sends the token the proxy
    /// gave on the address's upgrade from the next connection on, and dials again. Fails
    /// with `Unreachable` when the sign-in service fails or nobody signs in in time. A
    /// sign-in finishes once: calling this again fails with `Closed`.
    pub async fn finish(&self) -> Result<(), Error> {
        let Some(begun) = self.begun.lock().await.take() else {
            return Err(Error::Closed);
        };
        let token = begun.token().await.map_err(|err| Error::Unreachable {
            message: format!("{}: {err:#}", self.address),
        })?;
        self.client.put_header(
            &self.host_id,
            &self.address,
            front_door::TOKEN_HEADER,
            token,
        )
    }
}

/// What carries a connection to one of a machine's addresses, best first: the order
/// addresses are sorted in (`docs/remote-access.md`, The routes).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RouteKind {
    /// The machine's own network: a private, link-local or `.local` address.
    HomeNetwork,
    /// The user's own VPN, through herder's WireGuard client: `wg://<tunnel>/<address>`.
    OwnVpn {
        /// The imported tunnel's id ([`WireGuardTunnel::id`]).
        tunnel: String,
    },
    /// A public address of the machine's own: a port forward or a TCP proxy.
    Direct,
    /// A VPN the operating system runs, such as Tailscale.
    SystemVpn,
    /// A hub through herder's own WireGuard on it: `wg://hub/<address>`, among the hub's
    /// addresses.
    HubWireGuard,
    /// A tunnel's `wss://` URL, such as a Cloudflare Tunnel's.
    Tunnel,
    /// Through a hub's relay: `hub://<hub host id>`.
    Hub {
        /// The hub.
        hub: HostId,
    },
    /// Through the Durable Object relay in the owner's Cloudflare account:
    /// `relay+wss://<worker host>`.
    CloudflareRelay,
}

/// What [`Client::set_route`] makes of one of a machine's addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RouteChoice {
    /// Raced with the others in its place: the default.
    Auto,
    /// The only address dialled.
    Pinned,
    /// Never dialled.
    Disabled,
}

/// What carries a connection to `address`, one of a machine's addresses, for an app to name
/// the route.
pub fn route_kind(address: String) -> RouteKind {
    address::kind(&address)
}

/// What [`Authenticator::assert`] returns.
pub type Assertion = Pin<Box<dyn Future<Output = Result<PasskeyAssertion, Error>> + Send>>;

/// Signs passkey challenges for the person this client acts as: the platform's passkey API,
/// asking the user for Face ID; see the crate docs, Passkeys.
pub trait Authenticator: Send + Sync {
    /// Signs `challenge`, which the machine `host_id` minted, asking the user. Fails, and the
    /// command with it, when the user cancels.
    fn assert(&self, host_id: HostId, challenge: PasskeyChallenge) -> Assertion;
}

/// Where a machine's connection stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    /// Trying to connect.
    Connecting,
    /// Connected; subscriptions are streaming.
    Connected,
    /// Not connected; retrying after a backoff or a [`Client::wake`].
    Disconnected {
        /// Why the last attempt failed or the connection ended.
        error: String,
    },
}

/// How a machine's connection performs: round trips of the pings the client sends as soon as
/// a connection is up and every 10 s after, and how stable the connection is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionQuality {
    /// When the current connection was established; `None` while not connected.
    pub connected_since: Option<Timestamp>,
    /// How many times a connection was established again after the first, since the client
    /// opened.
    pub reconnects: u32,
    /// Round trip of the latest pong, in milliseconds; `None` until one came back on the
    /// current connection.
    pub last_rtt_ms: Option<u32>,
    /// Mean round trip of the last 20 pongs on the current connection, in milliseconds.
    pub average_rtt_ms: Option<u32>,
    /// Shortest round trip of the last 20 pongs on the current connection, in milliseconds.
    pub min_rtt_ms: Option<u32>,
    /// Longest round trip of the last 20 pongs on the current connection, in milliseconds.
    pub max_rtt_ms: Option<u32>,
    /// Pings whose pong did not come back before the next ping was due, late or lost, since
    /// the client opened.
    pub missed_pongs: u32,
}

/// What changed in a session since the subscription's previous update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionUpdate {
    /// New durable events, in seq order, never one delivered before; the first update of a
    /// subscription carries every cached event.
    pub events: Vec<Event>,
    /// Every item streaming now, with its text so far, in the order they began. Replaces the
    /// previous update's list: an item leaves it when its `item_added` event or its turn's end
    /// arrives.
    pub streaming: Vec<Item>,
}

/// The client: paired machines and their connections. Cheap to clone; everything stops once
/// the last clone is dropped.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    config_dir: PathBuf,
    client: String,
    /// Signs passkey assertions; `None` for a client without a passkey, such as the TUI.
    authenticator: Option<Arc<dyn Authenticator>>,
    machines: Arc<Mutex<Vec<Arc<Supervisor>>>>,
    library: Arc<skills::Library>,
    /// The WireGuard tunnels up now.
    tunnels: Arc<wireguard::Tunnels>,
    changed: Arc<watch::Sender<u64>>,
    stop: CancellationToken,
    /// Whether this is a demo ([`Client::open_demo`]): no profile, nothing sent.
    demo: bool,
    /// When each machine was last asked for a token for its Cloudflare relay: on which of
    /// its connections, and when.
    relay_asked: Mutex<HashMap<HostId, (u32, Instant)>>,
    /// Where the app has hubs push this device's notifications ([`Client::set_push`]).
    push: Mutex<Option<PushRegistration>>,
    /// What each hub was last told of [`Inner::push`]: on which of its connections, and what.
    push_sent: Mutex<HashMap<HostId, (u32, Option<PushRegistration>)>>,
    /// On which of its connections each hub was last asked whether it runs herder's
    /// WireGuard ([`keep_hub_wireguard`]).
    wireguard_asked: Mutex<HashMap<HostId, u32>>,
    /// When each host a hub lists was last tried with this device's key for the hub.
    tried: discover::Tried,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Client {
    /// Opens the profile in `config_dir`, a directory path, and starts connecting to every
    /// saved machine. Returns without waiting for the offline cache; see the crate docs, Offline cache.
    ///
    /// `client` names this client in daemon logs, e.g. `herder-tui/0.1.0`. Call within a tokio
    /// runtime, which runs the supervisors. Other clients may share the config dir; see the
    /// crate docs, Machines.
    pub fn open(config_dir: String, client: String) -> Result<Self, Error> {
        Self::open_with(config_dir, client, None)
    }

    /// Opens the profile as [`Client::open`] does, for a client that signs passkey
    /// assertions with `authenticator`, as the apps do with Face ID. A command that needs a
    /// fresh assertion and that the daemon refuses with `assertion_required` is sent again
    /// with one; see the crate docs, Passkeys.
    pub fn open_with_passkey(
        config_dir: String,
        client: String,
        authenticator: Arc<dyn Authenticator>,
    ) -> Result<Self, Error> {
        Self::open_with(config_dir, client, Some(authenticator))
    }

    fn open_with(
        config_dir: String,
        client: String,
        authenticator: Option<Arc<dyn Authenticator>>,
    ) -> Result<Self, Error> {
        if !rt::available() {
            return Err(Error::Local {
                message: "the client needs a tokio runtime".to_owned(),
            });
        }
        let config_dir = PathBuf::from(config_dir);
        let saved = profile::load(&config_dir)?;
        let changed = Arc::new(watch::Sender::new(0));
        let stop = CancellationToken::new();
        // Each machine is given the list, to reach another through: a hub relays to it.
        let machines = Arc::new(Mutex::new(Vec::new()));
        let tunnels = Arc::new(wireguard::Tunnels::new(config_dir.clone()));
        let started = saved
            .into_iter()
            .map(|saved| {
                Supervisor::start(
                    saved,
                    config_dir.clone(),
                    client.clone(),
                    authenticator.is_some(),
                    Arc::clone(&changed),
                    stop.child_token(),
                    Arc::downgrade(&machines),
                    Arc::clone(&tunnels),
                )
            })
            .collect::<Result<_, _>>()?;
        *machines.lock().unwrap_or_else(PoisonError::into_inner) = started;
        tunnels.gateway.serve(Arc::clone(&changed));
        let library = Arc::default();
        crate::rt::spawn(skills::run(
            Arc::clone(&library),
            Arc::downgrade(&machines),
            changed.subscribe(),
            stop.child_token(),
        ));
        let inner = Arc::new(Inner {
            config_dir,
            client,
            authenticator,
            machines,
            library,
            tunnels,
            changed,
            stop,
            demo: false,
            relay_asked: Mutex::default(),
            push: Mutex::default(),
            push_sent: Mutex::default(),
            wireguard_asked: Mutex::default(),
            tried: discover::Tried::default(),
        });
        crate::rt::spawn(follow_profile(
            Arc::downgrade(&inner),
            inner.stop.child_token(),
        ));
        Ok(Self { inner })
    }

    /// Opens `demo`, a recorded fleet, with no profile and no connection, as the apps do for
    /// people without a daemon: its machines show as connected, with what was recorded, and
    /// its sessions stream their recorded events. A command gets the answer recorded for it;
    /// any other, and anything that would reach a daemon or change the profile, fails with
    /// [`Error::Demo`].
    pub fn open_demo(demo: Demo) -> Self {
        let changed = Arc::new(watch::Sender::new(0));
        let stop = CancellationToken::new();
        let machines = demo
            .machines
            .into_iter()
            .map(|machine| Supervisor::demo(machine, Arc::clone(&changed), stop.child_token()))
            .collect();
        Self {
            inner: Arc::new(Inner {
                config_dir: PathBuf::new(),
                client: String::new(),
                authenticator: None,
                machines: Arc::new(Mutex::new(machines)),
                library: Arc::default(),
                tunnels: Arc::new(wireguard::Tunnels::new(PathBuf::new())),
                changed,
                stop,
                demo: true,
                relay_asked: Mutex::default(),
                push: Mutex::default(),
                push_sent: Mutex::default(),
                wireguard_asked: Mutex::default(),
                tried: discover::Tried::default(),
            }),
        }
    }

    /// Every paired machine, in pairing order.
    pub fn machines(&self) -> Vec<Machine> {
        let mut machines: Vec<Machine> = self.lock().iter().map(|machine| machine.view()).collect();
        name_hubs(&mut machines);
        machines
    }

    /// Connects to the machine at `hosts` with certificate `fingerprint` under a new device
    /// key, to sign in as a person: the machine answers with what the person's passkey signs,
    /// restricted to the credential ids `passkeys` (its `allow_credentials`), as a
    /// [`FleetLink`]'s person names them; empty for any passkey. Finish with
    /// [`PendingSignIn::finish`]. Fails with `Unreachable` when no address answers, and
    /// `Rejected` when the machine refuses to let devices sign in.
    pub async fn sign_in(
        &self,
        hosts: Vec<String>,
        fingerprint: String,
        passkeys: Vec<String>,
    ) -> Result<PendingSignIn, Error> {
        self.sign_in_shared(FleetMachine::at(hosts, fingerprint), passkeys)
            .await
    }

    /// [`Client::sign_in`] to `machine` of a [`FleetLink`], also through the routes the link
    /// gives it: through a hub this device is signed in to by now (`hub://`), and that hub's
    /// relay, for a machine whose host id the link has, and through the hub's sign-in pass, for
    /// the hub. Sign in to the hub first, so the machines behind it are reached. Signed in to
    /// the hub through its pass, the device sets up routes of its own before the machine is
    /// saved: it enrolls its own WireGuard key where the pass had a WireGuard peer, and gets
    /// its own relay token where it had a token. The pass is never saved.
    pub async fn sign_in_shared(
        &self,
        machine: FleetMachine,
        passkeys: Vec<String>,
    ) -> Result<PendingSignIn, Error> {
        self.live()?;
        #[cfg(target_arch = "wasm32")]
        profile::ready(&self.inner.config_dir).await?;
        sign_in::start(self, machine, passkeys).await
    }

    /// Signs this device in to `machine` without a passkey, as `herder login` does, through
    /// the routes [`Client::sign_in_shared`] takes: the machine gives a code, passed to `shown`
    /// with when it expires, and once an app of a person approves it (`approve_login`) this
    /// device is that person's and the machine is saved. Signed in to a hub through its pass,
    /// the device sets up routes of its own as [`Client::sign_in_shared`] does; the pass is
    /// never saved. The code is bound to this connection ([`herder_protocol::login_code`]), so
    /// a fake machine that relays the login gets nothing from its approval. Fails with
    /// `Rejected` when the request expires or the machine refuses it.
    pub async fn log_in(
        &self,
        machine: FleetMachine,
        shown: impl FnOnce(&str, Timestamp) + Send,
    ) -> Result<Machine, Error> {
        self.live()?;
        #[cfg(target_arch = "wasm32")]
        profile::ready(&self.inner.config_dir).await?;
        sign_in::log_in(self, machine, shown).await
    }

    /// Starts signing in with a browser to the login proxy in front of `address`, one of the
    /// machine's tunnel URLs: Cloudflare Access with an identity provider, as
    /// `cloudflared access login` does. Open [`FrontDoorSignIn::url`] in a browser, then wait
    /// for [`FrontDoorSignIn::finish`]. Fails with `Local` for an address that is not one of
    /// the machine's tunnels, and `Unreachable` when its host does not answer or no Access
    /// application guards it.
    pub async fn begin_front_door_sign_in(
        &self,
        host_id: HostId,
        address: String,
    ) -> Result<FrontDoorSignIn, Error> {
        self.live()?;
        let local = |message| Error::Local { message };
        let address = address::normalize(&address).map_err(local)?;
        let machine = self.machine(&host_id)?;
        if !machine.saved().addresses.contains(&address) {
            return Err(local(format!("{address} is not one of its addresses")));
        }
        if !address::is_tunnel(&address) {
            return Err(local(format!(
                "{address} is not a tunnel's URL: only those have a front door"
            )));
        }
        let begun = front_door::begin(&address, front_door::TRANSFER)
            .await
            .map_err(|err| Error::Unreachable {
                message: format!("{address}: {err:#}"),
            })?;
        Ok(FrontDoorSignIn {
            client: self.clone(),
            host_id,
            address,
            url: begun.url.clone(),
            begun: tokio::sync::Mutex::new(Some(begun)),
        })
    }

    /// Sends `name: value` on the upgrade of `address`, one of the machine's tunnels, with
    /// its other headers, from the next connection on.
    fn put_header(
        &self,
        host_id: &HostId,
        address: &str,
        name: &str,
        value: String,
    ) -> Result<(), Error> {
        self.update(|all| {
            let machine = saved_mut(all, host_id)?;
            if !machine.addresses.iter().any(|a| a == address) {
                return Err(Error::Local {
                    message: format!("{address} is no longer one of its addresses"),
                });
            }
            machine
                .headers
                .entry(address.to_owned())
                .or_default()
                .insert(name.to_owned(), value);
            Ok(())
        })
    }

    /// Saves a freshly paired machine, replacing it if paired before, and starts its
    /// supervisor.
    pub(crate) fn add(&self, mut saved: SavedMachine) -> Result<Machine, (Vec<String>, String)> {
        let addresses = saved.addresses.clone();
        let host_id = saved.host_id.clone();
        self.update(|all| {
            match all.iter_mut().find(|m| m.host_id == saved.host_id) {
                // A machine paired again keeps the name it was given.
                Some(old) => {
                    saved.name.clone_from(&old.name);
                    *old = saved;
                }
                None => all.push(saved),
            }
            Ok(())
        })
        .and_then(|()| self.machine(&host_id))
        .map(|supervisor| supervisor.view())
        .map_err(|err| (addresses, err.to_string()))
    }

    /// The link that shares this device's machines with another device of the person's: the
    /// person's name and passkeys, and each machine's name, addresses and fingerprint, which
    /// that device signs in to with one of those passkeys ([`Client::sign_in_shared`]). It
    /// carries no code, so it grants nothing by itself. It leaves out loopback addresses, and so
    /// a machine with no other, as no other device reaches them, and this device's own WireGuard
    /// routes.
    ///
    /// Each machine is in it once, and the hub comes first, then the machines that answer
    /// now, then the rest, the one heard from longest ago last. While a connected hub lists its
    /// hosts, a machine it no longer lists that this device is not connected to is left out, as
    /// is an offline machine named as another: the old self of one removed or reinstalled
    /// ([`shared_order`]).
    ///
    /// With a hub connected, the link starts with the hub and carries the hub's sign-in pass
    /// (`get_sign_in_pass`), a short-lived way in through the routes the hub runs, so the other
    /// device signs in to the hub from anywhere; the machines the hub relays to keep their
    /// route through it (`hub://`), with their host ids. A hub that gives no pass leaves the
    /// link without one.
    ///
    /// The person is the one this device acts for on its first connected machine that has
    /// one, as `list_people` there and on every other connected machine of the same person
    /// lists them: the name from the first that answers, and every passkey any of them has.
    /// Fails with `Local` while no machine is left, in a demo, and while no connected machine
    /// knows this device as a person, and with the last machine's error when none answers.
    pub async fn share(&self) -> Result<FleetLink, Error> {
        // A demo's machines are nowhere another device could reach.
        if self.inner.demo {
            return Err(Error::Local {
                message: "a demo has no machines to share".to_owned(),
            });
        }
        let hub = self
            .machines()
            .into_iter()
            .find(|machine| {
                machine.hub.is_some() && machine.connection == ConnectionState::Connected
            })
            .map(|machine| machine.host_id);
        let pass = match &hub {
            Some(hub) => self.sign_in_pass(hub).await,
            None => None,
        };
        let views = self.machines();
        // What the connected hubs list: a host one forgot is gone from its list.
        let listed: Vec<&FleetHost> = views
            .iter()
            .filter(|view| view.connection == ConnectionState::Connected)
            .flat_map(|view| &view.hosts)
            .collect();
        let candidates: Vec<Shared> = self
            .lock()
            .iter()
            .filter_map(|machine| {
                let saved = machine.saved();
                let view = views.iter().find(|view| view.host_id == saved.host_id)?;
                let hosts: Vec<String> = saved
                    .addresses
                    .into_iter()
                    // A route through a WireGuard tunnel or a hub's relay is this client's own:
                    // the device that takes the link gets its own once it is signed in to the
                    // hub, through the hub's pass.
                    .filter(|host| {
                        !address::is_loopback(host)
                            && address::wireguard(host).is_none()
                            && address::relay(host).is_none()
                    })
                    .collect();
                let pass = pass
                    .clone()
                    .filter(|_| hub.as_ref() == Some(&saved.host_id));
                let routed = hosts.iter().any(|host| address::hub(host).is_some());
                let on_list = listed.iter().find(|host| host.host_id == saved.host_id);
                (!hosts.is_empty()).then(|| Shared {
                    hub: !view.hosts.is_empty() || view.hub.is_some(),
                    live: view.connection == ConnectionState::Connected
                        || on_list.is_some_and(|host| host.online),
                    connected: view.connection == ConnectionState::Connected,
                    listed: on_list.map(|host| host.last_seen),
                    machine: FleetMachine {
                        hosts,
                        fingerprint: saved.fingerprint,
                        name: Some(saved.name),
                        host_id: (routed || pass.is_some()).then_some(saved.host_id),
                        pass,
                    },
                })
            })
            .collect();
        let machines = shared_order(candidates, !listed.is_empty());
        if machines.is_empty() {
            return Err(Error::Local {
                message: "this device has no machine another device can reach".to_owned(),
            });
        }
        let person = self.person().await?;
        Ok(FleetLink { person, machines })
    }

    /// The sign-in pass of `hub`, for [`Client::share`]; `None` when it runs no route a pass
    /// is for, and when it gives none, as an older hub or a failure.
    async fn sign_in_pass(&self, hub: &HostId) -> Option<SignInPass> {
        let asked = crate::rt::time::timeout(
            SHARE_TIMEOUT,
            self.send(hub.clone(), CommandBody::GetSignInPass),
        )
        .await;
        match asked {
            Ok(Ok(CommandResult::SignInPass { pass }))
                if pass.wireguard.is_some() || pass.relay.is_some() =>
            {
                Some(pass)
            }
            Ok(Ok(_)) => None,
            Ok(Err(err)) => {
                warn!(%hub, "the link goes without the hub's sign-in pass: {err}");
                None
            }
            Err(_) => {
                warn!(%hub, "the link goes without the hub's sign-in pass: no answer in {SHARE_TIMEOUT:?}");
                None
            }
        }
    }

    /// The person this device acts for, for [`Client::share`].
    async fn person(&self) -> Result<FleetPerson, Error> {
        let connected: Vec<(HostId, PersonId)> = self
            .machines()
            .into_iter()
            .filter(|machine| machine.connection == ConnectionState::Connected)
            .filter_map(|machine| Some((machine.host_id, machine.person_id?)))
            .collect();
        let Some((_, me)) = connected.first().cloned() else {
            return Err(Error::Local {
                message: "no connected machine knows this device as a person".to_owned(),
            });
        };
        let mut person: Option<FleetPerson> = None;
        let mut failure = None;
        for (host_id, _) in connected.into_iter().filter(|(_, id)| *id == me) {
            let listed = crate::rt::time::timeout(
                SHARE_TIMEOUT,
                self.send(host_id, CommandBody::ListPeople),
            )
            .await
            .unwrap_or_else(|_| {
                Err(Error::Unreachable {
                    message: format!(
                        "the machine did not list its people within {SHARE_TIMEOUT:?}"
                    ),
                })
            });
            let info = match listed {
                Ok(CommandResult::People { people }) => {
                    people.into_iter().find(|info| info.person_id == me)
                }
                Ok(_) => None,
                Err(err) => {
                    failure = Some(err);
                    None
                }
            };
            let Some(info) = info else { continue };
            let person = person.get_or_insert_with(|| FleetPerson {
                name: info.name,
                passkeys: Vec::new(),
            });
            for key in info.passkeys {
                if !person.passkeys.contains(&key.credential_id) {
                    person.passkeys.push(key.credential_id);
                }
            }
        }
        match person {
            Some(person) if !person.passkeys.is_empty() => Ok(person),
            _ => Err(failure.unwrap_or_else(|| Error::Local {
                message: "no connected machine lists this device's person with a passkey"
                    .to_owned(),
            })),
        }
    }

    /// Shows a machine as `name` on this device from now on, and saves that.
    pub fn rename(&self, host_id: HostId, name: String) -> Result<(), Error> {
        self.machine(&host_id)?;
        self.update(|all| {
            saved_mut(all, &host_id)?.name = name;
            Ok(())
        })
    }

    /// Connects to a machine at `addresses`, in this order of preference, from now on, and
    /// saves that. Each is a host name or an IP address, with an optional port (7447 by
    /// default), or the `wss://` (or `https://`) URL of a tunnel to the daemon, such as a
    /// Cloudflare Tunnel's public hostname. A connection that is up stays up unless it uses an
    /// address no longer listed: the new order applies from the next connection on, which
    /// [`Client::reconnect`] makes now.
    pub fn set_addresses(&self, host_id: HostId, addresses: Vec<String>) -> Result<(), Error> {
        let mut normalized: Vec<String> = Vec::new();
        for text in &addresses {
            let address = address::normalize(text).map_err(|message| Error::Local { message })?;
            if !normalized.contains(&address) {
                normalized.push(address);
            }
        }
        if normalized.is_empty() {
            return Err(Error::Local {
                message: "a machine needs at least one address".to_owned(),
            });
        }
        self.machine(&host_id)?;
        self.update(|all| {
            let machine = saved_mut(all, &host_id)?;
            // An address dropped takes what it sent, and the user's choice about it, with it.
            machine
                .headers
                .retain(|address, _| normalized.contains(address));
            machine.routes.keep(&normalized);
            machine.addresses = normalized;
            Ok(())
        })
    }

    /// Sends `headers` on the WebSocket upgrade of `address`, a tunnel's URL among the
    /// machine's addresses, from the next connection on: what a proxy in front of the tunnel
    /// wants, such as a Cloudflare Access service token's `CF-Access-Client-Id` and
    /// `CF-Access-Client-Secret`. No headers removes them. They are kept in this device's
    /// profile only: never sent to the daemon, which sees only the connection inside the
    /// tunnel, nor in a link shared with another device. A header that is not valid HTTP, or
    /// one the upgrade sets itself (`Host`, `Origin`, `Sec-WebSocket-*`, ...), is refused, as
    /// is an address that is not one of the machine's tunnels. A proxy that refuses the
    /// upgrade shows in the machine's connection error.
    pub fn set_address_headers(
        &self,
        host_id: HostId,
        address: String,
        headers: HashMap<String, String>,
    ) -> Result<(), Error> {
        let local = |message| Error::Local { message };
        let address = address::normalize(&address).map_err(local)?;
        let mut sent = tunnel::Sent::new();
        for (name, value) in &headers {
            let (name, value) = tunnel::header(name, value).map_err(local)?;
            sent.insert(name, value);
        }
        self.machine(&host_id)?;
        self.update(|all| {
            let machine = saved_mut(all, &host_id)?;
            if !machine.addresses.contains(&address) {
                return Err(local(format!("{address} is not one of its addresses")));
            }
            if !address::is_tunnel(&address) {
                return Err(local(format!(
                    "{address} is not a tunnel's URL: only an upgrade to one carries headers"
                )));
            }
            if sent.is_empty() {
                machine.headers.remove(&address);
            } else {
                machine.headers.insert(address, sent);
            }
            Ok(())
        })
    }

    /// Makes `address`, one of the machine's addresses, the only one dialled
    /// ([`RouteChoice::Pinned`]), never dialled ([`RouteChoice::Disabled`]), or raced in its
    /// place again ([`RouteChoice::Auto`]), from the next connection on, and saves that.
    /// Pinning one unpins any other; a disabled address stays among the addresses, so a
    /// daemon's hello does not add it back. Refused with [`Error::Local`] for an address the
    /// machine does not have, and for disabling the last address that is not.
    pub fn set_route(
        &self,
        host_id: HostId,
        address: String,
        choice: RouteChoice,
    ) -> Result<(), Error> {
        let local = |message| Error::Local { message };
        let address = address::normalize(&address).map_err(local)?;
        self.machine(&host_id)?;
        self.update(|all| {
            let machine = saved_mut(all, &host_id)?;
            if !machine.addresses.contains(&address) {
                return Err(local(format!("{address} is not one of its addresses")));
            }
            let routes = &mut machine.routes;
            routes.disabled.retain(|held| *held != address);
            if routes.pinned.as_ref() == Some(&address) {
                routes.pinned = None;
            }
            match choice {
                RouteChoice::Auto => {}
                RouteChoice::Pinned => routes.pinned = Some(address),
                RouteChoice::Disabled => {
                    routes.disabled.push(address);
                    if routes.dialled(&machine.addresses).is_empty() {
                        return Err(local(
                            "a machine needs at least one address that is not disabled".to_owned(),
                        ));
                    }
                }
            }
            Ok(())
        })
    }

    /// Imports `config`, a WireGuard config as a router exports it (the text of a `.conf`
    /// file or of its QR code), as the tunnel `name`, replacing one imported under the same
    /// name: herder's own connections reach machines' home addresses through it, away from
    /// home, as the "own VPN" route. Nothing else on the device uses it. The config, its
    /// private key included, is kept in this device's profile only. Refused with
    /// [`Error::Local`] for a config herder cannot use, saying why.
    pub fn import_wireguard(&self, name: String, config: String) -> Result<WireGuardTunnel, Error> {
        self.live()?;
        let tunnel =
            wireguard::parse(&name, &config).map_err(|message| Error::Local { message })?;
        let view = wireguard::view(&tunnel, false);
        wireguard::update(&self.inner.config_dir, |tunnels| {
            tunnels.retain(|held| held.id != tunnel.id);
            tunnels.push(tunnel);
            Ok(())
        })?;
        self.inner.changed.send_modify(|version| *version += 1);
        Ok(view)
    }

    /// The WireGuard tunnels herder's connections may run through: the imported ones, in the
    /// order they were imported, then each hub's that this device enrolled with.
    pub fn wireguard_tunnels(&self) -> Result<Vec<WireGuardTunnel>, Error> {
        let mut tunnels: Vec<WireGuardTunnel> = wireguard::load(&self.inner.config_dir)?
            .iter()
            .map(|tunnel| {
                // On a device whose herder daemon carries its connections, the tunnel is up
                // there while one of them runs through it.
                let up = self.inner.tunnels.is_up(&tunnel.id)
                    || self.inner.tunnels.gateway.carries(&tunnel.id);
                wireguard::view(tunnel, up)
            })
            .collect();
        // Read from the profile: a supervisor holds the machine as it was when it started.
        for saved in profile::load(&self.inner.config_dir)? {
            let Some(enrollment) = &saved.wireguard else {
                continue;
            };
            let hub_ip = enrollment
                .hub_address
                .rsplit_once(':')
                .map_or(enrollment.hub_address.as_str(), |(ip, _)| ip);
            tunnels.push(WireGuardTunnel {
                id: wireguard::HUB.to_owned(),
                name: saved.name.clone(),
                endpoint: enrollment.endpoint.clone(),
                addresses: vec![format!("{}/32", enrollment.address)],
                allowed_ips: vec![format!("{hub_ip}/32")],
                kind: WireGuardKind::Hub {
                    host_id: saved.host_id.clone(),
                },
                up: self.inner.tunnels.is_hub_up(&saved.host_id),
            });
        }
        Ok(tunnels)
    }

    /// Removes the imported tunnel `id`, and its private key with it. Refused with
    /// [`Error::Local`] when no tunnel has that id.
    pub fn remove_wireguard(&self, id: String) -> Result<(), Error> {
        self.live()?;
        wireguard::update(&self.inner.config_dir, |tunnels| {
            let count = tunnels.len();
            tunnels.retain(|held| held.id != id);
            if tunnels.len() == count {
                return Err(Error::Local {
                    message: format!("no WireGuard tunnel {id}"),
                });
            }
            Ok(())
        })?;
        self.inner.changed.send_modify(|version| *version += 1);
        Ok(())
    }

    /// Has every hub this device is signed in to push its notifications about sessions to
    /// `registration` (`register_push`), or stop with `None` (`unregister_push`): each hub
    /// connected now at once, any other once it connects, and each again on every new
    /// connection. It is kept in memory only, so the app sets it on every launch. A machine
    /// that is not a hub is not asked.
    pub async fn set_push(&self, registration: Option<PushRegistration>) -> Result<(), Error> {
        self.live()?;
        *self
            .inner
            .push
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = registration;
        let machines = self.lock().clone();
        keep_push(&self.inner, &machines);
        Ok(())
    }

    /// Drops a machine's connection, if up, and connects again at once, racing its addresses
    /// in their order, whichever answered last: the address the new connection uses, or
    /// [`Error::Unreachable`] when none answered (the supervisor then retries after its
    /// backoff, as after any failure). To connect through an address, put it first with
    /// [`Client::set_addresses`] and then reconnect.
    pub async fn reconnect(&self, host_id: HostId) -> Result<String, Error> {
        self.machine(&host_id)?.reconnect().await
    }

    /// Unpairs a machine on this device: removes it from the profile, with this device's key
    /// for it, deletes its offline cache, and stops its connection; its subscriptions end. A
    /// hub that lists it never adds it back here; signing in to it again does. The daemon still lists the
    /// device until its owner revokes it.
    pub fn forget(&self, host_id: HostId) -> Result<(), Error> {
        self.machine(&host_id)?;
        let through = address::through_hub(&host_id);
        self.update(|all| {
            all.retain(|m| m.host_id != host_id);
            // No machine is reached through a hub this device left.
            for machine in all {
                machine.addresses.retain(|address| *address != through);
            }
            Ok(())
        })?;
        // A hub that lists it does not add it back.
        profile::forget(&self.inner.config_dir, &host_id)
    }

    /// Lets a hub's list of its hosts add `host_id` back once it trusts this device again,
    /// after [`Client::forget`]: an app calls it when it turns a machine back on for this
    /// device (`trust_device`). It is tried at once.
    pub fn unforget(&self, host_id: HostId) -> Result<(), Error> {
        self.live()?;
        profile::unforget(&self.inner.config_dir, &host_id)?;
        self.inner.tried.clear();
        Ok(())
    }

    /// Saves `saved`, a machine of the person's that took this device's key for a hub
    /// ([`discover`]), or gives the machine saved already that key.
    pub(crate) fn join(&self, saved: SavedMachine) -> Result<(), Error> {
        self.update(|all| {
            match all.iter_mut().find(|m| m.host_id == saved.host_id) {
                Some(held) => held.device_key = saved.device_key,
                None => all.push(saved),
            }
            Ok(())
        })
    }

    /// Waits until a machine is connected and its daemon sent everything it owes for what
    /// this client sent before the call: the session, account and terminal lists that follow
    /// each hello, and the replay of every session subscribed before. Projects arrive once the
    /// daemon has resolved them, which may be later.
    pub async fn synced(&self, host_id: HostId) -> Result<(), Error> {
        self.machine(&host_id)?.synced().await
    }

    /// The app went to the background: saves the offline cache, blocking on the file system,
    /// and stops retrying lost connections until [`Client::wake`]. Connections that are up are
    /// kept.
    pub fn suspend(&self) {
        let machines = self.lock().clone();
        for machine in machines {
            machine.suspend();
            machine.save();
        }
    }

    /// The app is in the foreground, or its network changed: reconnects every disconnected
    /// machine now instead of after its backoff, and resumes retrying after
    /// [`Client::suspend`]. A machine that is connecting races its addresses again beside
    /// the attempt under way. Every connected machine is checked: its connection is replaced
    /// at once if it was silent for longer than its pings would have let it be (15 s on a
    /// good link in use, at most 30 s), else pinged and replaced if the daemon shows no sign
    /// of life for 5 s. One that runs through a hub moves to an address before the hub's
    /// route that answers. Each WireGuard tunnel that is up moves to the network the system
    /// routes now and handshakes again, first, so its connections are checked on that path.
    pub fn wake(&self) {
        self.inner.tunnels.roam();
        self.inner.tried.clear();
        for machine in self.lock().iter() {
            machine.wake();
        }
    }

    /// How connections to other machines leave this device: through the herder daemon that
    /// runs on it, which then owns every route, VPN and tunnel, or each on its own where none
    /// runs, as on an iPhone, or while that daemon does not answer. See the crate docs,
    /// Gateway. [`Client::changes`] tells when it changes.
    pub fn gateway(&self) -> GatewayState {
        self.inner.tunnels.gateway.state()
    }

    /// Notifications that [`Client::machines`] changed: a machine was paired, a connection
    /// changed state, or a daemon sent a new list or new resource figures.
    pub fn changes(&self) -> Changes {
        Changes {
            changed: tokio::sync::Mutex::new(self.inner.changed.subscribe()),
            stop: self.inner.stop.clone(),
        }
    }

    /// Streams a session of a machine: the cached state first, then every change, across
    /// reconnects. The daemon streams the session while any subscription to it is alive.
    pub fn subscribe_session(
        &self,
        host_id: HostId,
        session_id: SessionId,
    ) -> Result<SessionSubscription, Error> {
        let machine = self.machine(&host_id)?;
        Ok(SessionSubscription(Subscription::new(machine, session_id)))
    }

    /// Says which sessions of a machine the app shows now, replacing what it said before; an
    /// empty list when it shows none. Their replays go ahead of every other session's on each
    /// connection, so after a reconnect what the user looks at catches up, and streams live,
    /// first. See the crate docs, Sessions.
    pub fn show_sessions(&self, host_id: HostId, session_ids: Vec<SessionId>) -> Result<(), Error> {
        self.machine(&host_id)?.show(session_ids);
        Ok(())
    }

    /// Sends a command to a machine and waits for the daemon's answer, however long it takes
    /// to connect. Dropping the future gives up; a command already sent may still apply.
    /// Fails with `Local`, sending nothing, for a command whose message would be over
    /// [`herder_protocol::MAX_MESSAGE_BYTES`].
    ///
    /// An accepted `set_skills_repo` makes its URL the skill library of every machine where
    /// this device's user is owner, and an accepted skill write (`put_skill`, `delete_skill`,
    /// `import_skill`) has every other such machine pull; see the crate docs, Skills.
    pub async fn send(
        &self,
        host_id: HostId,
        command: CommandBody,
    ) -> Result<CommandResult, Error> {
        self.send_under(host_id, command, None).await
    }

    /// [`Client::send`], under the caller's trace: `trace` is the W3C `traceparent` of the
    /// app's span, so that the client core's and the daemon's work on the command join it.
    /// It goes to the daemon only while the process shares diagnostics
    /// ([`set_diagnostics`]); otherwise this is `send`.
    pub async fn send_traced(
        &self,
        host_id: HostId,
        command: CommandBody,
        trace: String,
    ) -> Result<CommandResult, Error> {
        self.send_under(host_id, command, Some(trace)).await
    }

    async fn send_under(
        &self,
        host_id: HostId,
        command: CommandBody,
        app: Option<String>,
    ) -> Result<CommandResult, Error> {
        let span = diagnostics::command_span(&command, app.as_deref());
        self.send_in(host_id, command).instrument(span).await
    }

    async fn send_in(&self, host_id: HostId, command: CommandBody) -> Result<CommandResult, Error> {
        let machine = self.machine(&host_id)?;
        if self.inner.demo {
            return machine.demo_answer(&command);
        }
        let body = command.clone();
        if let CommandBody::SetSkillsRepo { url } = &body {
            let connection = machine.connections();
            self.inner
                .library
                .setting(&host_id, connection, url.clone());
        }
        let started = Instant::now();
        // How the latest send went, of the one or two a signed command takes.
        let sent = Mutex::new(supervisor::Sent::default());
        let result = self
            .signed(&machine, command, |body| {
                let (machine, sent) = (Arc::clone(&machine), &sent);
                async move {
                    // The command's span, while the process shares diagnostics.
                    let command = Command {
                        id: new_command_id(),
                        body,
                        trace: crate::telemetry::traceparent(),
                    };
                    let (answer, how) = machine.send_measured(command).await?;
                    *sent.lock().unwrap_or_else(PoisonError::into_inner) = how;
                    answer.map_err(|info| Error::Rejected { info })
                }
            })
            .await;
        let sent = sent.into_inner().unwrap_or_else(PoisonError::into_inner);
        crate::telemetry::measure(
            "command",
            &[
                ("command", crate::telemetry::variant(&body).into()),
                ("ms", started.elapsed().into()),
                ("queued_ms", sent.queued.into()),
                ("wire_ms", sent.wire.into()),
                ("reconnected_meanwhile", sent.reconnected.into()),
                (
                    "outcome",
                    match &result {
                        Ok(_) => "ok",
                        Err(Error::Rejected { .. }) => "rejected",
                        Err(_) => "failed",
                    }
                    .into(),
                ),
            ],
        );
        let result = result?;
        match body {
            CommandBody::SetSkillsRepo { url } => {
                self.inner
                    .library
                    .repo_set(&host_id, machine.connections(), url);
            }
            CommandBody::PutSkill { .. }
            | CommandBody::DeleteSkill { .. }
            | CommandBody::ImportSkill { .. } => {
                let machines = self
                    .lock()
                    .iter()
                    .map(|m| m.saved.host_id.clone())
                    .collect::<Vec<_>>();
                self.inner.library.wrote(&host_id, machines);
            }
            CommandBody::SetRemoteAccess { .. } => {
                // This device follows its owner's change at once, not on its next connection.
                self.inner
                    .wireguard_asked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&host_id);
                return Ok(result);
            }
            _ => return Ok(result),
        }
        self.inner.changed.send_modify(|version| *version += 1);
        Ok(result)
    }

    /// Forks `session_id`, a session `source` lists, onto `destination`, on `account_id` or
    /// else the account the destination picks, and returns the daemon's `session_forked`;
    /// the caller must be an owner of `destination`. Where the destination finds the history:
    ///
    /// - a session of `destination` itself forks from its own journal;
    /// - else, while a machine that lists the session is connected (`source`, else the
    ///   machine the session runs on, else a hub of this client's that backs it up), this
    ///   client reads the session's journal and images there and relays them to `destination`
    ///   (`upload_history`);
    /// - else it fails with `not_found`: a host never reads other hosts' sessions, from them
    ///   or from its hub.
    pub async fn fork_session(
        &self,
        source: HostId,
        session_id: SessionId,
        destination: HostId,
        account_id: Option<AccountId>,
    ) -> Result<CommandResult, Error> {
        let destination = self.machine(&destination)?;
        let machines = self.lock().clone();
        fork::fork(machines, source, destination, session_id, account_id).await
    }

    /// Opens a shell of `cols` by `rows` in a session's worktree and streams it, however long
    /// it takes to connect; owners only.
    pub async fn open_terminal(
        &self,
        host_id: HostId,
        session_id: SessionId,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalStream, Error> {
        let machine = self.machine(&host_id)?;
        let body = CommandBody::OpenTerminal {
            session_id,
            cols,
            rows,
            assertion: None,
        };
        self.signed(&machine, body, |body| {
            let machine = Arc::clone(&machine);
            async move { machine.open_terminal(body).await }
        })
        .await
    }

    /// Adds an account to a machine: runs its provider's own login in a login terminal of
    /// `cols` by `rows` and streams it, however long it takes to connect; owners only. The
    /// account joins the machine's account list once the login exits successfully.
    pub async fn add_account(
        &self,
        host_id: HostId,
        account: NewAccount,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalStream, Error> {
        let NewAccount {
            account_id,
            provider,
            label,
            config_dir,
        } = account;
        self.machine(&host_id)?
            .open_terminal(CommandBody::AddAccount {
                account_id,
                provider,
                label,
                config_dir,
                cols,
                rows,
            })
            .await
    }

    /// Installs or updates a provider's CLI on a machine, in a terminal of `cols` by `rows`;
    /// owners only. The owner watches the vendor's installer. Refused when this OS has no
    /// recipe or the caller is a member.
    pub async fn install_provider(
        &self,
        host_id: HostId,
        provider: Provider,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalStream, Error> {
        self.machine(&host_id)?
            .open_terminal(CommandBody::InstallProvider {
                provider,
                cols,
                rows,
            })
            .await
    }

    /// Closes a terminal of a machine, whether or not this client streams it: hangs up its
    /// program, which ends every stream of it with [`TerminalEvent::Closed`]; owners only.
    /// Closing a login before it has logged in adds no account, and removes the config dir the
    /// machine created for it.
    pub async fn close_terminal(
        &self,
        host_id: HostId,
        terminal_id: TerminalId,
    ) -> Result<(), Error> {
        self.send(host_id, CommandBody::CloseTerminal { terminal_id })
            .await
            .map(|_| ())
    }

    /// Logs an existing account of a machine in again: runs its provider's own login in the
    /// account's config dir, in a login terminal of `cols` by `rows`, and streams it, however
    /// long it takes to connect; owners only. Once the provider reports the account logged
    /// in, failover may choose it again.
    pub async fn log_in_account(
        &self,
        host_id: HostId,
        account_id: AccountId,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalStream, Error> {
        self.machine(&host_id)?
            .open_terminal(CommandBody::LogInAccount {
                account_id,
                cols,
                rows,
            })
            .await
    }

    /// Attaches to an open terminal and streams it, however long it takes to connect; owners
    /// only. One stream per terminal per client: a second attach fails until the first stream
    /// is dropped.
    pub async fn attach_terminal(
        &self,
        host_id: HostId,
        terminal_id: TerminalId,
    ) -> Result<TerminalStream, Error> {
        let machine = self.machine(&host_id)?;
        let body = CommandBody::AttachTerminal {
            terminal_id,
            assertion: None,
        };
        self.signed(&machine, body, |body| {
            let machine = Arc::clone(&machine);
            async move {
                let CommandBody::AttachTerminal {
                    terminal_id,
                    assertion,
                } = body
                else {
                    return Err(Error::Local {
                        message: "signing changed an attach into another command".to_owned(),
                    });
                };
                machine.attach_terminal(terminal_id, assertion).await
            }
        })
        .await
    }

    /// Approves `request_id`, one of a machine's [`Machine::approvals`], with an assertion the
    /// [`Authenticator`] signs: the device that asked does what it asked, once.
    pub async fn approve_action(&self, host_id: HostId, request_id: String) -> Result<(), Error> {
        let machine = self.machine(&host_id)?;
        let Some(authenticator) = self.inner.authenticator.clone() else {
            return Err(Error::Local {
                message: "this client has no passkey to approve with".to_owned(),
            });
        };
        let challenge = challenge(&machine).await?;
        let assertion = authenticator.assert(host_id, challenge).await?;
        let body = CommandBody::ApproveAction {
            request_id,
            assertion: Box::new(assertion),
        };
        once(&machine, body).await.map(drop)
    }

    /// Refuses `request_id`, one of a machine's [`Machine::approvals`].
    pub async fn refuse_action(&self, host_id: HostId, request_id: String) -> Result<(), Error> {
        let machine = self.machine(&host_id)?;
        once(&machine, CommandBody::RefuseAction { request_id })
            .await
            .map(drop)
    }

    /// Runs `send` with `body`, and once more with a fresh assertion the [`Authenticator`]
    /// signs when the daemon refuses it with `assertion_required`.
    async fn signed<T, Sent>(
        &self,
        machine: &Arc<Supervisor>,
        body: CommandBody,
        send: impl Fn(CommandBody) -> Sent,
    ) -> Result<T, Error>
    where
        Sent: Future<Output = Result<T, Error>>,
    {
        let first = send(body.clone()).await;
        let (Err(Error::Rejected { info }), Some(authenticator)) =
            (&first, &self.inner.authenticator)
        else {
            return first;
        };
        if info.code != ErrorCode::AssertionRequired {
            return first;
        }
        let challenge = challenge(machine).await?;
        let assertion = authenticator
            .assert(machine.saved.host_id.clone(), challenge)
            .await?;
        let mut body = body;
        body.sign(assertion);
        send(body).await
    }

    /// Fails with [`Error::Demo`] in a demo.
    fn live(&self) -> Result<(), Error> {
        if self.inner.demo {
            return Err(Error::Demo);
        }
        Ok(())
    }

    fn machine(&self, host_id: &HostId) -> Result<Arc<Supervisor>, Error> {
        find(&self.lock(), host_id)
    }

    /// Changes the profile as the file holds it now, then matches the machines to the result.
    fn update(
        &self,
        change: impl FnOnce(&mut Vec<SavedMachine>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.live()?;
        let mut machines = self.lock();
        self.inner.update(&mut machines, change)
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Supervisor>>> {
        self.inner.lock()
    }
}

/// How often a client checks whether another client sharing its config dir changed the profile.
const PROFILE_POLL: Duration = Duration::from_secs(1);

/// A machine [`Client::share`] may put in its link, with what orders it there.
struct Shared {
    machine: FleetMachine,
    /// A hub: the machines behind it are reached once the other device is on it.
    hub: bool,
    /// Connected here, or online as a connected hub lists it.
    live: bool,
    /// Connected here.
    connected: bool,
    /// When a connected hub last heard from it; `None` for one no connected hub lists.
    listed: Option<Timestamp>,
}

/// The machines of a [`Client::share`] link, in its order: hubs first, then the machines that
/// are live, then the rest, the most recently heard from first. While a hub lists its hosts
/// (`hub_lists`), a machine it does not list and this device is not connected to is left out:
/// the hub forgot it, as a machine removed or reinstalled. A machine of the same certificate as
/// one before it is left out, and so is one of the same name unless this device is connected
/// to it: a machine reinstalled under a new host id leaves its old self behind, offline.
fn shared_order(mut candidates: Vec<Shared>, hub_lists: bool) -> Vec<FleetMachine> {
    candidates.retain(|c| c.hub || c.connected || !hub_lists || c.listed.is_some());
    candidates.sort_by_key(|c| (!c.hub, !c.live, std::cmp::Reverse(c.listed)));
    let mut kept: Vec<Shared> = Vec::new();
    for candidate in candidates {
        let twin = kept.iter().any(|kept| {
            kept.machine.fingerprint == candidate.machine.fingerprint
                || !candidate.connected && kept.machine.name == candidate.machine.name
        });
        if !twin {
            kept.push(candidate);
        }
    }
    // Every hub is named as one, "<name> · Hub", and a hub installed next to a daemon
    // (`herder hub install`), which goes by the machine's name, is listed under its machine.
    // The hub with the pass stays first, as the machines behind it are reached through it.
    let machine_names: Vec<String> = kept
        .iter()
        .filter(|kept| !kept.hub)
        .filter_map(|kept| kept.machine.name.clone())
        .collect();
    for kept in kept.iter_mut().filter(|kept| kept.hub) {
        if let Some(name) = &mut kept.machine.name {
            *name = as_hub(name);
        }
    }
    let mut ordered: Vec<FleetMachine> = Vec::new();
    let (under, rest): (Vec<Shared>, Vec<Shared>) = kept.into_iter().partition(|kept| {
        kept.hub
            && kept.machine.pass.is_none()
            && kept.machine.name.as_deref().is_some_and(|name| {
                machine_names
                    .iter()
                    .any(|machine| hub_name(machine) == name)
            })
    });
    let mut under: Vec<Option<FleetMachine>> = under.into_iter().map(|s| Some(s.machine)).collect();
    for shared in rest {
        let hub_of = shared
            .machine
            .name
            .as_deref()
            .filter(|_| !shared.hub)
            .map(hub_name);
        ordered.push(shared.machine);
        if let Some(hub_of) = hub_of
            && let Some(slot) = under
                .iter_mut()
                .find(|slot| slot.as_ref().and_then(|m| m.name.as_deref()) == Some(hub_of.as_str()))
        {
            ordered.extend(slot.take());
        }
    }
    // A hub whose machine was left out keeps its place at the end.
    ordered.extend(under.into_iter().flatten());
    ordered
}

/// Names every hub of `machines` as one, "<name> · Hub", as a hub names itself: whether it
/// runs next to a machine's daemon and goes by its name, or on a box of its own, or was saved
/// under an older name, every hub's row reads the same.
fn name_hubs(machines: &mut [Machine]) {
    for machine in machines.iter_mut().filter(|machine| is_hub(machine)) {
        machine.name = as_hub(&machine.name);
    }
}

/// `name`, a hub's, as it reads: "<name> · Hub", once.
fn as_hub(name: &str) -> String {
    if name.ends_with(HUB_SUFFIX) {
        name.to_owned()
    } else {
        hub_name(name)
    }
}

/// What a hub's name ends with.
const HUB_SUFFIX: &str = " · Hub";

/// Whether `machine` is a hub, as far as this device knows.
fn is_hub(machine: &Machine) -> bool {
    machine.hub.is_some() || !machine.hosts.is_empty()
}

/// The name a hub on the machine `machine` goes by, as the hub names itself
/// (`herder_daemon::hub::hub_name`).
fn hub_name(machine: &str) -> String {
    format!("{machine}{HUB_SUFFIX}")
}

/// Time a connected machine gets to list its people for [`Client::share`].
const SHARE_TIMEOUT: Duration = Duration::from_secs(10);

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Supervisor>>> {
        // Every update leaves the list whole, so a poisoned list is consistent.
        self.machines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the profile as the file holds it now, then matches `machines` to the result.
    fn update(
        &self,
        machines: &mut Vec<Arc<Supervisor>>,
        change: impl FnOnce(&mut Vec<SavedMachine>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (saved, ()) = profile::update(&self.config_dir, change)?;
        self.reconcile(machines, saved);
        Ok(())
    }

    /// Keeps `grant` as `hub`'s token for its Cloudflare relay. Once a hub has none, the
    /// routes through the relay it had leave every machine.
    fn keep_relay_grant(
        &self,
        machines: &mut Vec<Arc<Supervisor>>,
        hub: &HostId,
        grant: Option<RelayGrant>,
    ) {
        let Ok(held) = find(machines, hub) else {
            return;
        };
        let before = held.relay_grant();
        if before == grant {
            return;
        }
        let gone = before
            .and_then(|before| address::through_relay(&before.url))
            .filter(|old| {
                grant
                    .as_ref()
                    .and_then(|g| address::through_relay(&g.url))
                    .as_ref()
                    != Some(old)
            });
        let kept = self.update(machines, |all| {
            saved_mut(all, hub)?.relay_grant = grant;
            if let Some(gone) = gone {
                for machine in all.iter_mut() {
                    machine.addresses.retain(|address| *address != gone);
                }
            }
            Ok(())
        });
        if let Err(err) = kept {
            warn!("saving a hub's token for its Cloudflare relay: {err}");
        }
    }

    /// Gives each machine reached through a hub's Cloudflare relay, the hub and each machine
    /// it says it relays to, the route through the relay, last of its addresses, unless it
    /// has it.
    fn add_relay_routes(&self, machines: &mut Vec<Arc<Supervisor>>) {
        let mut missing: Vec<(HostId, String)> = Vec::new();
        for hub in machines.iter() {
            let Some(through) = hub
                .relay_grant()
                .and_then(|g| address::through_relay(&g.url))
            else {
                continue;
            };
            let reached = std::iter::once(hub.saved.host_id.clone()).chain(hub.relays_to());
            for host_id in reached {
                let machine = machines.iter().find(|m| m.saved.host_id == host_id);
                if machine.is_some_and(|m| !m.saved().addresses.contains(&through)) {
                    missing.push((host_id, through.clone()));
                }
            }
        }
        if missing.is_empty() {
            return;
        }
        let added = self.update(machines, |all| {
            for (host_id, through) in missing {
                let machine = all.iter_mut().find(|m| m.host_id == host_id);
                if let Some(machine) = machine.filter(|m| !m.addresses.contains(&through)) {
                    machine.addresses.push(through);
                }
            }
            Ok(())
        });
        if let Err(err) = added {
            warn!("saving a machine's route through its hub's Cloudflare relay: {err}");
        }
    }

    /// Gives each machine a hub says it relays to the route through that hub, last of
    /// its addresses, unless it has it: from then on the machine is reached there whenever
    /// its own addresses do not answer.
    fn add_hub_routes(&self, machines: &mut Vec<Arc<Supervisor>>) {
        let mut missing: Vec<(HostId, String)> = Vec::new();
        for hub in machines.iter() {
            let through = address::through_hub(&hub.saved.host_id);
            for host_id in hub.relays_to() {
                let reached = machines.iter().find(|m| m.saved.host_id == host_id);
                if reached.is_some_and(|m| !m.saved().addresses.contains(&through)) {
                    missing.push((host_id, through.clone()));
                }
            }
        }
        if missing.is_empty() {
            return;
        }
        let added = self.update(machines, |all| {
            for (host_id, through) in missing {
                // Another client sharing the profile may have forgotten the machine, or
                // added the route, since.
                let machine = all.iter_mut().find(|m| m.host_id == host_id);
                if let Some(machine) = machine.filter(|m| !m.addresses.contains(&through)) {
                    machine.addresses.push(through);
                }
            }
            Ok(())
        });
        if let Err(err) = added {
            warn!("saving a machine's route through its hub: {err}");
        }
    }

    /// Keeps each machine's routes through the imported WireGuard tunnels in step with them
    /// ([`address::vpn_routes`]).
    fn keep_vpn_routes(&self, machines: &mut Vec<Arc<Supervisor>>) {
        let tunnels: Vec<(String, Vec<String>)> = match wireguard::load(&self.config_dir) {
            Ok(tunnels) => tunnels
                .into_iter()
                .map(|tunnel| (tunnel.id, tunnel.allowed_ips))
                .collect(),
            Err(err) => {
                warn!("reading the WireGuard tunnels: {err}");
                return;
            }
        };
        let stale = machines.iter().any(|machine| {
            let mut addresses = machine.saved().addresses;
            address::vpn_routes(&mut addresses, &tunnels)
        });
        if !stale {
            return;
        }
        let kept = self.update(machines, |all| {
            for machine in all.iter_mut() {
                if address::vpn_routes(&mut machine.addresses, &tunnels) {
                    let kept = &machine.addresses;
                    machine.routes.keep(kept);
                }
            }
            Ok(())
        });
        if let Err(err) = kept {
            warn!("saving the routes through a WireGuard tunnel: {err}");
        }
    }

    /// Saves where each machine's daemon said in its latest hello it is reached, when that
    /// changed: its addresses follow ([`address::follow`]), so a public address an owner set
    /// on the daemon is dialled here with nothing to type, and one removed is dropped.
    fn follow_advertised(&self, machines: &mut Vec<Arc<Supervisor>>) {
        let named: Vec<_> = machines
            .iter()
            .filter_map(|machine| {
                let (now, using) = machine.take_advertised()?;
                Some((machine.saved.host_id.clone(), now, using))
            })
            .collect();
        if named.is_empty() {
            return;
        }
        let followed = self.update(machines, |all| {
            for (host_id, now, using) in named {
                // Another client sharing the profile may have forgotten the machine since.
                if let Some(machine) = all.iter_mut().find(|m| m.host_id == host_id) {
                    let before = std::mem::take(&mut machine.advertised);
                    address::follow(&mut machine.addresses, &before, &now, using.as_deref());
                    let kept = &machine.addresses;
                    machine.headers.retain(|address, _| kept.contains(address));
                    machine.advertised = now;
                }
            }
            Ok(())
        });
        if let Err(err) = followed {
            warn!("saving the addresses a machine named: {err}");
        }
    }

    /// Matches `machines` to `saved`, the profile as the file holds it, keeping its order:
    /// starts a supervisor for each machine new to this client or paired again with a new key,
    /// renames and readdresses the others in place, and forgets the ones no longer saved.
    fn reconcile(&self, machines: &mut Vec<Arc<Supervisor>>, saved: Vec<SavedMachine>) {
        let mut old = std::mem::take(machines);
        let mut changed = false;
        for saved in saved {
            let held = old.iter().position(|m| m.saved.host_id == saved.host_id);
            if let Some(index) = held
                && old[index].saved.device_key == saved.device_key
                && old[index].saved.fingerprint == saved.fingerprint
            {
                let machine = old.remove(index);
                let current = machine.saved();
                if current.name != saved.name {
                    machine.rename(saved.name);
                }
                if current.addresses != saved.addresses {
                    machine.set_addresses(saved.addresses);
                }
                if current.headers != saved.headers {
                    machine.set_headers(saved.headers);
                }
                if current.routes != saved.routes {
                    machine.set_routes(saved.routes);
                }
                if current.relay_grant != saved.relay_grant {
                    machine.set_relay_grant(saved.relay_grant);
                }
                changed |= index != 0;
                machines.push(machine);
                continue;
            }
            if let Some(index) = held {
                old.remove(index).stop();
            }
            changed = true;
            let name = saved.name.clone();
            match Supervisor::start(
                saved,
                self.config_dir.clone(),
                self.client.clone(),
                self.authenticator.is_some(),
                Arc::clone(&self.changed),
                self.stop.child_token(),
                Arc::downgrade(&self.machines),
                Arc::clone(&self.tunnels),
            ) {
                Ok(machine) => machines.push(machine),
                Err(err) => warn!(machine = %name, "skipping a saved machine: {err}"),
            }
        }
        for machine in old {
            changed = true;
            machine.forget();
        }
        if changed {
            self.changed.send_modify(|version| *version += 1);
        }
    }
}

/// Re-reads the profile whenever the file changes, as when another client sharing the config
/// dir paired, renamed, readdressed or forgot a machine, until the client stops.
async fn follow_profile(inner: Weak<Inner>, stop: CancellationToken) {
    let mut seen = None;
    let mut poll = crate::rt::time::interval(PROFILE_POLL);
    poll.set_missed_tick_behavior(crate::rt::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = poll.tick() => {}
        }
        let Some(inner) = inner.upgrade() else { return };
        // A browser's profile is loaded from IndexedDB, then read as a file is.
        #[cfg(target_arch = "wasm32")]
        if let Err(err) = profile::refresh(&inner.config_dir).await {
            warn!("loading the profile from this browser: {err}");
        }
        let mut machines = inner.lock();
        // Read under the list's lock so a change of this client's own is never half seen.
        let stamp = profile::stamp(&inner.config_dir);
        if stamp != seen {
            match profile::load(&inner.config_dir) {
                Ok(saved) => {
                    inner.reconcile(&mut machines, saved);
                    seen = stamp;
                }
                Err(err) => warn!("re-reading the profile: {err}"),
            }
        }
        discover::discover(&inner, &machines);
        inner.add_hub_routes(&mut machines);
        inner.add_relay_routes(&mut machines);
        inner.follow_advertised(&mut machines);
        inner.keep_vpn_routes(&mut machines);
        inner.tunnels.close_idle();
        renew_relay_tokens(&inner, &machines);
        keep_hub_wireguard(&inner, &machines);
        keep_push(&inner, &machines);
    }
}

/// How long before its token for a hub's Cloudflare relay expires this device asks for a new
/// one: half the 24 hours a hub gives it.
const RELAY_RENEW_BEFORE: Duration = Duration::from_secs(12 * 3600);

/// How often a machine that did not give a token, or failed to, is asked again while it
/// stays connected.
const RELAY_ASK_AGAIN: Duration = Duration::from_secs(600);

/// Asks each connected hub, once per connection, for a token for its Cloudflare relay, and
/// again once the token is half used: a hub with its relay up gives one, any other says it
/// has none. The token, or its absence, is saved with the hub.
fn renew_relay_tokens(inner: &Arc<Inner>, machines: &[Arc<Supervisor>]) {
    let renew_after = Timestamp::now().as_second() + RELAY_RENEW_BEFORE.as_secs().cast_signed();
    for machine in machines {
        // Only a hub has a relay; it says it is one with its status.
        let view = machine.view();
        if view.connection != ConnectionState::Connected || view.hub.is_none() {
            continue;
        }
        let connection = machine.connections();
        let stale = machine
            .relay_grant()
            .is_some_and(|grant| grant.expires_at.as_second() < renew_after);
        {
            let mut asked = inner
                .relay_asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let last = asked.get(&machine.saved.host_id);
            let due = match last {
                None => true,
                Some((on, at)) => *on != connection || (stale && at.elapsed() > RELAY_ASK_AGAIN),
            };
            if !due {
                continue;
            }
            asked.insert(machine.saved.host_id.clone(), (connection, Instant::now()));
        }
        let (weak, machine) = (Arc::downgrade(inner), Arc::clone(machine));
        crate::rt::spawn(async move {
            let grant = match once(&machine, CommandBody::GetRelayToken).await {
                Ok(CommandResult::RelayToken { grant }) => Some(grant),
                Err(Error::Rejected { info }) if info.code == ErrorCode::Unsupported => None,
                Ok(other) => return warn!("a relay token was answered with {other:?}"),
                Err(err) => return debug!("cannot get a relay token: {err}"),
            };
            if let Some(inner) = weak.upgrade() {
                let mut machines = inner.lock();
                inner.keep_relay_grant(&mut machines, &machine.saved.host_id, grant);
            }
        });
    }
}

/// Keeps this device in herder's WireGuard on each connected hub, asked once per connection
/// (`get_remote_access`): a hub that runs it and has no current key of this device's gets one
/// made here (`enroll_wireguard`), saved with the hub beside its `wg://hub/` address; a hub
/// that does not run it has this device forget its key and that address. A failure is logged
/// and left until the next connection.
fn keep_hub_wireguard(inner: &Arc<Inner>, machines: &[Arc<Supervisor>]) {
    // A browser runs no WireGuard, so it enrolls in none.
    if cfg!(target_arch = "wasm32") {
        return;
    }
    for machine in machines {
        // Only a hub runs herder's WireGuard; it says it is one with its status.
        let view = machine.view();
        if view.connection != ConnectionState::Connected || view.hub.is_none() {
            continue;
        }
        let connection = machine.connections();
        {
            let mut asked = inner
                .wireguard_asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if asked.get(&machine.saved.host_id) == Some(&connection) {
                continue;
            }
            asked.insert(machine.saved.host_id.clone(), connection);
        }
        let (weak, machine) = (Arc::downgrade(inner), Arc::clone(machine));
        crate::rt::spawn(async move {
            let hub = machine.saved.host_id.clone();
            let offer = match once(&machine, CommandBody::GetRemoteAccess).await {
                Ok(CommandResult::RemoteAccess { remote_access }) => remote_access.wireguard,
                Err(Error::Rejected { info }) if info.code == ErrorCode::Unsupported => None,
                Ok(other) => return warn!(%hub, "get_remote_access was answered with {other:?}"),
                Err(err) => return debug!(%hub, "cannot ask the hub about its WireGuard: {err}"),
            };
            let Some(inner) = weak.upgrade() else { return };
            // The profile, not the machine, holds its enrollment as it is now.
            let saved = match profile::load(&inner.config_dir) {
                Ok(all) => all
                    .into_iter()
                    .find(|m| m.host_id == hub)
                    .and_then(|m| m.wireguard),
                Err(err) => return warn!("reading the profile: {err}"),
            };
            drop(inner);
            let enrollment = match offer {
                // Enrolled already, with the endpoint the hub gives now.
                Some(offer)
                    if offer.enrolled
                        && saved.as_ref().is_some_and(|s| s.endpoint == offer.endpoint) =>
                {
                    return;
                }
                Some(_) => match enroll_hub_wireguard(&machine).await {
                    Ok(enrollment) => Some(enrollment),
                    Err(err) => {
                        return warn!(%hub, "cannot enroll with the hub's WireGuard: {err}");
                    }
                },
                None if saved.is_none() => return,
                None => None,
            };
            let Some(inner) = weak.upgrade() else { return };
            let mut machines = inner.lock();
            let kept = inner.update(&mut machines, |all| {
                let machine = saved_mut(all, &hub)?;
                machine.addresses.retain(|address| {
                    !matches!(address::wireguard(address), Some((tunnel, _)) if tunnel == wireguard::HUB)
                });
                if let Some(enrollment) = &enrollment {
                    let route = address::through_tunnel(wireguard::HUB, &enrollment.hub_address);
                    address::insert_ranked(&mut machine.addresses, route);
                }
                machine.wireguard = enrollment;
                let kept = machine.addresses.clone();
                machine.routes.keep(&kept);
                machine.headers.retain(|address, _| kept.contains(address));
                Ok(())
            });
            if let Err(err) = kept {
                warn!(%hub, "saving this device's enrollment with the hub's WireGuard: {err}");
            }
        });
    }
}

/// Enrolls a WireGuard key made now with the hub `machine`: the enrollment, its private key
/// in it.
async fn enroll_hub_wireguard(machine: &Supervisor) -> Result<profile::HubEnrollment, Error> {
    let (private_key, public_key) =
        wireguard::generate_key().map_err(|message| Error::Local { message })?;
    let body = CommandBody::EnrollWireGuard { public_key };
    match once(machine, body).await? {
        CommandResult::WireGuardEnrolled { enrollment } => Ok(profile::HubEnrollment {
            private_key,
            hub_public_key: enrollment.hub_public_key,
            endpoint: enrollment.endpoint,
            address: enrollment.address,
            hub_address: enrollment.hub_address,
        }),
        other => Err(Error::Local {
            message: format!("the hub answered enroll_wireguard with {other:?}"),
        }),
    }
}

/// Tells each connected hub where to push this device's notifications ([`Client::set_push`])
/// when it was not told yet on this connection, or was told something else. A hub that never
/// heard of a registration is not told there is none. A failure is logged and left until the
/// next connection; an older hub that does not push refuses it as unknown.
fn keep_push(inner: &Arc<Inner>, machines: &[Arc<Supervisor>]) {
    let push = inner
        .push
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    for machine in machines {
        // Only a hub pushes; it says it is one with its status.
        let view = machine.view();
        if view.connection != ConnectionState::Connected || view.hub.is_none() {
            continue;
        }
        let connection = machine.connections();
        {
            let mut sent = inner
                .push_sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let due = match sent.get(&machine.saved.host_id) {
                None => push.is_some(),
                Some((on, told)) => *told != push || (*on != connection && push.is_some()),
            };
            if !due {
                continue;
            }
            sent.insert(machine.saved.host_id.clone(), (connection, push.clone()));
        }
        let body = match push.clone() {
            Some(registration) => CommandBody::RegisterPush { registration },
            None => CommandBody::UnregisterPush,
        };
        let machine = Arc::clone(machine);
        crate::rt::spawn(async move {
            if let Err(err) = once(&machine, body).await {
                warn!(hub = %machine.saved.host_id, "cannot register for push notifications: {err}");
            }
        });
    }
}

/// The saved machine `host_id` among `all`.
fn saved_mut<'a>(
    all: &'a mut [SavedMachine],
    host_id: &HostId,
) -> Result<&'a mut SavedMachine, Error> {
    all.iter_mut()
        .find(|m| m.host_id == *host_id)
        .ok_or_else(|| Error::UnknownMachine {
            host_id: host_id.clone(),
        })
}

/// The supervisor of `host_id` among `machines`.
fn find(machines: &[Arc<Supervisor>], host_id: &HostId) -> Result<Arc<Supervisor>, Error> {
    machines
        .iter()
        .find(|machine| machine.saved.host_id == *host_id)
        .cloned()
        .ok_or_else(|| Error::UnknownMachine {
            host_id: host_id.clone(),
        })
}

/// A stream of [`SessionUpdate`]s for one session; dropping it unsubscribes.
pub struct SessionSubscription(Subscription);

impl SessionSubscription {
    /// The next update: the first as soon as the machine's offline cache is read, then once
    /// something changed, coalescing whatever changed meanwhile. `None` once the client or the machine stops.
    pub async fn next(&self) -> Option<SessionUpdate> {
        self.0.next().await
    }
}

/// Change notifications for [`Client::machines`]; see [`Client::changes`].
pub struct Changes {
    changed: tokio::sync::Mutex<watch::Receiver<u64>>,
    stop: CancellationToken,
}

impl Changes {
    /// Waits until the machines changed since the previous call (or since [`Client::changes`]),
    /// coalescing every change meanwhile: `true` then, `false` once the client stops.
    pub async fn next(&self) -> bool {
        let mut changed = self.changed.lock().await;
        tokio::select! {
            () = self.stop.cancelled() => false,
            changed = changed.changed() => changed.is_ok(),
        }
    }
}

/// A fresh command id.
/// A machine at `hosts` with certificate `fingerprint` to pair or sign in with, under a new
/// device key; its host id and name come from its hello.
pub(crate) fn unsaved(
    hosts: &[String],
    fingerprint: &str,
) -> Result<(SavedMachine, DeviceKey), String> {
    let normalized = hosts
        .iter()
        .map(|host| address::normalize(host))
        .collect::<Result<Vec<_>, _>>()?;
    let device = DeviceKey::generate().map_err(|err| format!("{err:#}"))?;
    let saved = SavedMachine {
        host_id: HostId::new(""),
        name: String::new(),
        addresses: address::default_order(normalized),
        fingerprint: fingerprint.to_ascii_lowercase(),
        advertised: Vec::new(),
        headers: Default::default(),
        routes: Default::default(),
        wireguard: None,
        device_key: device.to_pem().to_owned(),
        relay_grant: None,
    };
    Ok((saved, device))
}

/// Sends `body` to `machine` once and returns the daemon's answer.
async fn once(machine: &Supervisor, body: CommandBody) -> Result<CommandResult, Error> {
    let command = Command {
        id: new_command_id(),
        body,
        trace: None,
    };
    machine
        .send(command)
        .await?
        .map_err(|info| Error::Rejected { info })
}

/// A fresh passkey challenge from `machine`.
async fn challenge(machine: &Supervisor) -> Result<PasskeyChallenge, Error> {
    match once(machine, CommandBody::PasskeyChallenge).await? {
        CommandResult::PasskeyChallenge { challenge, .. } => Ok(challenge),
        other => Err(Error::Local {
            message: format!("the daemon answered a passkey challenge with {other:?}"),
        }),
    }
}

pub(crate) fn new_command_id() -> CommandId {
    CommandId::new(crate::rt::ulid().to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::sync::mpsc;

    use herder_protocol::{
        AccountId, Event, EventBody, HostId, SessionHead, SessionStatus, Timestamp,
    };

    use super::*;
    use crate::offline::Cached;

    fn shared(
        name: &str,
        fingerprint: &str,
        hub: bool,
        connected: bool,
        listed: Option<i64>,
    ) -> Shared {
        Shared {
            machine: FleetMachine {
                name: Some(name.to_owned()),
                ..FleetMachine::at(vec![format!("{name}:7878")], fingerprint.to_owned())
            },
            hub,
            live: connected,
            connected,
            listed: listed.map(|secs| Timestamp::from_second(secs).unwrap()),
        }
    }

    fn names(machines: &[FleetMachine]) -> Vec<&str> {
        machines.iter().filter_map(|m| m.name.as_deref()).collect()
    }

    /// The hub comes first, even when it gave no pass; a machine the hub forgot, this device's
    /// own reinstalled machine's old self, and a second copy of one machine are left out; the
    /// offline ones go last, the one heard from longest ago at the end.
    #[test]
    fn share_puts_the_hub_first_and_leaves_out_stale_machines() {
        let order = shared_order(
            vec![
                shared("old", "f1", false, false, Some(1_000)),
                shared("draugelis", "f2", false, true, Some(9_000)),
                shared("forgotten", "f3", false, false, None),
                shared("hub", "f4", true, false, None),
                shared("draugelis", "f5", false, false, Some(2_000)),
                shared("same-cert", "f2", false, true, Some(9_000)),
                shared("recent", "f6", false, false, Some(5_000)),
            ],
            true,
        );
        assert_eq!(names(&order), ["hub · Hub", "draugelis", "recent", "old"]);
    }

    /// A hub installed next to a daemon is named as a hub, an older one by its machine's name
    /// alone too, and listed under its machine; the hub with the pass stays first.
    #[test]
    fn share_lists_a_machines_hub_under_it_by_a_name_of_its_own() {
        let mut home = shared("home", "f1", true, true, None);
        home.machine.pass = Some(herder_protocol::SignInPass {
            wireguard: None,
            relay: None,
        });
        let order = shared_order(
            vec![
                home,
                shared("draugelis", "f2", true, true, None),
                shared("devbox", "f3", false, true, Some(9_000)),
                shared("draugelis", "f4", false, true, Some(5_000)),
                shared("devbox · Hub", "f5", true, true, None),
            ],
            false,
        );
        assert_eq!(
            names(&order),
            [
                "home · Hub",
                "devbox",
                "devbox · Hub",
                "draugelis",
                "draugelis · Hub"
            ]
        );
    }

    /// Every hub reads the same: one by the name of a machine, as an older one installed next
    /// to its daemon, one on a box of its own, and one that names itself a hub already.
    #[test]
    fn every_hub_is_named_as_a_hub() {
        let hub = |id: &str, name: &str| {
            let mut hub = crate::catalog::tests::machine(id, name, &[], &[]);
            hub.hosts = vec![FleetHost {
                host_id: HostId::new("draugelis"),
                host_name: "draugelis".to_owned(),
                online: true,
                last_seen: Timestamp::from_second(1).unwrap(),
                usage: None,
                relay: false,
                fingerprint: None,
                addresses: Vec::new(),
            }];
            hub
        };
        let mut machines = vec![
            crate::catalog::tests::machine("draugelis", "draugelis", &[], &[]),
            hub("draugelis-hub", "draugelis"),
            hub("vault", "herder-vault-0"),
            hub("studio", "studio · Hub"),
        ];
        name_hubs(&mut machines);
        let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "draugelis",
                "draugelis · Hub",
                "herder-vault-0 · Hub",
                "studio · Hub"
            ]
        );
    }

    /// Without a hub listing hosts, nothing is left out for being unlisted.
    #[test]
    fn share_keeps_unlisted_machines_without_a_hub() {
        let order = shared_order(vec![shared("devbox", "f1", false, false, None)], false);
        assert_eq!(names(&order), ["devbox"]);
    }

    /// Opening a client never waits for the offline cache, however long it takes to read: here
    /// it is a FIFO, which blocks its reader until something writes it. Once written, the
    /// machine shows it and a subscription's first update carries it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opening_does_not_wait_for_the_offline_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let host_id = HostId::new("host");
        let machine = SavedMachine {
            host_id: host_id.clone(),
            name: "laptop".to_owned(),
            // Nothing listens on port 1.
            addresses: vec!["127.0.0.1:1".to_owned()],
            fingerprint: "00".repeat(32),
            advertised: Vec::new(),
            headers: Default::default(),
            routes: Default::default(),
            wireguard: None,
            device_key: DeviceKey::generate().unwrap().to_pem().to_owned(),
            relay_grant: None,
        };
        profile::save(tmp.path(), &[machine]).unwrap();
        let cache = offline::path(tmp.path(), &host_id);
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(&cache)
                .status()
                .unwrap()
                .success()
        );

        // On a thread of its own, so an open that waits fails the test rather than hangs it.
        let (opened, open) = mpsc::channel();
        let config = tmp.path().display().to_string();
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let _entered = runtime.enter();
            let _ = opened.send(Client::open(config, "herder-test/0".into()));
        });
        let client = open
            .recv_timeout(Duration::from_secs(5))
            .expect("opening waited for the offline cache")
            .unwrap();
        let machine = &client.machines()[0];
        assert_eq!(machine.connection, ConnectionState::Connecting);
        assert!(machine.sessions.is_empty());

        let session_id = SessionId::new("s");
        let sub = client
            .subscribe_session(host_id, session_id.clone())
            .unwrap();
        let first = tokio::spawn(async move { sub.next().await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !first.is_finished(),
            "the first update came before the cache"
        );

        let cached = Cached {
            role: Some(Role::Owner),
            sessions: vec![SessionHead {
                session_id: session_id.clone(),
                host_id: None,
                head_seq: 1,
                status: SessionStatus::Idle,
                parent: None,
                parent_host: None,
                task: None,
                title: None,
                summary: None,
                project_id: None,
                account_id: AccountId::new("a"),
                children_need_you: 0,
                queue: Vec::new(),
                threads: Vec::new(),
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            }],
            logs: vec![vec![Event {
                session_id,
                seq: 1,
                at: Timestamp::UNIX_EPOCH,
                by: None,
                body: EventBody::SessionStatusChanged {
                    retry_at: None,
                    status: SessionStatus::Idle,
                },
            }]],
            ..Cached::default()
        };
        let json = serde_json::to_vec(&cached).unwrap();
        tokio::task::spawn_blocking(move || fs::write(cache, json))
            .await
            .unwrap()
            .unwrap();

        let first = tokio::time::timeout(Duration::from_secs(5), first)
            .await
            .expect("the cache never came")
            .unwrap()
            .unwrap();
        assert_eq!(first.events, cached.logs[0]);
        let machine = &client.machines()[0];
        assert_eq!(machine.sessions, cached.sessions);
        assert_eq!(machine.role, Some(Role::Owner));
    }
}
