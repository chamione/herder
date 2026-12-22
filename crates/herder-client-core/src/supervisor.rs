//! One task per machine owns its connection: it connects, resumes every wanted session from the
//! cache's cursor, feeds what the daemon sends into the cache, dispatches commands, and on any
//! failure waits out a capped, jittered exponential backoff before trying again.
//!
//! A machine every attempt at which has failed for [`AWAY_AFTER`] is away, as a hub left at
//! home is from a laptop that travels: the backoff's cap grows from [`BACKOFF_CAP`] to
//! [`AWAY_CAP`], since each attempt there may wait out a whole connect timeout on an address
//! that is not on this network. A wake (which a network change sends), a reconnect asked for,
//! new addresses or a command for the machine try it again at once. Within one attempt, an
//! address this device may not send to at all (a sandbox that forbids the socket) is not
//! dialled again while the others are still out.
//!
//! While the app is in the background ([`Supervisor::suspend`]) the task keeps a connection
//! that is up but neither probes it nor replaces or retries one it loses. Back in the foreground ([`Supervisor::wake`]) it
//! reconnects at once, and checks a connection that is up before trusting it: one silent for
//! longer than a running task would have let it be (a suspension the OS may have killed it
//! in, unnoticed) is replaced right away, any other is pinged and replaced if the daemon
//! shows no sign of life within its silence limit.
//!
//! An app wakes the task on every network change too. A wake that finds it connecting races
//! the addresses again beside the race under way, which may be stuck on the network there
//! was before, or about to succeed: neither waits for the other.
//!
//! A connection that works carries on where it is: the route is picked again only when a
//! connection is lost, and on a wake, which moves a connection through a hub to an address
//! before the hub's that answers. Neither a timer nor new addresses move it mid-use.
//!
//! However many addresses and races there are, one connection says hello: the daemon lists
//! everything and replays every session wanted for each hello it takes, so an address that
//! lost the race is dropped before it said one.
//!
//! A connection that ends sooner than [`STEADY`] after it was made did not work. The first
//! such is replaced as any other; from the second in a row on, the task waits longer before
//! each next one, as it does between failed attempts: on a network that lets a connection be
//! made and then carries nothing, connecting over and over only adds to what it has to carry.
//! A wake still connects at once, and going to the background starts the count afresh.
//!
//! A connection the task gives up tells the daemon why as it closes, so the daemon's log
//! shows what a client that keeps reconnecting saw.
//!
//! A connection is pinged as soon as it is up and every [`PING_INTERVAL`] after, or less
//! often once idle ([`ping_interval`]); each ping carries a fresh payload, so its pong gives
//! the round trip, and a ping still unanswered when the next one is due counts as a missed
//! pong and is not followed by another. A connection whose daemon shows no sign of life
//! within its silence limit of a ping may be dead. What the user asks of a connection, a
//! command or a session, probes it as a wake does: a dead one is found a silence limit after
//! it is asked, not only at its next ping.
//!
//! A connection that may be dead is not torn down: on a bad link one that stalls for seconds
//! is still there after, and the one that replaced it had to be made, greeted and caught up
//! over the same link, to stall in turn. A new connection is raced beside it (make before
//! break), and the old one carries on until the new one has said hello: then the new one takes
//! over, and every command still unanswered is resent on it with its id, which the daemon
//! applies once. If the old one shows life first the race is dropped. While the race goes
//! on for longer than [`QUIET`], the machine shows it is connecting; a race that fails is
//! tried again after a backoff, the old connection kept all the while. Only a connection that
//! ends, or is given up for a reason of the client's, is replaced the way it was before.
//!
//! The silence limit follows the round trips the connection's pongs measured: a few of the
//! slowest recent ones, never less than [`SILENCE_FLOOR`], what a good link is held to, nor
//! more than [`SILENCE_CAP`], so that a link whose radio takes seconds to wake or whose
//! buffers hold seconds of other traffic is not taken for dead, and a dead one is still
//! found within a bound.
//!
//! A lost connection is ridden out: for [`QUIET`] the machine still shows as connected, with
//! what its connection brought, while the task reconnects. A connection made within that
//! time takes over unseen, and what the one before brought of the live values (resources,
//! skills, a hub's status, approvals) is held until the new one has sent its own. Only a
//! connection still lost after [`QUIET`] shows as lost.
//!
//! A sign of life is anything that only a daemon that is there brings about ([`Watched`]),
//! not just the pong: a connection busy with a long replay or a large upload, whose pong
//! waits behind megabytes, is as alive as an idle one. What the connection sends is written
//! beside its reading, so a write the network is slow to take, or never takes, holds up
//! neither what the daemon sends nor these checks.
//!
//! Terminal attachments belong to a connection on the daemon, so the task re-attaches every
//! terminal this client holds a stream for on each new connection, with fresh command ids (a
//! resent id would be answered from the daemon's memory without attaching anything).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{self, Poll};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, FuturesUnordered, SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use herder_protocol::{
    ApprovalRequest, ClientHello, ClientMessage, Command, CommandBody, CommandId, CommandResult,
    Cursor, ErrorInfo, FailoverSettings, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, PasskeyAssertion,
    PasskeyChallenge, PasskeyCreation, PersonId, Project, Role, ServerHello, ServerMessage,
    SessionId, TerminalId, Timestamp, UserId, bind_passkey_challenge, deflate,
};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
#[cfg(not(target_arch = "wasm32"))]
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, warn};

use crate::address;
use crate::auth::{DeviceKey, client_config};
use crate::cache::SessionLog;
use crate::demo::{self, DemoAnswer, DemoMachine};
use crate::offline::{self, Cached};
use crate::profile::{Routes, SavedMachine};
use crate::relay::{FrontDoors, Via};
use crate::rt::time::Instant;
use crate::terminal::{TerminalEvent, TerminalStream};
use crate::tunnel::{self, Io};
use crate::wireguard::Tunnels;
use crate::{
    ConnectionQuality, ConnectionState, Error, FrontDoor, Machine, SessionUpdate, front_door,
    new_command_id,
};

/// Time one address gets for TCP, TLS and the WebSocket upgrade.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages of these sizes go to the daemon compressed, when it reads compressed ones. A
/// smaller one gains little. A larger one is mostly attached images, which shrink little
/// beyond base64's quarter, and would go out only once compressed: on a phone that holds an
/// upload back, and nothing moving meanwhile looks like a dead connection.
const DEFLATED: std::ops::Range<usize> = 512..(1 << 20);

/// Most bytes a compressed frame from the daemon may inflate to, as much as the WebSocket reads
/// of one uncompressed message.
const INFLATE_LIMIT: usize = 64 << 20;

/// Time a daemon that was reached gets to answer a hello, which it does at once: a round trip,
/// which on a bad link takes seconds. The other addresses that were reached wait for it. Five
/// seconds dropped connections whose hello the daemon had taken, and begun to replay for, on
/// links whose round trips reached 10 s and more.
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);

/// Head start each address gets over the next one when connecting; one that fails sooner
/// starts the next at once.
const HEAD_START: Duration = Duration::from_millis(300);

/// How soon after one race of the addresses a wake may start another beside it: a burst of
/// wakes, as one network change sends, starts few.
const REDIAL_SPACING: Duration = Duration::from_secs(1);

/// First retry delay; each failed attempt doubles it, up to [`BACKOFF_CAP`].
const BACKOFF_BASE: Duration = Duration::from_millis(250);

/// Longest wait before an address that failed is dialled again within one race: one with no
/// route until the network comes up, as right after a wake, connects within this of it.
const RETRY_CAP: Duration = Duration::from_secs(1);

/// Longest wait between attempts, while a machine has been out of reach for less than
/// [`AWAY_AFTER`].
const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// How long every attempt at a machine has to fail before it counts as away, as a hub left
/// at home is from a laptop that travels: no outage the client rides out lasts this long.
const AWAY_AFTER: Duration = Duration::from_secs(180);

/// Longest wait between attempts at a machine that is away. A wake, a network change, a
/// reconnect asked for or anything the user asks of the machine tries it again at once.
const AWAY_CAP: Duration = Duration::from_secs(120);

/// How many of the latest round trips [`ConnectionQuality`] sums up.
const RECENT_PONGS: usize = 20;

/// How often a connection is pinged while the user uses it.
const PING_INTERVAL: Duration = Duration::from_secs(10);

/// How long the user asks nothing of a connection (a command, a subscription, terminal
/// input) and does not wake the app before it counts as idle.
const IDLE_AFTER: Duration = Duration::from_secs(60);

/// How often an idle connection is pinged, if its silence limit leaves room for it within
/// [`DEAD_LINK`]: each ping wakes a phone's radio, which then stays up for seconds, and a
/// carrier's NAT keeps a connection this quiet.
const IDLE_PING_INTERVAL: Duration = Duration::from_secs(25);

/// Least silence after a ping or a probe (which a wake and what the user asks for send) after
/// which a connection may be dead, though TCP has not noticed yet: a new one is raced beside
/// it, and it is kept until that one is up, or shows life again first. Any byte the daemon
/// sends or takes ends the silence. A link whose round trips take longer gets
/// [`SILENCE_ROUND_TRIPS`] of its slowest.
const SILENCE_FLOOR: Duration = Duration::from_secs(5);

/// How many of its slowest recent round trips a connection gets to show a sign of life: the
/// next may be slower, by a radio that went idle meanwhile or a lost packet sent again.
const SILENCE_ROUND_TRIPS: u32 = 3;

/// Most silence a connection is given, however slow its round trips were: a dead one is found
/// within this of a ping.
const SILENCE_CAP: Duration = Duration::from_secs(20);

/// Longest a dead link goes unnoticed by its pings, idle or not: an interval and the most
/// silence after it.
const DEAD_LINK: Duration = PING_INTERVAL.saturating_add(SILENCE_CAP);

/// How long a lost connection still shows as connected while it is being replaced: a drop
/// shorter than this is never seen.
const QUIET: Duration = Duration::from_secs(5);

/// How often a connection saves what changed to the offline cache.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

/// How long a connection has to last to count as one that worked.
const STEADY: Duration = Duration::from_secs(30);

/// Time a connection given up gets to tell the daemon why before its socket is dropped.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// Most bytes of the reason a close frame carries: a control frame holds 125, two of them
/// the close code.
const CLOSE_REASON_BYTES: usize = 123;

/// Whose turn it is to say hello, among every attempt under way to connect to one machine.
type Turn = Arc<tokio::sync::Mutex<()>>;

pub(crate) type Ws = WebSocketStream<TlsStream<Watched>>;

/// When a daemon last showed that it is there, as its stream saw it.
#[derive(Clone)]
struct Alive(Arc<Mutex<Instant>>);

impl Alive {
    fn mark(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn at(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A daemon's TCP stream that notes each sign that the daemon is there: bytes read from it,
/// and a write taken after one the socket refused, since a full socket takes more only once
/// the daemon acknowledged what it was sent. A write into a socket with room shows nothing:
/// the kernel takes it for a daemon that is long gone too.
pub(crate) struct Watched {
    tcp: Box<dyn Io>,
    alive: Alive,
    /// Whether the socket refused the last write.
    blocked: bool,
}

impl Watched {
    fn new(tcp: Box<dyn Io>) -> Self {
        Self {
            tcp,
            alive: Alive(Arc::new(Mutex::new(Instant::now()))),
            blocked: false,
        }
    }
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.tcp).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.alive.mark();
        }
        poll
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let poll = Pin::new(&mut self.tcp).poll_write(cx, buf);
        match &poll {
            Poll::Pending => self.blocked = true,
            Poll::Ready(Ok(_)) if self.blocked => {
                self.blocked = false;
                self.alive.mark();
            }
            Poll::Ready(_) => {}
        }
        poll
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

/// Answer to a command, as the daemon gave it.
type Answer = Result<CommandResult, ErrorInfo>;

/// What the client asks of a machine's supervisor.
enum Op {
    /// A session gained its first subscriber.
    Subscribe(SessionId),
    /// A session lost its last subscriber.
    Unsubscribe(SessionId),
    /// Send a command and report the daemon's answer.
    Command(Command, oneshot::Sender<Answer>),
    /// Open a terminal: a command whose answer registers a stream feeding `events`.
    Open(
        Command,
        oneshot::Sender<Answer>,
        mpsc::UnboundedSender<TerminalEvent>,
    ),
    /// A stream was added for this terminal; attach it, unless a new connection already did.
    Attach(TerminalId),
    /// Send a command once if connected, ignoring its answer: a terminal's input, resize or
    /// detach, or the sessions shown.
    Once(CommandBody),
    /// Report once the daemon sent everything it owes for what was sent before.
    Sync(oneshot::Sender<()>),
    /// The app went to the background: stop retrying until [`Op::Wake`].
    Suspend,
    /// The app is in the foreground: reconnect now, or probe the connection that is up.
    Wake,
    /// The machine's addresses changed: reconnect now, or move to one that comes first.
    Readdress,
    /// Drop the connection and race the addresses again now, in their order; report the
    /// address that answered, or why none did.
    Reconnect(oneshot::Sender<Result<String, String>>),
}

/// A machine's supervisor: the state its task maintains, and the handle the client drives it
/// through.
pub(crate) struct Supervisor {
    /// The machine as saved when the supervisor started; its name and addresses may have
    /// changed since ([`Supervisor::saved`]).
    pub(crate) saved: SavedMachine,
    state: Mutex<State>,
    /// Bumped whenever [`Supervisor::view`] would change.
    changed: Arc<watch::Sender<u64>>,
    ops: mpsc::UnboundedSender<Op>,
    pub(crate) stop: CancellationToken,
    /// The client's config dir, which holds the offline cache.
    config_dir: PathBuf,
    /// Names the client in daemon logs.
    client: String,
    /// Whether the client signs passkey assertions, as its hello says.
    passkey: bool,
    /// Held across each offline cache save, from taking the state to writing it.
    saving: Mutex<()>,
    /// Whether the offline cache was read into the state; it is, before the first connect.
    loaded: watch::Sender<bool>,
    /// For a machine of a demo, what the daemon answered to the commands recorded; such a
    /// supervisor has no task and sends nothing.
    demo: Option<Vec<DemoAnswer>>,
    /// The client's machines, among them the hub a `hub://` address goes through.
    machines: Weak<Mutex<Vec<Arc<Supervisor>>>>,
    /// The client's WireGuard tunnels; none for a demo machine.
    tunnels: Option<Arc<Tunnels>>,
    /// The tunnel addresses whose login proxy last turned the upgrade away to its login.
    front_doors: FrontDoors,
}

#[derive(Default)]
struct State {
    /// The machine's display name, once renamed.
    name: Option<String>,
    /// When the latest connection was made.
    made: Option<Instant>,
    /// Addresses in order of preference.
    addresses: Vec<String>,
    /// The headers each tunnel address sends on its upgrade.
    headers: tunnel::Headers,
    /// Which addresses the user pinned or disabled.
    routes: Routes,
    /// The machine's token for its Cloudflare relay, for a hub that has one.
    relay_grant: Option<herder_protocol::RelayGrant>,
    /// What the daemon's latest hello named, as saved ([`address::advertised`]), until the
    /// client follows it ([`Supervisor::take_advertised`]).
    advertised: Option<Vec<String>>,
    /// What the client last followed of what the daemon named.
    adopted: Vec<String>,
    /// The address the current connection uses.
    address: Option<String>,
    /// The address that answered last, which the next connection tries first: it most likely
    /// answers again, whatever became of the ones before it. A hub's route is not tried
    /// first, so that a connection that is lost goes home when home answers. Forgotten when
    /// the user orders the addresses or asks to reconnect, which both start from their order.
    answered: Option<String>,
    /// The connection as the machine shows it.
    connection: Option<ConnectionState>,
    /// Where the connection stands while the machine still shows the one just lost
    /// ([`QUIET`]); `None` when it shows the connection as it is.
    hidden: Option<ConnectionState>,
    quality: Quality,
    role: Option<Role>,
    user_id: Option<UserId>,
    person_id: Option<PersonId>,
    herder_version: Option<String>,
    sessions: Vec<herder_protocol::SessionHead>,
    hosts: Vec<herder_protocol::FleetHost>,
    projects: Vec<Project>,
    accounts: Vec<herder_protocol::Account>,
    failover: FailoverSettings,
    providers: Vec<herder_protocol::ProviderStatus>,
    needs: Vec<herder_protocol::HostNeed>,
    terminals: Vec<herder_protocol::Terminal>,
    /// The live values as the machine shows them.
    live: Live,
    /// On a connection that took over from a lost one unseen, the live values it sent so
    /// far: `live` still holds the ones before too, until the daemon has sent all of its own
    /// and these replace them.
    fresh: Option<Live>,
    logs: HashMap<SessionId, Log>,
    /// Subscribers per session; the daemon streams the sessions with at least one.
    wanted: HashMap<SessionId, usize>,
    /// The sessions the app shows, whose replays go first on each connection.
    shown: Vec<SessionId>,
    /// Terminals this client holds a stream for; each new connection re-attaches them.
    streams: HashMap<TerminalId, Attached>,
    /// Whether something the offline cache holds changed since the last save.
    dirty: bool,
}

/// What a daemon sends of its state now, which only a connection keeps current: each
/// connection brings its own, and none is cached.
#[derive(Clone, Default)]
struct Live {
    resources: Option<herder_protocol::HostResources>,
    session_usage: HashMap<SessionId, herder_protocol::SessionUsage>,
    hub: Option<herder_protocol::HubStatus>,
    skills: Option<herder_protocol::SkillsStatus>,
    session_skills: HashMap<SessionId, Vec<herder_protocol::SessionSkill>>,
    update: Option<herder_protocol::UpdateStage>,
    /// Requests of this person's devices without a passkey, open on the machine.
    approvals: Vec<ApprovalRequest>,
    /// A hub's sessions asked for on the best machine.
    placements: Vec<herder_protocol::Placement>,
}

impl Live {
    /// Takes in `message` if it carries a live value; `false` for any other.
    fn apply(&mut self, message: &ServerMessage) -> bool {
        match message {
            ServerMessage::HostResources(resources) => self.resources = Some(resources.clone()),
            ServerMessage::DaemonUpdate { stage } => self.update = Some(stage.clone()),
            ServerMessage::HubStatus(status) => self.hub = Some(status.clone()),
            ServerMessage::ApprovalRequest(request) => {
                self.approvals
                    .retain(|open| open.request_id != request.request_id);
                self.approvals.push(request.clone());
            }
            ServerMessage::ApprovalClosed { request_id } => {
                self.approvals.retain(|open| open.request_id != *request_id);
            }
            ServerMessage::SkillsStatus(status) => self.skills = Some(status.clone()),
            ServerMessage::Placements { placements } => self.placements = placements.clone(),
            ServerMessage::SessionSkills { session_id, skills } => {
                // The daemon sends a session's empty list once, then nothing until it changes.
                if skills.is_empty() {
                    self.session_skills.remove(session_id);
                } else {
                    self.session_skills
                        .insert(session_id.clone(), skills.clone());
                }
            }
            ServerMessage::SessionResources { session_id, usage } => {
                // The daemon sends a session's idle usage once, then nothing until it changes.
                if usage.processes == 0 && usage.containers.is_empty() {
                    self.session_usage.remove(session_id);
                } else {
                    self.session_usage.insert(session_id.clone(), usage.clone());
                }
            }
            _ => return false,
        }
        true
    }
}

impl State {
    /// A state holding what the offline cache had.
    fn cached(cached: Cached) -> Self {
        let logs = cached
            .logs
            .into_iter()
            .filter_map(|events| {
                let session_id = events.first()?.session_id.clone();
                let log = Log {
                    log: SessionLog::from_events(events),
                    changed: watch::Sender::new(0),
                };
                Some((session_id, log))
            })
            .collect();
        Self {
            role: cached.role,
            sessions: cached.sessions,
            hosts: cached.hosts,
            projects: cached.projects,
            accounts: cached.accounts,
            failover: cached.failover,
            providers: cached.providers,
            logs,
            ..Self::default()
        }
    }

    /// What the offline cache keeps of this state: the events of the [`offline::RECENT`]
    /// listed sessions with the newest latest event.
    fn to_cached(&self) -> Cached {
        let mut logs: Vec<&[herder_protocol::Event]> = self
            .sessions
            .iter()
            .filter_map(|head| self.logs.get(&head.session_id))
            .map(|log| log.log.events())
            .filter(|events| !events.is_empty())
            .collect();
        logs.sort_by_key(|events| std::cmp::Reverse(events.last().map(|event| event.at)));
        logs.truncate(offline::RECENT);
        Cached {
            role: self.role,
            sessions: self.sessions.clone(),
            hosts: self.hosts.clone(),
            projects: self.projects.clone(),
            accounts: self.accounts.clone(),
            failover: self.failover.clone(),
            providers: self.providers.clone(),
            logs: logs.into_iter().map(<[_]>::to_vec).collect(),
        }
    }
}

/// What [`ConnectionQuality`] is made of.
#[derive(Default)]
struct Quality {
    /// When the current connection was established.
    connected_since: Option<Timestamp>,
    /// Connections established so far.
    connections: u32,
    /// Round trips of the latest pongs on the current connection, oldest first.
    rtts: VecDeque<Duration>,
    missed_pongs: u32,
}

impl Quality {
    fn connected(&mut self) {
        self.connections = self.connections.saturating_add(1);
        self.connected_since = Some(Timestamp::now());
        self.rtts.clear();
    }

    fn disconnected(&mut self) {
        self.connected_since = None;
        self.rtts.clear();
    }

    fn pong(&mut self, rtt: Duration) {
        if self.rtts.len() == RECENT_PONGS {
            self.rtts.pop_front();
        }
        self.rtts.push_back(rtt);
    }

    /// How long the daemon may stay silent after a ping before the connection counts as dead.
    fn silence_limit(&self) -> Duration {
        let slowest = self.rtts.iter().max().copied().unwrap_or_default();
        (slowest * SILENCE_ROUND_TRIPS).clamp(SILENCE_FLOOR, SILENCE_CAP)
    }

    fn view(&self) -> ConnectionQuality {
        let ms = |rtt: Duration| u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX);
        let average = u32::try_from(self.rtts.len())
            .ok()
            .filter(|&count| count > 0)
            .map(|count| self.rtts.iter().sum::<Duration>() / count);
        ConnectionQuality {
            connected_since: self.connected_since,
            reconnects: self.connections.saturating_sub(1),
            last_rtt_ms: self.rtts.back().copied().map(ms),
            average_rtt_ms: average.map(ms),
            min_rtt_ms: self.rtts.iter().min().copied().map(ms),
            max_rtt_ms: self.rtts.iter().max().copied().map(ms),
            missed_pongs: self.missed_pongs,
        }
    }
}

/// A terminal with a [`TerminalStream`].
struct Attached {
    events: mpsc::UnboundedSender<TerminalEvent>,
    /// The latest size asked for, sent again after every re-attach.
    size: Option<(u16, u16)>,
    /// Whether an attach went out on some connection, so the next one is a re-attach.
    sent: bool,
    /// Answers the first attach, for [`Supervisor::attach_terminal`]; `None` once answered,
    /// and for a terminal this client opened.
    ready: Option<oneshot::Sender<Result<(), ErrorInfo>>>,
    /// Goes with the first attach, which the person this client acts as may need for it;
    /// later re-attaches need none.
    assertion: Option<Box<PasskeyAssertion>>,
}

struct Log {
    log: SessionLog,
    /// Bumped on every change to `log`.
    changed: watch::Sender<u64>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            log: SessionLog::default(),
            changed: watch::Sender::new(0),
        }
    }
}

impl Supervisor {
    /// Starts the task that keeps `saved` connected until `stop`. The task first reads what
    /// the offline cache in `config_dir` has for it, off the async runtime, and holds that
    /// until the daemon says otherwise.
    // Each is a separate piece of the client the task needs; a struct to hold them would be
    // built here and taken apart at once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        saved: SavedMachine,
        config_dir: PathBuf,
        client: String,
        passkey: bool,
        changed: Arc<watch::Sender<u64>>,
        stop: CancellationToken,
        machines: Weak<Mutex<Vec<Arc<Supervisor>>>>,
        tunnels: Arc<Tunnels>,
    ) -> Result<Arc<Self>, Error> {
        let device = DeviceKey::from_pem(&saved.device_key).map_err(|err| Error::Local {
            message: format!("the device key of {}: {err:#}", saved.name),
        })?;
        let (ops, queue) = mpsc::unbounded_channel();
        let state = State {
            addresses: saved.addresses.clone(),
            headers: saved.headers.clone(),
            routes: saved.routes.clone(),
            relay_grant: saved.relay_grant.clone(),
            adopted: saved.advertised.clone(),
            ..State::default()
        };
        let supervisor = Arc::new(Self {
            saved,
            state: Mutex::new(state),
            changed,
            ops,
            stop,
            config_dir,
            client,
            passkey,
            saving: Mutex::new(()),
            loaded: watch::Sender::new(false),
            demo: None,
            machines,
            tunnels: Some(tunnels),
            front_doors: FrontDoors::default(),
        });
        crate::rt::spawn(run(Arc::clone(&supervisor), device, queue));
        Ok(supervisor)
    }

    /// A supervisor for `recorded`, a machine of a demo: it holds what was recorded, shows as
    /// connected, and never connects.
    pub(crate) fn demo(
        recorded: DemoMachine,
        changed: Arc<watch::Sender<u64>>,
        stop: CancellationToken,
    ) -> Arc<Self> {
        let DemoMachine {
            machine,
            logs,
            answers,
        } = recorded;
        let logs = logs
            .into_iter()
            .filter_map(|events| {
                let session_id = events.first()?.session_id.clone();
                let log = Log {
                    log: SessionLog::from_events(events),
                    changed: watch::Sender::new(0),
                };
                Some((session_id, log))
            })
            .collect();
        let state = State {
            addresses: machine.addresses.clone(),
            address: machine.address,
            connection: Some(ConnectionState::Connected),
            role: machine.role,
            person_id: machine.person_id,
            herder_version: machine.herder_version,
            sessions: machine.sessions,
            hosts: machine.hosts,
            projects: machine.projects,
            accounts: machine.accounts,
            failover: machine.failover,
            providers: machine.providers,
            needs: machine.needs,
            terminals: machine.terminals,
            live: Live {
                resources: machine.resources,
                session_usage: machine.session_usage,
                hub: machine.hub,
                skills: machine.skills,
                session_skills: machine.session_skills,
                update: machine.update,
                approvals: machine.approvals,
                placements: machine.placements,
            },
            logs,
            ..State::default()
        };
        // Nothing reads the ops of a demo machine.
        let (ops, _) = mpsc::unbounded_channel();
        Arc::new(Self {
            saved: SavedMachine {
                host_id: machine.host_id,
                name: machine.name,
                addresses: machine.addresses,
                fingerprint: machine.fingerprint,
                advertised: Vec::new(),
                headers: Default::default(),
                routes: Default::default(),
                wireguard: None,
                device_key: String::new(),
                relay_grant: None,
            },
            state: Mutex::new(state),
            changed,
            ops,
            stop,
            config_dir: PathBuf::new(),
            client: String::new(),
            passkey: false,
            saving: Mutex::new(()),
            loaded: watch::Sender::new(true),
            demo: Some(answers),
            machines: Weak::new(),
            tunnels: None,
            front_doors: FrontDoors::default(),
        })
    }

    /// What a demo machine answers to `command`: what was recorded for it, else
    /// [`Error::Demo`]; a machine that is no demo's sends nothing either.
    pub(crate) fn demo_answer(&self, command: &CommandBody) -> Result<CommandResult, Error> {
        demo::answer(self.demo.as_deref().unwrap_or_default(), command)
    }

    /// Reads the offline cache on the blocking pool: it can hold many complete transcripts.
    async fn load(&self) -> State {
        let config_dir = self.config_dir.clone();
        let host_id = self.saved.host_id.clone();
        crate::rt::spawn_blocking(move || State::cached(offline::load(&config_dir, &host_id)))
            .await
            .unwrap_or_else(|err| {
                warn!(machine = %self.saved.name, "reading the offline cache: {err}");
                State::default()
            })
    }

    /// Takes in what the offline cache had. Nothing was connected yet, so the lists are the
    /// cache's; a session subscribed to meanwhile has an empty log, which the cached one
    /// replaces, waking its subscribers.
    fn restore(&self, cached: State) {
        let mut state = self.lock();
        state.role = cached.role;
        state.sessions = cached.sessions;
        state.hosts = cached.hosts;
        state.projects = cached.projects;
        state.accounts = cached.accounts;
        state.failover = cached.failover;
        state.providers = cached.providers;
        for (session_id, log) in cached.logs {
            match state.logs.entry(session_id) {
                Entry::Occupied(mut entry) => {
                    let held = entry.get_mut();
                    held.log = log.log;
                    held.changed.send_modify(|version| *version += 1);
                }
                Entry::Vacant(entry) => {
                    entry.insert(log);
                }
            }
        }
        drop(state);
        self.loaded.send_replace(true);
        self.notify();
    }

    /// Stops the task; subscriptions end.
    pub(crate) fn stop(&self) {
        self.stop.cancel();
    }

    /// The app went to the background: a lost connection is not retried until [`Self::wake`].
    pub(crate) fn suspend(&self) {
        let _ = self.ops.send(Op::Suspend);
    }

    /// The app is in the foreground, or its network changed: reconnects now if disconnected,
    /// races the addresses again if connecting, else probes the connection and replaces it
    /// if it is dead.
    pub(crate) fn wake(&self) {
        let _ = self.ops.send(Op::Wake);
    }

    /// Saves to the offline cache what changed since the last save. Blocks on the file system.
    pub(crate) fn save(&self) {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        // A forgotten machine's cache is gone and stays gone.
        if self.stop.is_cancelled() {
            return;
        }
        let cached = {
            let mut state = self.lock();
            if !state.dirty {
                return;
            }
            state.dirty = false;
            state.to_cached()
        };
        if let Err(error) = offline::save(&self.config_dir, &self.saved.host_id, &cached) {
            warn!(machine = %self.saved.name, "saving the offline cache: {error}");
            self.lock().dirty = true;
        }
    }

    /// Stops the task and deletes the machine's offline cache.
    pub(crate) fn forget(&self) {
        self.stop();
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        offline::remove(&self.config_dir, &self.saved.host_id);
    }

    /// The machine as it should be saved now.
    pub(crate) fn saved(&self) -> SavedMachine {
        let mut saved = self.saved.clone();
        let state = self.lock();
        if let Some(name) = &state.name {
            saved.name.clone_from(name);
        }
        saved.addresses.clone_from(&state.addresses);
        saved.headers.clone_from(&state.headers);
        saved.routes.clone_from(&state.routes);
        saved.relay_grant.clone_from(&state.relay_grant);
        saved
    }

    /// The machine's token for its Cloudflare relay, for a hub that gave this device one.
    pub(crate) fn relay_grant(&self) -> Option<herder_protocol::RelayGrant> {
        self.lock().relay_grant.clone()
    }

    /// Keeps `grant` as the machine's token for its Cloudflare relay.
    pub(crate) fn set_relay_grant(&self, grant: Option<herder_protocol::RelayGrant>) {
        self.lock().relay_grant = grant;
    }

    /// The route this machine's connection is on, else the one that answered last; a route
    /// through a hub aside. What a relay stream through this machine, a hub, dials first.
    pub(crate) fn route_in_use(&self) -> Option<String> {
        let state = self.lock();
        state
            .address
            .clone()
            .or_else(|| state.answered.clone())
            .filter(|address| address::hub(address).is_none())
    }

    /// Connects to `addresses`, in this order of preference, from now on.
    pub(crate) fn set_addresses(&self, addresses: Vec<String>) {
        let mut state = self.lock();
        state.addresses = addresses;
        state.answered = None;
        drop(state);
        self.notify();
        let _ = self.ops.send(Op::Readdress);
    }

    /// Drops the connection, if up, and races the addresses again at once, in their order:
    /// the address the new connection uses, or [`Error::Unreachable`] when none answered.
    pub(crate) async fn reconnect(&self) -> Result<String, Error> {
        if self.demo.is_some() {
            return Err(Error::Demo);
        }
        let (reply, done) = oneshot::channel();
        self.ops
            .send(Op::Reconnect(reply))
            .map_err(|_| Error::Closed)?;
        tokio::select! {
            () = self.stop.cancelled() => Err(Error::Closed),
            done = done => done
                .map_err(|_| Error::Closed)?
                .map_err(|message| Error::Unreachable { message }),
        }
    }

    /// Shows the machine as `name` from now on.
    pub(crate) fn rename(&self, name: String) {
        self.lock().name = Some(name);
        self.notify();
    }

    /// The set of this machine's tunnel addresses whose login proxy wants a sign-in, shared
    /// with routes that go through this machine.
    pub(crate) fn front_doors_set(&self) -> FrontDoors {
        Arc::clone(&self.front_doors)
    }

    /// The machine's tunnel addresses behind a login proxy, as `state` has them: those
    /// signed in to with a browser, and those whose proxy wants a sign-in.
    fn front_doors(&self, state: &State) -> Vec<FrontDoor> {
        let wanted = self
            .front_doors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let now = Timestamp::now();
        state
            .addresses
            .iter()
            .filter(|address| address::is_tunnel(address))
            .filter_map(|address| {
                let token = state
                    .headers
                    .get(address)
                    .and_then(|sent| sent.get(front_door::TOKEN_HEADER));
                let expires_at = token.and_then(|token| front_door::expires_at(token));
                let expired = token.is_some() && expires_at.is_none_or(|at| at <= now);
                let sign_in = wanted.contains(address) || expired;
                (token.is_some() || sign_in).then(|| FrontDoor {
                    address: address.clone(),
                    expires_at,
                    sign_in,
                })
            })
            .collect()
    }

    pub(crate) fn view(&self) -> Machine {
        let state = self.lock();
        Machine {
            host_id: self.saved.host_id.clone(),
            name: state
                .name
                .clone()
                .unwrap_or_else(|| self.saved.name.clone()),
            addresses: state.addresses.clone(),
            address: state.address.clone(),
            fingerprint: self.saved.fingerprint.clone(),
            connection: state
                .connection
                .clone()
                .unwrap_or(ConnectionState::Connecting),
            quality: state.quality.view(),
            role: state.role,
            user_id: state.user_id.clone(),
            person_id: state.person_id.clone(),
            herder_version: state.herder_version.clone(),
            sessions: state.sessions.clone(),
            hosts: state.hosts.clone(),
            projects: state.projects.clone(),
            accounts: state.accounts.clone(),
            failover: state.failover.clone(),
            providers: state.providers.clone(),
            needs: state.needs.clone(),
            terminals: state.terminals.clone(),
            resources: state.live.resources.clone(),
            session_usage: state.live.session_usage.clone(),
            hub: state.live.hub.clone(),
            skills: state.live.skills.clone(),
            session_skills: state.live.session_skills.clone(),
            update: state.live.update.clone(),
            approvals: state.live.approvals.clone(),
            placements: state.live.placements.clone(),
            address_headers: state
                .headers
                .iter()
                .map(|(address, sent)| (address.clone(), sent.keys().cloned().collect()))
                .collect(),
            front_doors: self.front_doors(&state),
            pinned_address: state.routes.pinned.clone(),
            disabled_addresses: state.routes.disabled.clone(),
        }
    }

    /// Which connection this is, counting from 1, and the skill library's repository as the
    /// daemon reported it on it; `None` unless connected as an owner to a daemon that sent its
    /// skills status.
    pub(crate) fn library(&self) -> Option<(u32, Option<String>)> {
        let state = self.lock();
        if state.connection != Some(ConnectionState::Connected) || state.role != Some(Role::Owner) {
            return None;
        }
        // On a connection that took over unseen, only what it sent itself: the status of
        // the connection before is no report of this one.
        let live = state.fresh.as_ref().unwrap_or(&state.live);
        let repo = live.skills.as_ref()?.repo.clone();
        Some((state.quality.connections, repo))
    }

    /// Which connection this is, counting from 1.
    pub(crate) fn connections(&self) -> u32 {
        self.lock().quality.connections
    }

    /// Waits until the machine is connected and the daemon sent everything it owes for what
    /// this client sent before the call: the lists that follow its hello and the replay of
    /// every subscription made before.
    pub(crate) async fn synced(&self) -> Result<(), Error> {
        if self.demo.is_some() {
            return Ok(());
        }
        let (reply, done) = oneshot::channel();
        self.ops.send(Op::Sync(reply)).map_err(|_| Error::Closed)?;
        tokio::select! {
            () = self.stop.cancelled() => Err(Error::Closed),
            done = done => done.map_err(|_| Error::Closed),
        }
    }

    /// Sends `command` once a connection is up, resending it with the same id after each
    /// reconnect until the daemon answers. Fails at once with `Local` for a command too large
    /// to send.
    pub(crate) async fn send(&self, command: Command) -> Result<Answer, Error> {
        self.send_measured(command).await.map(|(answer, _)| answer)
    }

    /// [`Self::send`], also saying how long the command waited for a connection and how long
    /// on it. A passkey challenge comes back bound to this connection, ready to sign
    /// ([`herder_protocol::bind_passkey_challenge`]).
    pub(crate) async fn send_measured(&self, command: Command) -> Result<(Answer, Sent), Error> {
        if self.demo.is_some() {
            let answer = self.demo_answer(&command.body)?;
            return Ok((Ok(answer), Sent::default()));
        }
        if let Some(error) = too_large(&command) {
            return Err(error);
        }
        let asked = Instant::now();
        let connections = self.lock().quality.connections;
        let (reply, answer) = oneshot::channel();
        self.ops
            .send(Op::Command(command, reply))
            .map_err(|_| Error::Closed)?;
        let mut answer = tokio::select! {
            () = self.stop.cancelled() => Err(Error::Closed),
            answer = answer => answer.map_err(|_| Error::Closed),
        }?;
        if let Ok(CommandResult::PasskeyChallenge { challenge, .. }) = &mut answer {
            let device =
                DeviceKey::from_pem(&self.saved.device_key).map_err(|err| Error::Local {
                    message: format!("the device key of {}: {err:#}", self.saved.name),
                })?;
            challenge.challenge = bind_passkey_challenge(
                &challenge.challenge,
                &self.saved.fingerprint,
                &device.fingerprint(),
            );
        }
        let answered = Instant::now();
        let (made, now) = {
            let state = self.lock();
            (state.made, state.quality.connections)
        };
        // A command is written as soon as it is asked on a connection that is up, else as
        // soon as the next one is: the connection that answered it, made since or before.
        let written = made.map_or(asked, |made| made.max(asked)).min(answered);
        let sent = Sent {
            queued: written - asked,
            wire: answered - written,
            reconnected: now != connections,
        };
        Ok((answer, sent))
    }

    /// Sends `body`, an `open_terminal`, `add_account` or `log_in_account`, and streams the
    /// terminal it opens, once a connection is up. An open lost to a dropped connection is
    /// resent with the same id, so it opens one terminal.
    pub(crate) async fn open_terminal(
        self: &Arc<Self>,
        body: CommandBody,
    ) -> Result<TerminalStream, Error> {
        if self.demo.is_some() {
            return Err(Error::Demo);
        }
        let (events, receiver) = mpsc::unbounded_channel();
        let (reply, answer) = oneshot::channel();
        let command = Command {
            id: new_command_id(),
            body,
            trace: None,
        };
        if let Some(error) = too_large(&command) {
            return Err(error);
        }
        self.ops
            .send(Op::Open(command, reply, events))
            .map_err(|_| Error::Closed)?;
        let answer = tokio::select! {
            () = self.stop.cancelled() => return Err(Error::Closed),
            answer = answer => answer.map_err(|_| Error::Closed)?,
        };
        match answer.map_err(|info| Error::Rejected { info })? {
            CommandResult::TerminalOpened { terminal_id } => Ok(TerminalStream {
                supervisor: Arc::clone(self),
                terminal_id,
                events: tokio::sync::Mutex::new(receiver),
            }),
            other => Err(Error::Local {
                message: format!("the daemon answered a terminal open with {other:?}"),
            }),
        }
    }

    /// Attaches to `terminal_id` and streams it, once a connection is up; one stream per
    /// terminal per client. `assertion` goes with the first attach.
    pub(crate) async fn attach_terminal(
        self: &Arc<Self>,
        terminal_id: TerminalId,
        assertion: Option<Box<PasskeyAssertion>>,
    ) -> Result<TerminalStream, Error> {
        if self.demo.is_some() {
            return Err(Error::Demo);
        }
        let (events, receiver) = mpsc::unbounded_channel();
        let (ready, answer) = oneshot::channel();
        {
            let mut state = self.lock();
            if state.streams.contains_key(&terminal_id) {
                return Err(Error::Local {
                    message: format!("terminal {terminal_id} is already attached on this client"),
                });
            }
            let attached = Attached {
                events,
                size: None,
                sent: false,
                ready: Some(ready),
                assertion,
            };
            state.streams.insert(terminal_id.clone(), attached);
        }
        // Dropped on failure, which forgets the stream and detaches.
        let stream = TerminalStream {
            supervisor: Arc::clone(self),
            terminal_id: terminal_id.clone(),
            events: tokio::sync::Mutex::new(receiver),
        };
        self.ops
            .send(Op::Attach(terminal_id))
            .map_err(|_| Error::Closed)?;
        tokio::select! {
            () = self.stop.cancelled() => Err(Error::Closed),
            answer = answer => answer.map_err(|_| Error::Closed)?.map_err(|info| Error::Rejected { info }),
        }?;
        Ok(stream)
    }

    /// Sends `body` for a streamed terminal if connected; see [`Op::Once`].
    pub(crate) fn terminal_once(&self, terminal_id: &TerminalId, body: CommandBody) {
        if self.lock().streams.contains_key(terminal_id) {
            let _ = self.ops.send(Op::Once(body));
        }
    }

    /// Remembers a streamed terminal's size and sends it if connected.
    pub(crate) fn terminal_resize(&self, terminal_id: &TerminalId, cols: u16, rows: u16) {
        let mut state = self.lock();
        let Some(attached) = state.streams.get_mut(terminal_id) else {
            return;
        };
        attached.size = Some((cols, rows));
        let _ = self.ops.send(Op::Once(CommandBody::ResizeTerminal {
            terminal_id: terminal_id.clone(),
            cols,
            rows,
        }));
    }

    /// Forgets a terminal's stream and detaches from it, if it is still open.
    pub(crate) fn terminal_dropped(&self, terminal_id: &TerminalId) {
        if self.lock().streams.remove(terminal_id).is_some() {
            let _ = self.ops.send(Op::Once(CommandBody::DetachTerminal {
                terminal_id: terminal_id.clone(),
            }));
        }
    }

    /// The attach for each streamed terminal, and its latest size, on a new connection;
    /// streams attached on an earlier one are told their scrollback is coming again.
    fn reattach(&self, attaching: &mut HashMap<CommandId, TerminalId>) -> Vec<ClientMessage> {
        let mut state = self.lock();
        let mut messages = Vec::new();
        for (terminal_id, attached) in &mut state.streams {
            if attached.sent {
                let _ = attached.events.send(TerminalEvent::Reattached);
            }
            attached.sent = true;
            messages.push(attach(terminal_id, attached.assertion.take(), attaching));
            if let Some((cols, rows)) = attached.size {
                messages.push(once(CommandBody::ResizeTerminal {
                    terminal_id: terminal_id.clone(),
                    cols,
                    rows,
                }));
            }
        }
        messages
    }

    /// The attach for a stream just added, unless a new connection already sent one.
    fn first_attach(
        &self,
        terminal_id: &TerminalId,
        attaching: &mut HashMap<CommandId, TerminalId>,
    ) -> Option<ClientMessage> {
        let mut state = self.lock();
        let attached = state.streams.get_mut(terminal_id)?;
        if attached.sent {
            return None;
        }
        attached.sent = true;
        Some(attach(terminal_id, attached.assertion.take(), attaching))
    }

    /// Settles the daemon's answer to an attach: a refused one ends the stream.
    fn attach_answered(&self, terminal_id: &TerminalId, result: Result<(), ErrorInfo>) {
        let mut state = self.lock();
        match result {
            Ok(()) => {
                if let Some(ready) = state
                    .streams
                    .get_mut(terminal_id)
                    .and_then(|attached| attached.ready.take())
                {
                    let _ = ready.send(Ok(()));
                }
            }
            Err(error) => {
                let Some(mut attached) = state.streams.remove(terminal_id) else {
                    return;
                };
                match attached.ready.take() {
                    Some(ready) => {
                        let _ = ready.send(Err(error));
                    }
                    // The shell exited while this client was away; its exit code went with
                    // the old connection.
                    None => {
                        let _ = attached
                            .events
                            .send(TerminalEvent::Closed { exit_code: None });
                    }
                }
            }
        }
    }

    /// Registers the stream of a terminal this client opened, handing it what the terminal
    /// sent before the open was answered; `false` if the shell already exited.
    fn opened(
        &self,
        terminal_id: TerminalId,
        events: mpsc::UnboundedSender<TerminalEvent>,
        size: Option<(u16, u16)>,
        early: Vec<TerminalEvent>,
    ) -> bool {
        let mut closed = false;
        for event in early {
            closed |= matches!(event, TerminalEvent::Closed { .. });
            let _ = events.send(event);
        }
        if !closed {
            let attached = Attached {
                events,
                size,
                sent: true,
                ready: None,
                assertion: None,
            };
            self.lock().streams.insert(terminal_id, attached);
        }
        !closed
    }

    /// Routes a terminal's output or exit to its stream. Without one, it is kept in `early`
    /// while an open is in flight, as it may be the new terminal's.
    fn terminal_event(
        &self,
        terminal_id: TerminalId,
        event: TerminalEvent,
        early: &mut HashMap<TerminalId, Vec<TerminalEvent>>,
        opening: bool,
    ) {
        let mut state = self.lock();
        if let TerminalEvent::Closed { .. } = event {
            if let Some(mut attached) = state.streams.remove(&terminal_id) {
                // An attach still waiting for its answer hands out the stream, ended.
                if let Some(ready) = attached.ready.take() {
                    let _ = ready.send(Ok(()));
                }
                let _ = attached.events.send(event);
                return;
            }
        } else if let Some(attached) = state.streams.get(&terminal_id) {
            let _ = attached.events.send(event);
            return;
        }
        if opening {
            early.entry(terminal_id).or_default().push(event);
        }
    }

    /// Adds a subscriber to `session_id`: the change counter to watch, and the stop token.
    fn add_subscriber(&self, session_id: &SessionId) -> watch::Receiver<u64> {
        let mut state = self.lock();
        let count = state.wanted.entry(session_id.clone()).or_default();
        *count += 1;
        if *count == 1 {
            // A stopped supervisor no longer reads ops; its subscriptions end on `stop`.
            let _ = self.ops.send(Op::Subscribe(session_id.clone()));
        }
        state
            .logs
            .entry(session_id.clone())
            .or_default()
            .changed
            .subscribe()
    }

    fn remove_subscriber(&self, session_id: &SessionId) {
        let mut state = self.lock();
        let Some(count) = state.wanted.get_mut(session_id) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            state.wanted.remove(session_id);
            let _ = self.ops.send(Op::Unsubscribe(session_id.clone()));
        }
    }

    /// What a subscriber that holds events up to `after` has not seen yet.
    fn update(&self, session_id: &SessionId, after: herder_protocol::Seq) -> SessionUpdate {
        let state = self.lock();
        let log = state.logs.get(session_id).map(|log| &log.log);
        SessionUpdate {
            events: log.map(|log| log.events_after(after)).unwrap_or_default(),
            streaming: log.map(SessionLog::streaming).unwrap_or_default(),
        }
    }

    /// Where the connection stands now. While the machine still shows a connection just
    /// lost ([`Self::lost`]), only a new connection shows: it takes over unseen.
    fn set_connection(&self, connection: ConnectionState) {
        let mut state = self.lock();
        if connection == ConnectionState::Connected {
            // The live values of the connection before are shown until this one sent its own.
            if state.hidden.take().is_some() {
                state.fresh = Some(Live::default());
            }
            state.quality.connected();
        } else if state.hidden.is_some() {
            state.hidden = Some(connection);
            return;
        } else {
            // The live values go with the connection; a new one sends them afresh.
            state.live = Live::default();
            state.fresh = None;
            state.address = None;
            state.quality.disconnected();
        }
        state.connection = Some(connection);
        drop(state);
        self.notify();
    }

    /// The connection ended with `error`. The machine goes on showing it, and what it
    /// brought, until [`Self::reveal`] or a new connection.
    fn lost(&self, error: String) {
        self.lock().hidden = Some(ConnectionState::Disconnected { error });
    }

    /// The connection went silent and a new one is being raced beside it for longer than
    /// [`QUIET`] (`true`): the machine shows it is connecting, with what the connection
    /// brought, until it answers again (`false`) or the new one takes over.
    fn stalled(&self, stalled: bool) {
        let mut state = self.lock();
        if state.hidden.is_some() {
            return;
        }
        state.connection = Some(if stalled {
            ConnectionState::Connecting
        } else {
            ConnectionState::Connected
        });
        drop(state);
        self.notify();
    }

    /// Shows the connection as it is, if the machine still showed one that was lost.
    fn reveal(&self) {
        let hidden = self.lock().hidden.take();
        if let Some(connection) = hidden {
            self.set_connection(connection);
        }
    }

    /// The daemon sent every live value it has on this connection: what the machine still
    /// shows of the connection before goes.
    fn settled(&self) {
        let mut state = self.lock();
        if let Some(fresh) = state.fresh.take() {
            state.live = fresh;
            self.notify_after(state);
        }
    }

    /// Records a pong that came back `rtt` after its ping, and returns the connection's
    /// silence limit with it.
    fn pong(&self, rtt: Duration) -> Duration {
        let mut state = self.lock();
        state.quality.pong(rtt);
        let limit = state.quality.silence_limit();
        drop(state);
        self.notify();
        limit
    }

    /// Records a ping whose pong did not come back before the next ping was due.
    fn missed_pong(&self) {
        let mut state = self.lock();
        state.quality.missed_pongs = state.quality.missed_pongs.saturating_add(1);
        drop(state);
        self.notify();
    }

    fn notify(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    /// The machine's addresses in the order to dial them: the one that answered last, unless
    /// it is a hub's route, then the rest in their order; only the pinned one when the user
    /// pinned one, and none the user disabled.
    fn dial_order(&self) -> Vec<String> {
        let state = self.lock();
        let mut addresses = state.routes.dialled(&state.addresses);
        let answered = state.answered.as_ref();
        let answered = answered.filter(|address| address::hub(address).is_none());
        if let Some(index) = answered.and_then(|a| addresses.iter().position(|b| a == b)) {
            addresses[..=index].rotate_right(1);
        }
        addresses
    }

    /// How this machine's addresses are reached: where its `hub://` ones lead, and the
    /// headers its tunnels' want.
    fn via(&self) -> Via {
        let headers = self.lock().headers.clone();
        Via::new(
            self.saved.host_id.clone(),
            self.machines.clone(),
            headers,
            self.tunnels.clone(),
            Arc::clone(&self.front_doors),
        )
    }

    /// Dials as `routes` say from the next connection on; dials again at once if it is not
    /// connected, and drops a connection on an address it may no longer dial.
    pub(crate) fn set_routes(&self, routes: Routes) {
        self.lock().routes = routes;
        self.notify();
        let _ = self.ops.send(Op::Readdress);
    }

    /// Sends `headers` on the upgrades of this machine's tunnel addresses from the next
    /// connection on, and dials again at once if it is not connected.
    pub(crate) fn set_headers(&self, headers: tunnel::Headers) {
        self.lock().headers = headers;
        self.notify();
        let _ = self.ops.send(Op::Readdress);
    }

    /// Whether the current connection runs through a hub.
    fn through_hub(&self) -> bool {
        let state = self.lock();
        state
            .address
            .as_deref()
            .is_some_and(|address| address::hub(address).is_some())
    }

    /// What the daemon named in its latest hello, with the address the connection reached it
    /// at, once: `None` when no hello since named anything new to the client.
    pub(crate) fn take_advertised(&self) -> Option<(Vec<String>, Option<String>)> {
        let mut state = self.lock();
        let named = state.advertised.take()?;
        if named == state.adopted {
            return None;
        }
        state.adopted.clone_from(&named);
        Some((named, state.address.clone()))
    }

    /// Whether this machine is a hub, as telemetry says it: `hub` when it relays to other
    /// machines or another machine of the client goes through it, else `machine`.
    fn machine_kind(&self) -> &'static str {
        if !self.relays_to().is_empty() {
            return "hub";
        }
        let through_it = self.machines.upgrade().is_some_and(|machines| {
            // Every update leaves the list whole, so a poisoned list is consistent.
            let machines = machines.lock().unwrap_or_else(PoisonError::into_inner);
            machines
                .iter()
                .filter(|machine| machine.saved.host_id != self.saved.host_id)
                .any(|machine| {
                    machine.lock().addresses.iter().any(|address| {
                        address::hub(address).is_some_and(|hub| hub == self.saved.host_id)
                    })
                })
        });
        if through_it { "hub" } else { "machine" }
    }

    /// The hosts this machine, a hub, lists, while it is connected; `None` while it is not.
    pub(crate) fn listed_hosts(&self) -> Option<Vec<herder_protocol::FleetHost>> {
        let state = self.lock();
        let connected = matches!(state.connection, Some(ConnectionState::Connected));
        connected.then(|| state.hosts.clone())
    }

    /// Whether the daemon refused this device's key at the last connection: it signed the
    /// device out, or never knew it.
    pub(crate) fn refused(&self) -> bool {
        let state = self.lock();
        let shown = state.hidden.as_ref().or(state.connection.as_ref());
        matches!(shown, Some(ConnectionState::Disconnected { error }) if error.contains(NOT_SIGNED_IN))
    }

    /// The hosts this machine, a hub, says it relays clients to now.
    pub(crate) fn relays_to(&self) -> Vec<herder_protocol::HostId> {
        let state = self.lock();
        let relayed = state.hosts.iter().filter(|host| host.relay);
        relayed.map(|host| host.host_id.clone()).collect()
    }

    /// A connection to the first of the addresses before the current connection's that
    /// answers, which proves it reachable and is then dropped, before it said hello; `None`
    /// when the current connection uses the first address.
    fn better(&self) -> Option<BoxFuture<'static, Result<String, String>>> {
        let better = {
            let state = self.lock();
            let current = state.address.as_ref()?;
            let index = state.addresses.iter().position(|a| a == current)?;
            state.routes.dialled(&state.addresses[..index])
        };
        if better.is_empty() {
            return None;
        }
        // It loaded when the supervisor started.
        let device = DeviceKey::from_pem(&self.saved.device_key).ok()?;
        let fingerprint = self.saved.fingerprint.clone();
        let via = self.via();
        Some(Box::pin(async move {
            let config = client_config(&fingerprint, &device).map_err(|err| format!("{err:#}"))?;
            let connector = TlsConnector::from(Arc::new(config));
            let reaching = |address: String| {
                let (connector, via) = (connector.clone(), via.clone());
                async move { reach(&address, &connector, &via).await.map(drop) }
            };
            race(&better, reaching)
                .await
                .map(|((), address)| address)
                .map_err(|failed| failed.message)
        }))
    }

    /// Where each wanted session resumes, the sessions shown first.
    fn cursors(&self) -> Vec<Cursor> {
        let state = self.lock();
        let mut cursors: Vec<Cursor> = state
            .wanted
            .keys()
            .map(|session_id| cursor(&state, session_id))
            .collect();
        cursors.sort_by_key(|cursor| !state.shown.contains(&cursor.session_id));
        cursors
    }

    /// Says which sessions the app shows; the daemon is told at once if connected, and on
    /// each new connection.
    pub(crate) fn show(&self, session_ids: Vec<SessionId>) {
        let mut state = self.lock();
        if state.shown == session_ids {
            return;
        }
        state.shown.clone_from(&session_ids);
        drop(state);
        let _ = self
            .ops
            .send(Op::Once(CommandBody::ShowSessions { session_ids }));
    }

    /// What a new connection tells the daemon of the sessions shown, if any is.
    fn shown(&self) -> Option<ClientMessage> {
        let state = self.lock();
        (!state.shown.is_empty()).then(|| {
            once(CommandBody::ShowSessions {
                session_ids: state.shown.clone(),
            })
        })
    }

    /// Applies one daemon message to the state.
    fn apply(&self, message: ServerMessage) {
        let mut state = self.lock();
        if matches!(
            message,
            ServerMessage::Sessions { .. }
                | ServerMessage::Hosts { .. }
                | ServerMessage::Projects { .. }
                | ServerMessage::Accounts { .. }
                | ServerMessage::Providers { .. }
                | ServerMessage::Event(_)
        ) {
            state.dirty = true;
        }
        if let Some(fresh) = &mut state.fresh {
            fresh.apply(&message);
        }
        if state.live.apply(&message) {
            return self.notify_after(state);
        }
        let log = match message {
            ServerMessage::Sessions { sessions } => {
                state.sessions = sessions;
                return self.notify_after(state);
            }
            ServerMessage::Hosts { hosts } => {
                state.hosts = hosts;
                return self.notify_after(state);
            }
            ServerMessage::Projects { projects } => {
                state.projects = projects;
                return self.notify_after(state);
            }
            ServerMessage::Accounts { accounts, failover } => {
                state.accounts = accounts;
                state.failover = failover;
                return self.notify_after(state);
            }
            ServerMessage::Providers { providers, needs } => {
                state.providers = providers;
                state.needs = needs;
                return self.notify_after(state);
            }
            ServerMessage::Terminals { terminals } => {
                state.terminals = terminals;
                return self.notify_after(state);
            }
            ServerMessage::Event(event) => {
                let log = state.logs.entry(event.session_id.clone()).or_default();
                if !log.log.event(event) {
                    return;
                }
                log
            }
            ServerMessage::Snapshot { session_id, item } => {
                let log = state.logs.entry(session_id).or_default();
                log.log.snapshot(item);
                log
            }
            ServerMessage::Delta {
                session_id,
                item_id,
                text,
            } => {
                let Some(log) = state.logs.get_mut(&session_id) else {
                    return;
                };
                if !log.log.delta(&item_id, &text) {
                    return;
                }
                log
            }
            ServerMessage::Error { error, .. } => {
                let machine = &self.saved.name;
                return warn!(%machine, "the daemon reported an error: {}", error.message);
            }
            // Hellos, answers, syncs and terminal messages are handled by the connection, and
            // the live values were taken in above. Scheduled jobs are not shown yet.
            ServerMessage::Schedules { .. }
            | ServerMessage::Placements { .. }
            | ServerMessage::HostResources(_)
            | ServerMessage::DaemonUpdate { .. }
            | ServerMessage::HubStatus(_)
            | ServerMessage::ApprovalRequest(_)
            | ServerMessage::ApprovalClosed { .. }
            | ServerMessage::SkillsStatus(_)
            | ServerMessage::SessionSkills { .. }
            | ServerMessage::SessionResources { .. }
            | ServerMessage::Synced { .. }
            | ServerMessage::TerminalOutput { .. }
            | ServerMessage::TerminalClosed { .. }
            | ServerMessage::Hello(_)
            | ServerMessage::SignInChallenge { .. }
            | ServerMessage::LoginSeed { .. }
            | ServerMessage::LoginRequest { .. }
            | ServerMessage::CommandAccepted { .. }
            | ServerMessage::CommandRejected { .. }
            | ServerMessage::Unknown => return,
        };
        log.changed.send_modify(|version| *version += 1);
    }

    fn notify_after(&self, state: MutexGuard<'_, State>) {
        drop(state);
        self.notify();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every update is a single assignment or insert, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn cursor(state: &State, session_id: &SessionId) -> Cursor {
    Cursor {
        session_id: session_id.clone(),
        after_seq: state
            .logs
            .get(session_id)
            .map_or(0, |log| log.log.last_seq()),
    }
}

/// A stream of one session's updates; see [`crate::SessionSubscription`].
pub(crate) struct Subscription {
    supervisor: Arc<Supervisor>,
    session_id: SessionId,
    reader: tokio::sync::Mutex<Reader>,
}

struct Reader {
    changed: watch::Receiver<u64>,
    /// Seq of the latest event handed out.
    delivered: herder_protocol::Seq,
    first: bool,
}

impl Subscription {
    pub(crate) fn new(supervisor: Arc<Supervisor>, session_id: SessionId) -> Self {
        let changed = supervisor.add_subscriber(&session_id);
        Self {
            supervisor,
            session_id,
            reader: tokio::sync::Mutex::new(Reader {
                changed,
                delivered: 0,
                first: true,
            }),
        }
    }

    pub(crate) async fn next(&self) -> Option<SessionUpdate> {
        let mut reader = self.reader.lock().await;
        if reader.first {
            // The first update carries every cached event, so it waits for the cache.
            let mut loaded = self.supervisor.loaded.subscribe();
            tokio::select! {
                () = self.supervisor.stop.cancelled() => return None,
                loaded = loaded.wait_for(|loaded| *loaded) => {
                    loaded.ok()?;
                }
            }
            // Loading it woke the log's watchers; this update covers that.
            reader.changed.borrow_and_update();
        } else {
            tokio::select! {
                () = self.supervisor.stop.cancelled() => return None,
                changed = reader.changed.changed() => changed.ok()?,
            }
        }
        if self.supervisor.stop.is_cancelled() {
            return None;
        }
        reader.first = false;
        let update = self.supervisor.update(&self.session_id, reader.delivered);
        if let Some(last) = update.events.last() {
            reader.delivered = last.seq;
        }
        Some(update)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.supervisor.remove_subscriber(&self.session_id);
    }
}

/// How a command went to the daemon: how long it waited for a connection (`queued`), how long
/// on the connection that answered it (`wire`), and whether a new connection was made
/// meanwhile, to carry it or to resend it on.
#[derive(Clone, Copy, Default)]
pub(crate) struct Sent {
    pub(crate) queued: Duration,
    pub(crate) wire: Duration,
    pub(crate) reconnected: bool,
}

/// A command waiting for its answer, resent on every new connection until it gets one.
struct Pending {
    command: Command,
    reply: oneshot::Sender<Answer>,
    /// For a terminal open: where the new terminal's events go.
    open: Option<mpsc::UnboundedSender<TerminalEvent>>,
}

/// What the machine's task is asked, in the order asked.
struct Ops {
    asked: mpsc::UnboundedReceiver<Op>,
    /// What a connection attempt read and left for the connection, or for the wait for the
    /// next attempt.
    kept: VecDeque<Op>,
}

impl Ops {
    /// The next thing asked, or `None` once nobody can ask any more.
    async fn recv(&mut self) -> Option<Op> {
        match self.kept.pop_front() {
            Some(op) => Some(op),
            None => self.asked.recv().await,
        }
    }
}

/// Why a connection ended.
enum Ended {
    Stopped,
    Lost(String),
    /// It went silent, and the new connection raced beside it said hello: that one takes
    /// over.
    Replaced(String, Box<Connected>),
    /// Given up for a reason that says nothing of how the connection worked, as for an
    /// address that comes first or a suspension it was silent through; reconnect without a
    /// backoff.
    Dropped(String),
    /// The client asked for a new connection; reconnect without a backoff and report how
    /// that went.
    Reconnect(oneshot::Sender<Result<String, String>>),
}

impl Ended {
    /// Why the connection ended, as diagnostics say it; none when the client stopped.
    fn cause(&self) -> Option<&'static str> {
        match self {
            Self::Stopped => None,
            Self::Lost(_) => Some("lost"),
            Self::Replaced(..) => Some("dead"),
            Self::Dropped(_) => Some("dropped"),
            Self::Reconnect(_) => Some("asked"),
        }
    }

    /// What the daemon is told as the connection closes.
    fn said(&self) -> &str {
        match self {
            Self::Stopped => "the client stopped",
            Self::Lost(error) | Self::Replaced(error, _) | Self::Dropped(error) => error,
            Self::Reconnect(_) => "reconnecting, as asked",
        }
    }
}

/// How long to wait before the next connection, after one that was lost as the latest of
/// `flaps` in a row that ended young.
///
/// A connection that worked, and the first that did not, are replaced as fast as ever, after
/// the shortest backoff. From the second in a row on, the wait doubles from a second or two
/// up to [`BACKOFF_CAP`].
fn flap_wait(flaps: u32) -> Duration {
    match flaps {
        0 | 1 => backoff(0, BACKOFF_CAP),
        flaps => backoff(flaps.saturating_add(1), BACKOFF_CAP),
    }
}

/// A connection that said hello: the WebSocket, the daemon's hello, the address and how long
/// it took.
type Connected = (Ws, ServerHello, String, Timing);

async fn run(supervisor: Arc<Supervisor>, device: DeviceKey, ops: mpsc::UnboundedReceiver<Op>) {
    let mut ops = Ops {
        asked: ops,
        kept: VecDeque::new(),
    };
    let mut pending: Vec<Pending> = Vec::new();
    // Syncs waiting for their answer, by token, sent again on each new connection.
    let mut syncs: HashMap<String, oneshot::Sender<()>> = HashMap::new();
    // Reconnects asked for, answered once the next attempt connects or fails.
    let mut reconnects: Vec<oneshot::Sender<Result<String, String>>> = Vec::new();
    let mut attempt = 0;
    // Since when every attempt failed, counted afresh by whatever tries again at once.
    let mut failing: Option<Instant> = None;
    // Connections in a row that ended sooner than `STEADY` after they were made.
    let mut flaps: u32 = 0;
    let mut suspended = false;
    // Until when the machine shows a connection that was lost, once one was.
    let mut quiet: Option<Instant> = None;
    let saved = &supervisor.saved;
    let cached = tokio::select! {
        () = supervisor.stop.cancelled() => return,
        cached = supervisor.load() => cached,
    };
    supervisor.restore(cached);
    let device = &device;
    // One race of the machine's addresses, as they and the sessions wanted are now; of the
    // races that share `turn`, one connection says hello.
    let dial = |turn: &Turn| {
        let turn = Arc::clone(turn);
        let addresses = supervisor.dial_order();
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: supervisor.client.clone(),
            resume: supervisor.cursors(),
            pairing_code: None,
            sign_in: false,
            passkey: supervisor.passkey,
            deflate: true,
        };
        let via = supervisor.via();
        async move { connect(&addresses, &saved.fingerprint, device, hello, &turn, &via).await }
    };
    // A connection raced beside one that went silent, which takes over from it.
    let mut handed: Option<Box<Connected>> = None;
    'connection: loop {
        supervisor.set_connection(ConnectionState::Connecting);
        // Since when the client has been connecting, as the user sees it: from a wake out of
        // the background, if one came meanwhile, as the OS may have frozen the app before it.
        let mut connecting = Instant::now();
        let connected = if let Some(connected) = handed.take() {
            Ok(*connected)
        } else {
            // The races under way; the first connection any of them makes is taken.
            let mut races = FuturesUnordered::new();
            let turn = Turn::default();
            races.push(dial(&turn));
            let mut dialled = Instant::now();
            // When the next race starts, once one is asked for.
            let mut redial: Option<Instant> = None;
            loop {
                tokio::select! {
                    () = supervisor.stop.cancelled() => return,
                    () = until(quiet) => {
                        quiet = None;
                        supervisor.reveal();
                    }
                    Some(connected) = races.next() => match connected {
                        Ok(connected) => break Ok(connected),
                        Err(error) if races.is_empty() && redial.is_none() => break Err(error),
                        // Another race is under way, or about to start.
                        Err(_) => {}
                    },
                    () = async {
                        match redial {
                            Some(at) => crate::rt::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        races.push(dial(&turn));
                        dialled = Instant::now();
                        redial = None;
                    }
                    op = ops.asked.recv() => match op {
                        // The network may have changed under the races so far: they are
                        // left to end as they will, and the addresses raced again.
                        Some(Op::Wake) => {
                            if suspended {
                                connecting = Instant::now();
                            }
                            suspended = false;
                            attempt = 0;
                            failing = None;
                            redial = Some(dialled + REDIAL_SPACING);
                        }
                        Some(Op::Suspend) => {
                            suspended = true;
                            flaps = 0;
                        }
                        // What is raced changed: the races so far are dropped.
                        Some(Op::Readdress) => {
                            attempt = 0;
                            failing = None;
                            continue 'connection;
                        }
                        Some(Op::Reconnect(reply)) => {
                            reconnects.push(reply);
                            supervisor.lock().answered = None;
                            attempt = 0;
                            failing = None;
                            continue 'connection;
                        }
                        Some(op) => ops.kept.push_back(op),
                        None => return,
                    },
                }
            }
        };
        let failed = connected.is_err();
        let (error, wait) = match connected {
            Ok((ws, hello, address, timing)) => {
                attempt = 0;
                failing = None;
                let deflate = hello.deflate;
                let made = Instant::now();
                {
                    let mut state = supervisor.lock();
                    state.role = Some(hello.role);
                    state.user_id = Some(hello.user_id);
                    state.person_id = hello.person_id;
                    state.herder_version = hello.herder_version;
                    // A daemon that names nothing does not say, so nothing is followed.
                    if !hello.addresses.is_empty() {
                        state.advertised = Some(address::advertised(&hello.addresses));
                    }
                    state.address = Some(address.clone());
                    state.answered = Some(address.clone());
                    state.made = Some(made);
                    state.dirty = true;
                }
                supervisor.set_connection(ConnectionState::Connected);
                for reply in reconnects.drain(..) {
                    let _ = reply.send(Ok(address.clone()));
                }
                let route = crate::telemetry::variant(&crate::route_kind(address.clone()));
                let reconnect = supervisor.lock().quality.connections > 1;
                crate::telemetry::measure(
                    "connected",
                    &[
                        ("route", route.clone().into()),
                        ("connect_ms", connecting.elapsed().into()),
                        (
                            "waited_ms",
                            timing.started.saturating_duration_since(connecting).into(),
                        ),
                        ("reach_ms", (timing.reached - timing.started).into()),
                        ("hello_ms", (timing.greeted - timing.reached).into()),
                        ("reconnect", reconnect.into()),
                    ],
                );
                let ended = serve(
                    &supervisor,
                    (ws, deflate),
                    &mut ops,
                    &mut pending,
                    &mut syncs,
                    &mut suspended,
                    &|| dial(&Turn::default()),
                )
                .await;
                save_in_background(&supervisor);
                let error = ended.said().to_owned();
                if let Some(cause) = ended.cause() {
                    let quality = supervisor.lock().quality.view();
                    crate::telemetry::measure(
                        "disconnected",
                        &[
                            ("route", route.into()),
                            ("cause", cause.into()),
                            ("connected_ms", made.elapsed().into()),
                            ("average_rtt_ms", quality.average_rtt_ms.unwrap_or(0).into()),
                            ("max_rtt_ms", quality.max_rtt_ms.unwrap_or(0).into()),
                            ("missed_pongs", quality.missed_pongs.into()),
                            ("suspended", suspended.into()),
                        ],
                    );
                }
                // What ends in the background says little of the network the app comes back
                // to.
                let young = !suspended && made.elapsed() < STEADY;
                let wait = match ended {
                    Ended::Stopped => return,
                    Ended::Lost(_) => {
                        flaps = if young { flaps.saturating_add(1) } else { 0 };
                        attempt = 1;
                        flap_wait(flaps)
                    }
                    Ended::Replaced(_, connected) => {
                        flaps = if young { flaps.saturating_add(1) } else { 0 };
                        handed = Some(connected);
                        Duration::ZERO
                    }
                    Ended::Dropped(_) => Duration::ZERO,
                    Ended::Reconnect(reply) => {
                        reconnects.push(reply);
                        supervisor.lock().answered = None;
                        Duration::ZERO
                    }
                };
                quiet = Some(Instant::now() + QUIET);
                supervisor.lost(error.clone());
                (error, wait)
            }
            Err(failed) => {
                let error = failed.message.clone();
                supervisor.set_connection(ConnectionState::Disconnected {
                    error: error.clone(),
                });
                let mut measured = vec![
                    ("attempt", attempt.into()),
                    ("connect_ms", connecting.elapsed().into()),
                    ("machine", supervisor.machine_kind().into()),
                    ("failure", failed.class().into()),
                ];
                measured.extend(route_outcomes(&failed));
                crate::telemetry::measure("connect_failed", &measured);
                let since = *failing.get_or_insert(connecting);
                let cap = if since.elapsed() < AWAY_AFTER {
                    BACKOFF_CAP
                } else {
                    AWAY_CAP
                };
                let wait = backoff(attempt, cap);
                attempt = attempt.saturating_add(1);
                (error, wait)
            }
        };
        debug!(machine = %saved.name, flaps, "disconnected: {error}; next attempt in {wait:?}");
        if failed && !reconnects.is_empty() {
            // Whoever asked to reconnect is told it failed, so the machine shows it too.
            quiet = None;
            supervisor.reveal();
            for reply in reconnects.drain(..) {
                let _ = reply.send(Err(error.clone()));
            }
        }
        // A suspended client replaces no connection until woken, unless asked to.
        if wait.is_zero() && (!suspended || !reconnects.is_empty()) {
            continue;
        }
        // What the user asks of a machine that is away does not wait out the long backoff.
        let away = failing.is_some_and(|since| since.elapsed() >= AWAY_AFTER);
        let wait = crate::rt::time::sleep(wait);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                () = supervisor.stop.cancelled() => return,
                () = until(quiet) => {
                    quiet = None;
                    supervisor.reveal();
                }
                () = &mut wait, if !suspended => break,
                op = ops.recv() => match op {
                    Some(Op::Wake) => {
                        suspended = false;
                        attempt = 0;
                        failing = None;
                        break;
                    }
                    Some(Op::Readdress) => {
                        attempt = 0;
                        failing = None;
                        break;
                    }
                    Some(Op::Reconnect(reply)) => {
                        reconnects.push(reply);
                        supervisor.lock().answered = None;
                        attempt = 0;
                        failing = None;
                        break;
                    }
                    Some(Op::Suspend) => {
                        suspended = true;
                        flaps = 0;
                    }
                    Some(Op::Command(command, reply)) => {
                        pending.push(Pending {
                            command,
                            reply,
                            open: None,
                        });
                        if away && !suspended {
                            break;
                        }
                    }
                    Some(Op::Open(command, reply, events)) => {
                        pending.push(Pending {
                            command,
                            reply,
                            open: Some(events),
                        });
                        if away && !suspended {
                            break;
                        }
                    }
                    Some(Op::Sync(reply)) => {
                        syncs.insert(crate::rt::ulid().to_string(), reply);
                    }
                    // The next hello resumes whatever is wanted by then, and the next
                    // connection attaches every stream; terminal commands are best effort.
                    Some(Op::Subscribe(_) | Op::Unsubscribe(_) | Op::Attach(_) | Op::Once(_)) => {}
                    None => return,
                },
            }
        }
    }
}

/// Waits until `at`; forever for `None`.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => crate::rt::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Saves to the offline cache off the async runtime.
fn save_in_background(supervisor: &Arc<Supervisor>) {
    let supervisor = Arc::clone(supervisor);
    crate::rt::spawn_blocking(move || supervisor.save());
}

/// Runs a connection until it fails or `stop`, then tells the daemon why it ended. With
/// `deflate`, the daemon's hello said it reads compressed messages. `redial` races a new
/// connection beside it, should it go silent.
async fn serve<R: Future<Output = Result<Connected, Failed>>>(
    supervisor: &Arc<Supervisor>,
    (ws, deflate): (Ws, bool),
    ops: &mut Ops,
    pending: &mut Vec<Pending>,
    syncs: &mut HashMap<String, oneshot::Sender<()>>,
    suspended: &mut bool,
    redial: &impl Fn() -> R,
) -> Ended {
    let alive = ws.get_ref().get_ref().0.alive.clone();
    let (sink, stream) = ws.split();
    // What the connection sends is queued here and written beside its reading.
    let (outgoing, queued) = mpsc::unbounded_channel();
    let mut writing = Box::pin(write(sink, queued, deflate));
    let mut link = Link {
        alive,
        stream: incoming(stream),
        outgoing,
    };
    let ended = converse(
        supervisor,
        &mut link,
        writing.as_mut(),
        ops,
        (pending, syncs),
        suspended,
        redial,
    )
    .await;
    // Said beside whatever comes next: a connection that is dead takes no close frame, and
    // its replacement does not wait for it.
    let mut reason = ended.said();
    if let Some((cut, _)) = reason
        .char_indices()
        .find(|(at, c)| at + c.len_utf8() > CLOSE_REASON_BYTES)
    {
        reason = &reason[..cut];
    }
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    if link.outgoing.send(Message::Close(Some(frame))).is_ok() {
        // The queue closes behind the frame, which ends the writing once it is written.
        drop(link);
        crate::rt::spawn(async move {
            let _ = crate::rt::time::timeout(CLOSE_TIMEOUT, writing).await;
        });
    }
    ended
}

/// A connection's two ways: what the daemon sends, and the queue of what it is sent.
struct Link {
    alive: Alive,
    stream: Incoming,
    outgoing: mpsc::UnboundedSender<Message>,
}

/// Runs a connection until it fails, `stop`, or a connection `redial` raced beside it once it
/// went silent takes over.
async fn converse<R: Future<Output = Result<Connected, Failed>>>(
    supervisor: &Arc<Supervisor>,
    link: &mut Link,
    mut writing: Pin<&mut impl Future<Output = String>>,
    ops: &mut Ops,
    (pending, syncs): (&mut Vec<Pending>, &mut HashMap<String, oneshot::Sender<()>>),
    suspended: &mut bool,
    redial: &impl Fn() -> R,
) -> Ended {
    let Link {
        alive,
        stream,
        outgoing,
    } = link;
    let outgoing = &*outgoing;
    // Attaches in flight on this connection, by command id.
    let mut attaching = HashMap::new();
    // Terminal events with no stream yet, kept while an open is in flight.
    let mut early = HashMap::new();
    pending.retain(|command| !command.reply.is_closed());
    let resent = pending
        .iter()
        .map(|command| ClientMessage::Command(command.command.clone()));
    syncs.retain(|_, reply| !reply.is_closed());
    let synced = syncs.keys().map(|token| ClientMessage::Sync {
        token: token.clone(),
    });
    // Asked first, ahead of commands the daemon may take long over: its answer follows the
    // live values the daemon sends a new connection, and the replays the hello asked for.
    let settle = crate::rt::ulid().to_string();
    let settling = ClientMessage::Sync {
        token: settle.clone(),
    };
    // The sessions shown go first, so that their replays, which the hello asked for first,
    // stay ahead of the others; and of any subscribed to later.
    let messages: Vec<_> = supervisor
        .shown()
        .into_iter()
        .chain(std::iter::once(settling))
        .chain(supervisor.reattach(&mut attaching))
        .chain(resent)
        .chain(synced)
        .collect();
    for message in messages {
        send(outgoing, &message);
    }
    // When the latest ping or probe went out; `None` until one did, so that the first round
    // trip is known as soon as the connection is up.
    let mut last_ping: Option<Instant> = None;
    // When the user last asked something of the connection or woke the app; a new
    // connection is in use.
    let mut asked = Instant::now();
    // The payload of the latest steady ping and when it went out, until its pong comes back.
    let mut pinged: Option<(String, Instant)> = None;
    let mut save = crate::rt::time::interval(SAVE_INTERVAL);
    save.reset();
    // The payload of the ping a probe sent, and when it went out, until its pong comes back.
    let mut probe: Option<(String, Instant)> = None;
    // A new connection has measured no round trip yet.
    let mut silence = SILENCE_FLOOR;
    // A connection to an address before this one's, which a wake starts; once one answers,
    // this connection is replaced to move there.
    let mut better: Option<BoxFuture<'static, Result<String, String>>> = None;
    // Once the daemon was silent past its limit: since when, and why it may be dead. Over
    // as soon as it shows life again.
    let mut suspect: Option<(Instant, &'static str)> = None;
    // The new connection raced beside this one while it is suspect.
    let mut replacing: Option<Pin<Box<R>>> = None;
    // Races beside this one that failed in a row, and when the next starts.
    let mut replace_failures: u32 = 0;
    let mut replace_at: Option<Instant> = None;
    // Whether the machine shows it is connecting, the race having gone on past `QUIET`.
    let mut stalled = false;
    loop {
        let heard = alive.at();
        // Alive after all: the race beside it is dropped, before it says hello if it has not
        // yet, and the connection carries on.
        if let Some((since, _)) = suspect
            && heard > since
        {
            debug!(machine = %supervisor.saved.name, "the daemon answered again after {:?}", since.elapsed());
            suspect = None;
            replacing = None;
            replace_at = None;
            replace_failures = 0;
            if std::mem::take(&mut stalled) {
                supervisor.stalled(false);
            }
        }
        // When the connection may be dead: each ping gives the daemon its time to show it is
        // there, counted from the ping or from its last sign of life, whichever is later.
        let due = |ping: &Option<(String, Instant)>, limit: Duration| {
            ping.as_ref().map(|(_, sent)| heard.max(*sent) + limit)
        };
        let probe_due = due(&probe, silence);
        let dead = [probe_due, due(&pinged, silence)]
            .into_iter()
            .flatten()
            .min()
            .filter(|_| suspect.is_none());
        let show_stalled = suspect.filter(|_| !stalled).map(|(since, _)| since + QUIET);
        let interval = ping_interval(asked.elapsed() >= IDLE_AFTER, silence);
        let ping_due = last_ping.map(|at| at + interval);
        // In this order, so that a connection is found dead only with nothing left to read:
        // after a suspension, what the daemon sent meanwhile is read before the deadlines
        // that passed meanwhile are looked at.
        let message = tokio::select! {
            biased;
            () = supervisor.stop.cancelled() => return Ended::Stopped,
            error = &mut writing => return Ended::Lost(error),
            op = ops.recv() => {
                if matches!(op, Some(Op::Subscribe(_) | Op::Command(..) | Op::Open(..) | Op::Once(_))) {
                    asked = Instant::now();
                }
                // What the user asks for and waits to see probes the connection, unless the
                // app is in the background, where a dead one would not be replaced anyway.
                // The next steady ping is due an interval after it.
                if matches!(op, Some(Op::Subscribe(_) | Op::Command(..) | Op::Open(..)))
                    && probe.is_none()
                    && !*suspended
                {
                    probe = Some(send_ping(outgoing));
                    last_ping = Some(Instant::now());
                }
                let message = match op {
                    None => return Ended::Stopped,
                    Some(Op::Subscribe(session_id)) => {
                        let state = supervisor.lock();
                        if !state.wanted.contains_key(&session_id) {
                            continue;
                        }
                        ClientMessage::Subscribe(cursor(&state, &session_id))
                    }
                    Some(Op::Unsubscribe(session_id)) => {
                        if supervisor.lock().wanted.contains_key(&session_id) {
                            continue;
                        }
                        ClientMessage::Unsubscribe { session_id }
                    }
                    Some(Op::Command(command, reply)) => {
                        let message = ClientMessage::Command(command.clone());
                        pending.push(Pending { command, reply, open: None });
                        message
                    }
                    Some(Op::Open(command, reply, events)) => {
                        let message = ClientMessage::Command(command.clone());
                        pending.push(Pending { command, reply, open: Some(events) });
                        message
                    }
                    Some(Op::Attach(terminal_id)) => {
                        match supervisor.first_attach(&terminal_id, &mut attaching) {
                            Some(message) => message,
                            None => continue,
                        }
                    }
                    Some(Op::Once(body)) => once(body),
                    Some(Op::Sync(reply)) => {
                        let token = crate::rt::ulid().to_string();
                        syncs.insert(token.clone(), reply);
                        ClientMessage::Sync { token }
                    }
                    Some(Op::Suspend) => {
                        *suspended = true;
                        // The wake probes again.
                        probe = None;
                        continue;
                    }
                    Some(Op::Wake) => {
                        *suspended = false;
                        // A running task would have found it suspect by now; and the network
                        // may have changed under a race beside it, which starts afresh.
                        if suspect.is_some() || alive.at().elapsed() > interval + silence {
                            suspect.get_or_insert((
                                Instant::now(),
                                "the connection was silent through a suspension",
                            ));
                            replacing = Some(Box::pin(redial()));
                            replace_at = None;
                        }
                        asked = Instant::now();
                        if probe.is_none() {
                            probe = Some(send_ping(outgoing));
                            last_ping = Some(Instant::now());
                        }
                        // The network may have changed: the machine may answer itself again.
                        // Only a wake, which every network change sends, looks for a route
                        // before the one in use: one that works is never moved off mid-use.
                        if better.is_none() && supervisor.through_hub() {
                            better = supervisor.better();
                        }
                        continue;
                    }
                    // The connection is kept while it works, on an address still listed: a
                    // new order applies from the next connection on.
                    Some(Op::Readdress) => {
                        let state = supervisor.lock();
                        if let Some(address) = &state.address
                            && !state.addresses.contains(address)
                        {
                            return Ended::Dropped(format!(
                                "{address} is no longer one of the machine's addresses"
                            ));
                        }
                        if let Some(address) = &state.address
                            && !state.routes.dialled(&state.addresses).contains(address)
                        {
                            return Ended::Dropped(format!(
                                "{address} is disabled, or another address is pinned"
                            ));
                        }
                        continue;
                    }
                    Some(Op::Reconnect(reply)) => return Ended::Reconnect(reply),
                };
                send(outgoing, &message);
                continue;
            }
            reached = async {
                match better.as_mut() {
                    Some(reaching) => reaching.await,
                    None => std::future::pending().await,
                }
            } => {
                match reached {
                    Ok(address) => {
                        // Dialled first, ahead of the address this connection answered at.
                        supervisor.lock().answered = Some(address.clone());
                        return Ended::Dropped(format!("moving to {address}, which comes first"));
                    }
                    Err(error) => {
                        debug!(machine = %supervisor.saved.name, "no better address: {error}");
                        better = None;
                        continue;
                    }
                }
            }
            _ = save.tick() => {
                save_in_background(supervisor);
                continue;
            }
            () = crate::rt::time::sleep_until(ping_due.unwrap_or_else(Instant::now)) => {
                last_ping = Some(Instant::now());
                // One still unanswered holds its place: the silence counts from it, and a
                // limit longer than the interval would else never be reached.
                if pinged.is_some() {
                    supervisor.missed_pong();
                } else {
                    pinged = Some(send_ping(outgoing));
                }
                continue;
            }
            frame = stream.next() => frame,
            () = async {
                match dead {
                    Some(dead) => crate::rt::time::sleep_until(dead).await,
                    None => std::future::pending().await,
                }
            } => {
                // Bytes that came or went while this waited show the daemon is there.
                if alive.at() != heard {
                    continue;
                }
                let why = if probe_due == dead {
                    "the daemon did not answer a probe"
                } else {
                    "the daemon stopped answering"
                };
                // In the background nothing replaces it until the wake, which reconnects.
                if *suspended {
                    return Ended::Lost(why.to_owned());
                }
                debug!(machine = %supervisor.saved.name, "{why}: racing a new connection beside this one");
                suspect = Some((Instant::now(), why));
                replacing = Some(Box::pin(redial()));
                continue;
            }
            made = async {
                match replacing.as_mut() {
                    Some(racing) => racing.await,
                    None => std::future::pending().await,
                }
            } => {
                replacing = None;
                match made {
                    Ok(connected) => {
                        let why = suspect.map_or("the daemon stopped answering", |(_, why)| why);
                        return Ended::Replaced(why.to_owned(), Box::new(connected));
                    }
                    Err(failed) => {
                        debug!(machine = %supervisor.saved.name, "no connection beside a silent one: {failed}");
                        replace_at = Some(Instant::now() + backoff(replace_failures, BACKOFF_CAP));
                        replace_failures = replace_failures.saturating_add(1);
                    }
                }
                continue;
            }
            () = until(replace_at.filter(|_| !*suspended)) => {
                replace_at = None;
                replacing = Some(Box::pin(redial()));
                continue;
            }
            () = until(show_stalled) => {
                stalled = true;
                supervisor.stalled(true);
                continue;
            }
        };
        let text = match message {
            None => return Ended::Lost("the daemon closed the connection".to_owned()),
            Some(Err(err)) => return Ended::Lost(format!("reading from the daemon: {err}")),
            Some(Ok(Message::Close(frame))) => {
                let reason = frame
                    .map(|frame| frame.reason.to_string())
                    .unwrap_or_default();
                return Ended::Lost(format!("the daemon closed the connection: {reason}"));
            }
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Pong(payload))) => {
                let answered = [&pinged, &probe]
                    .into_iter()
                    .flatten()
                    .find(|(sent, _)| *payload == *sent.as_bytes())
                    .map(|(_, at)| *at);
                if let Some(at) = answered {
                    silence = supervisor.pong(at.elapsed());
                    // A daemon with two pings to answer may answer only the later one: its
                    // pong answers the one sent before it too, which would else wait for a
                    // pong that never comes and take a healthy, idle connection for dead.
                    for ping in [&mut pinged, &mut probe] {
                        ping.take_if(|(_, sent)| *sent <= at);
                    }
                }
                continue;
            }
            Some(Ok(_)) => continue,
        };
        let message: ServerMessage = match serde_json::from_str(&text) {
            Ok(message) => message,
            Err(err) => {
                warn!(machine = %supervisor.saved.name, "skipping an invalid message: {err}");
                continue;
            }
        };
        let reply = match message {
            ServerMessage::CommandAccepted { command_id, result } => {
                if let Some(terminal_id) = attaching.remove(&command_id) {
                    supervisor.attach_answered(&terminal_id, Ok(()));
                    continue;
                }
                answered(
                    supervisor,
                    pending,
                    &command_id,
                    Ok(result),
                    &mut early,
                    &mut attaching,
                )
            }
            ServerMessage::CommandRejected { command_id, error } => {
                if let Some(terminal_id) = attaching.remove(&command_id) {
                    supervisor.attach_answered(&terminal_id, Err(error));
                    continue;
                }
                answered(
                    supervisor,
                    pending,
                    &command_id,
                    Err(error),
                    &mut early,
                    &mut attaching,
                )
            }
            ServerMessage::Synced { token } => {
                if token == settle {
                    supervisor.settled();
                }
                if let Some(reply) = syncs.remove(&token) {
                    let _ = reply.send(());
                }
                None
            }
            ServerMessage::TerminalOutput { terminal_id, data } => {
                let opening = pending.iter().any(|command| command.open.is_some());
                let event = TerminalEvent::Output { data: data.0 };
                supervisor.terminal_event(terminal_id, event, &mut early, opening);
                None
            }
            ServerMessage::TerminalClosed {
                terminal_id,
                exit_code,
            } => {
                let opening = pending.iter().any(|command| command.open.is_some());
                let event = TerminalEvent::Closed { exit_code };
                supervisor.terminal_event(terminal_id, event, &mut early, opening);
                None
            }
            message => {
                supervisor.apply(message);
                None
            }
        };
        if !pending.iter().any(|command| command.open.is_some()) {
            early.clear();
        }
        if let Some(message) = reply {
            send(outgoing, &message);
        }
    }
}

/// What the daemon sends on a connection, a compressed frame's messages each as a text frame
/// of its own.
type Incoming = BoxStream<'static, Result<Message, tungstenite::Error>>;

/// The daemon's frames on `stream`, with each compressed one taken apart into its messages.
fn incoming(stream: SplitStream<Ws>) -> Incoming {
    stream
        .flat_map(|frame| {
            let frames = match frame {
                Ok(Message::Binary(data)) => match deflate::inflate(&data, INFLATE_LIMIT) {
                    Ok(text) => text
                        .split('\n')
                        .map(|text| Ok(Message::text(text.to_owned())))
                        .collect(),
                    Err(err) => {
                        warn!("skipping a compressed frame: {err}");
                        Vec::new()
                    }
                },
                frame => vec![frame],
            };
            futures_util::stream::iter(frames)
        })
        .boxed()
}

/// Queues `message` for the daemon, unless it is over [`MAX_MESSAGE_BYTES`]. A command that
/// waits for its answer never is (see [`too_large`]); that leaves what is sent unanswered,
/// such as a terminal's input, which is dropped.
fn send(outgoing: &mpsc::UnboundedSender<Message>, message: &ClientMessage) {
    // Client messages are plain data with string keys: encoding cannot fail.
    let text = serde_json::to_string(message).unwrap_or_default();
    if text.len() > MAX_MESSAGE_BYTES {
        warn!(bytes = text.len(), "dropped a message too large to send");
        return;
    }
    // The queue closes only once writing failed, which ends the connection.
    let _ = outgoing.send(Message::text(text));
}

/// How often a connection is pinged: every [`PING_INTERVAL`] while in use; idle, every
/// [`IDLE_PING_INTERVAL`], or less if its `silence` limit would then leave a dead link
/// unnoticed for longer than [`DEAD_LINK`]. Nothing says whether the link is a phone's
/// cellular one, so any idle connection is pinged less.
fn ping_interval(idle: bool, silence: Duration) -> Duration {
    if !idle {
        return PING_INTERVAL;
    }
    let room = DEAD_LINK.saturating_sub(silence);
    IDLE_PING_INTERVAL.min(room).max(PING_INTERVAL)
}

/// Queues a ping with a fresh payload: the payload, and when it went out.
fn send_ping(outgoing: &mpsc::UnboundedSender<Message>) -> (String, Instant) {
    let payload = crate::rt::ulid().to_string();
    // As in `send`.
    let _ = outgoing.send(Message::Ping(payload.clone().into_bytes().into()));
    (payload, Instant::now())
}

/// Why `command` cannot be sent, if its message would be over [`MAX_MESSAGE_BYTES`]. The
/// daemon reads no larger one, and a command is resent on every new connection until it is
/// answered: one never answered would take down each connection in turn.
fn too_large(command: &Command) -> Option<Error> {
    const MB: usize = 1024 * 1024;
    let bytes = message_bytes(command);
    (bytes > MAX_MESSAGE_BYTES).then(|| Error::Local {
        message: format!(
            "too large to send: {} MB, and one message may have at most {} MB; \
             attach fewer or smaller images and files",
            bytes.div_ceil(MB),
            MAX_MESSAGE_BYTES / MB
        ),
    })
}

/// How many bytes the message `command` is sent as has.
fn message_bytes(command: &Command) -> usize {
    /// Counts the bytes written to it.
    struct Count(usize);

    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    // A command's message is the command with its tag as a `ClientMessage` ahead of its fields.
    let mut count = Count(r#""type":"command","#.len());
    // Neither can fail: a command is plain data with string keys, and counting always works.
    let _ = serde_json::to_writer(&mut count, command);
    count.0
}

/// Writes what is `queued` to the daemon, for as long as it is polled; ends with why a write
/// failed, or once the queue closed and all of it is written.
async fn write(
    mut sink: SplitSink<Ws, Message>,
    mut queued: mpsc::UnboundedReceiver<Message>,
    deflate: bool,
) -> String {
    while let Some(mut message) = queued.recv().await {
        if deflate
            && let Message::Text(text) = &message
            && DEFLATED.contains(&text.len())
        {
            // Off the connection's task, which reads meanwhile.
            let text = text.clone();
            if let Ok(frame) =
                crate::rt::spawn_blocking(move || deflate::deflate([text.as_str()])).await
            {
                message = Message::binary(frame);
            }
        }
        if let Err(err) = sink.send(message).await {
            return format!("writing to the daemon: {err}");
        }
    }
    "the connection was given up".to_owned()
}

/// Hands the daemon's answer to the command waiting for it. An answered terminal open gets its
/// stream registered and returns the attach to send: on the connection that sent the open the
/// daemon attached it already and ignores a second attach, and after a resend it did not.
fn answered(
    supervisor: &Supervisor,
    pending: &mut Vec<Pending>,
    command_id: &CommandId,
    result: Answer,
    early: &mut HashMap<TerminalId, Vec<TerminalEvent>>,
    attaching: &mut HashMap<CommandId, TerminalId>,
) -> Option<ClientMessage> {
    let index = pending.iter().position(|p| p.command.id == *command_id)?;
    let Pending {
        command,
        reply,
        open,
    } = pending.swap_remove(index);
    let mut message = None;
    if let (Some(events), Ok(CommandResult::TerminalOpened { terminal_id })) = (open, &result) {
        let size = match command.body {
            CommandBody::OpenTerminal { cols, rows, .. }
            | CommandBody::AddAccount { cols, rows, .. }
            | CommandBody::InstallProvider { cols, rows, .. }
            | CommandBody::LogInAccount { cols, rows, .. } => Some((cols, rows)),
            _ => None,
        };
        let early = early.remove(terminal_id).unwrap_or_default();
        if supervisor.opened(terminal_id.clone(), events, size, early) {
            // This device opened it, so the daemon needs no assertion to attach it.
            message = Some(attach(terminal_id, None, attaching));
        }
    }
    if let Err(Ok(CommandResult::TerminalOpened { terminal_id })) = reply.send(result) {
        // Nobody waits for the stream any more.
        supervisor.terminal_dropped(&terminal_id);
    }
    message
}

/// An attach of `terminal_id` with a fresh id, recorded in `attaching`.
fn attach(
    terminal_id: &TerminalId,
    assertion: Option<Box<PasskeyAssertion>>,
    attaching: &mut HashMap<CommandId, TerminalId>,
) -> ClientMessage {
    let id = new_command_id();
    attaching.insert(id.clone(), terminal_id.clone());
    ClientMessage::Command(Command {
        id,
        body: CommandBody::AttachTerminal {
            terminal_id: terminal_id.clone(),
            assertion,
        },
        trace: None,
    })
}

/// `body` as a command with a fresh id, whose answer nobody waits for.
fn once(body: CommandBody) -> ClientMessage {
    ClientMessage::Command(Command {
        id: new_command_id(),
        body,
        trace: None,
    })
}

/// Connects to the first of `addresses` that answers, pinned to `fingerprint`, as `device`,
/// and exchanges hellos; returns the address it connected to. Of the calls that share `turn`,
/// one connection says hello at a time, and none after one was answered.
///
/// The addresses race in the order given: each starts [`HEAD_START`] after the one before,
/// or as soon as every attempt so far failed, and the first to finish its hello wins. An
/// address that comes first wins whenever it answers about as fast as the rest, and a dead
/// one delays the next by [`HEAD_START`], not [`CONNECT_TIMEOUT`].
pub(crate) async fn connect(
    addresses: &[String],
    fingerprint: &str,
    device: &DeviceKey,
    hello: ClientHello,
    turn: &Turn,
    via: &Via,
) -> Result<(Ws, ServerHello, String, Timing), Failed> {
    match open_in_turn(addresses, fingerprint, device, hello, turn, via).await? {
        (ws, Opened::Hello(hello), address, timing) => Ok((ws, *hello, address, timing)),
        (_, Opened::SignIn { .. }, address, _) => {
            let message = format!("{address}: the daemon asked this device to sign in");
            Err(Failed::of(address, "auth", message))
        }
    }
}

/// When the attempt that connected started, reached the daemon (TCP, TLS and the WebSocket
/// upgrade) and had its hello answered, which includes waiting for its turn to say it.
#[derive(Clone, Copy)]
pub(crate) struct Timing {
    started: Instant,
    reached: Instant,
    greeted: Instant,
}

/// What a daemon says, refusing a device it does not know.
const NOT_SIGNED_IN: &str = "not signed in";

/// What a daemon first answers a hello with.
pub(crate) enum Opened {
    /// It knows the device.
    Hello(Box<ServerHello>),
    /// It asks the device, which set `sign_in`, to sign in.
    SignIn {
        /// What an existing passkey signs; boxed, as the variant is large.
        challenge: Box<PasskeyChallenge>,
        /// What a new passkey is created from, when the daemon takes a claim or an invite.
        registration: Option<PasskeyCreation>,
        /// On a hub, the challenges of the hosts behind it, for one assertion over all.
        hosts: Vec<herder_protocol::HostChallenge>,
    },
}

/// [`connect`] by itself, through the routes `via` has, also taking a daemon's request to sign
/// in as an answer.
pub(crate) async fn open(
    addresses: &[String],
    fingerprint: &str,
    device: &DeviceKey,
    hello: ClientHello,
    via: &Via,
) -> Result<(Ws, Opened, String), String> {
    let turn = Turn::default();
    let (ws, opened, address, _) = open_in_turn(addresses, fingerprint, device, hello, &turn, via)
        .await
        .map_err(|failed| failed.message)?;
    Ok((ws, opened, address))
}

/// [`open`] among the calls that share `turn`.
///
/// An address races up to its WebSocket upgrade, then waits for its turn to say hello: the
/// one that got there first says it, and the rest only if that hello fails. A daemon does a
/// connection's work, the lists and every replay asked for, for each hello it takes, so one
/// that lost the race must not have said one.
async fn open_in_turn(
    addresses: &[String],
    fingerprint: &str,
    device: &DeviceKey,
    hello: ClientHello,
    turn: &Turn,
    via: &Via,
) -> Result<(Ws, Opened, String, Timing), Failed> {
    let config = client_config(fingerprint, device).map_err(|err| Failed {
        message: format!("{err:#}"),
        routes: Vec::new(),
    })?;
    let connector = TlsConnector::from(Arc::new(config));
    let attempt = |address: String| {
        let (connector, hello, turn) = (connector.clone(), hello.clone(), Arc::clone(turn));
        let route = crate::telemetry::variant(&crate::route_kind(address.clone()));
        let span = tracing::info_span!("connect", route, outcome = tracing::field::Empty);
        let tried = address.clone();
        let attempting = async move {
            let started = Instant::now();
            let mut ws = reach(&address, &connector, via).await?;
            let reached = Instant::now();
            // Held until this attempt is dropped: with its hello answered, that is once
            // every other attempt is gone.
            let _turn = turn.lock().await;
            let greeting = crate::rt::time::timeout(HELLO_TIMEOUT, greet(&mut ws, &hello))
                .instrument(tracing::info_span!("handshake"));
            let opened = greeting
                .await
                .unwrap_or_else(|_| Err(timed_out(format!("no hello in {HELLO_TIMEOUT:?}"))))?;
            let timing = Timing {
                started,
                reached,
                greeted: Instant::now(),
            };
            Ok((ws, opened, timing))
        };
        async move {
            let attempted = attempting.instrument(span.clone()).await;
            span.record("outcome", if attempted.is_ok() { "ok" } else { "failed" });
            // Each attempt, in the app's log: which route, and why it failed, so a machine
            // that is never reached says how each way to it went.
            match &attempted {
                Ok(_) => tracing::info!(route, address = tried, "connected"),
                Err(err) => tracing::info!(route, address = tried, "connecting failed: {err:#}"),
            }
            attempted
        }
    };
    race(addresses, attempt)
        .await
        .map(|((ws, opened, timing), address)| (ws, opened, address, timing))
}

/// The next address of `queue` that may start now, setting each route of an imported tunnel
/// whose plain address (`plain_of`) is not `ready` to fail aside in `held`.
fn next_ready<'a>(
    queue: &mut std::slice::Iter<'a, String>,
    held: &mut Vec<&'a String>,
    plain_of: impl Fn(&str) -> Option<&'a str>,
    ready: impl Fn(&str) -> bool,
) -> Option<&'a String> {
    for address in queue.by_ref() {
        match plain_of(address) {
            Some(inner) if !ready(inner) => held.push(address),
            _ => return Some(address),
        }
    }
    None
}

/// The plain address a route through a WireGuard tunnel imported here wraps; `None` for any
/// other address, the hub's own WireGuard among them, whose key is this device's alone.
fn own_vpn_inner(address: &str) -> Option<&str> {
    match crate::address::wireguard(address) {
        Some((tunnel, inner)) if tunnel != crate::wireguard::HUB => Some(inner),
        _ => None,
    }
}

/// What the first `attempt` on one of `addresses` to succeed made, and its address; else why
/// each failed. Each starts [`HEAD_START`] after the one before, or as soon as every attempt
/// so far failed. While an address has not answered yet, one that failed is tried again.
///
/// A route through a WireGuard tunnel imported here to an address the race also dials
/// plainly starts only once that address failed: where the plain address is reached, as
/// through the system's own VPN with the same config, dialling the tunnel would hand the
/// router's peer to herder's copy of the key, and cut every connection on the system's.
pub(crate) async fn race<T, A>(
    addresses: &[String],
    attempt: impl Fn(String) -> A,
) -> Result<(T, String), Failed>
where
    A: Future<Output = anyhow::Result<T>>,
{
    let attempt = |address: &String, after: Duration| {
        let (address, attempting) = (address.clone(), attempt(address.clone()));
        async move {
            crate::rt::time::sleep(after).await;
            (address, attempting.await)
        }
    };
    let mut queue = addresses.iter();
    let distinct = addresses.iter().collect::<HashSet<_>>().len();
    // Each imported tunnel's route held back until the plain address it wraps fails.
    let mut held: Vec<&String> = Vec::new();
    let plain_of = |address: &str| {
        let inner = own_vpn_inner(address)?;
        addresses
            .iter()
            .find(|plain| plain.as_str() == inner)
            .map(String::as_str)
    };
    let mut failed_plain: HashSet<String> = HashSet::new();
    let mut running = FuturesUnordered::new();
    // Each address that failed, in the order they first did: its latest error, how many
    // times it failed, and how it last did.
    let mut errors: Vec<(String, String, u32, &'static str)> = Vec::new();
    let next_start = crate::rt::time::sleep(HEAD_START);
    tokio::pin!(next_start);
    loop {
        if running.is_empty() {
            // Nothing else is out: a held route goes, as its plain address is not.
            let ready = |inner: &str| failed_plain.contains(inner);
            let Some(address) =
                next_ready(&mut queue, &mut held, plain_of, ready).or_else(|| held.pop())
            else {
                break;
            };
            running.push(attempt(address, Duration::ZERO));
            next_start.as_mut().reset(Instant::now() + HEAD_START);
        }
        let waiting = !queue.as_slice().is_empty();
        tokio::select! {
            Some((address, result)) = running.next() => match result {
                Ok(made) => return Ok((made, address)),
                Err(err) => {
                    // The routes through imported tunnels to this address go now.
                    failed_plain.insert(address.clone());
                    let (go, wait): (Vec<&String>, Vec<&String>) = held
                        .drain(..)
                        .partition(|route| plain_of(route) == Some(address.as_str()));
                    held = wait;
                    for route in go {
                        running.push(attempt(route, Duration::ZERO));
                    }
                    let error = format!("{address}: {err:#}");
                    let class = failure_class(&err);
                    let failed = match errors.iter_mut().find(|(failed, ..)| *failed == address) {
                        Some(known) => {
                            known.1 = error;
                            known.2 += 1;
                            known.3 = class;
                            known.2
                        }
                        None => {
                            errors.push((address.clone(), error, 1, class));
                            1
                        }
                    };
                    // Every address failed: the race is over, whatever is tried again.
                    if errors.len() == distinct {
                        break;
                    }
                    // This device can't send there at all: trying again in a moment fails the
                    // same way, so the address waits for the next race.
                    if blocked_here(&err) {
                        continue;
                    }
                    // An address that has not answered yet, as one whose packets are lost
                    // does not for the whole connect timeout, keeps the race open. One that
                    // failed meanwhile is tried again after the backoff's waits, at most
                    // [`RETRY_CAP`], not only once that timeout is over: a daemon that
                    // restarts refuses for a moment, a connection cut while it is made fails
                    // once, and a network that is not up yet is up a moment later.
                    let wait = BACKOFF_BASE
                        .saturating_mul(2u32.saturating_pow(failed - 1))
                        .min(RETRY_CAP);
                    running.push(attempt(&address, wait));
                }
            },
            () = &mut next_start, if waiting => {
                let ready = |inner: &str| failed_plain.contains(inner);
                if let Some(address) = next_ready(&mut queue, &mut held, plain_of, ready) {
                    running.push(attempt(address, Duration::ZERO));
                    next_start.as_mut().reset(Instant::now() + HEAD_START);
                }
            }
        }
    }
    if errors.is_empty() {
        return Err(Failed {
            message: "the machine has no address".to_owned(),
            routes: Vec::new(),
        });
    }
    let message = errors
        .iter()
        .map(|(_, error, ..)| error.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let routes = errors
        .into_iter()
        .map(|(address, _, _, class)| (address, class))
        .collect();
    Err(Failed { message, routes })
}

/// Why every address of a race failed: the errors, as the machine shows them, and each
/// address with the class of its latest failure ([`failure_class`]).
#[derive(Debug)]
pub(crate) struct Failed {
    pub(crate) message: String,
    pub(crate) routes: Vec<(String, &'static str)>,
}

impl Failed {
    /// A failure of `address` alone, of `class`.
    fn of(address: String, class: &'static str, message: String) -> Self {
        Self {
            message,
            routes: vec![(address, class)],
        }
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failed {}

impl Failed {
    /// The class every address failed with, else `other`; `other` too with no address.
    pub(crate) fn class(&self) -> &'static str {
        match self.routes.split_first() {
            Some(((_, first), rest)) if rest.iter().all(|(_, class)| class == first) => first,
            _ => "other",
        }
    }
}

/// How each kind of route `failed`, as `route_<kind>` properties: the class of its address's
/// failure, or of each of its addresses' joined by `_` when they failed differently.
fn route_outcomes(failed: &Failed) -> Vec<(&'static str, crate::telemetry::Measure)> {
    let mut by_kind: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for (address, class) in &failed.routes {
        let name = route_property(&crate::route_kind(address.clone()));
        match by_kind.iter_mut().find(|(kind, _)| *kind == name) {
            Some((_, classes)) => classes.push(class),
            None => by_kind.push((name, vec![class])),
        }
    }
    by_kind
        .into_iter()
        .map(|(name, mut classes)| {
            classes.sort_unstable();
            classes.dedup();
            (name, classes.join("_").into())
        })
        .collect()
}

/// The property a route kind's outcome goes in.
fn route_property(kind: &crate::RouteKind) -> &'static str {
    use crate::RouteKind;
    match kind {
        RouteKind::HomeNetwork => "route_home_network",
        RouteKind::OwnVpn { .. } => "route_own_vpn",
        RouteKind::Direct => "route_direct",
        RouteKind::SystemVpn => "route_system_vpn",
        RouteKind::HubWireGuard => "route_hub_wire_guard",
        RouteKind::Tunnel => "route_tunnel",
        RouteKind::Hub { .. } => "route_hub",
        RouteKind::CloudflareRelay => "route_cloudflare_relay",
    }
}

/// A daemon that turned this device away in its hello.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct TurnedAway(String);

/// How an attempt failed, as telemetry says it: `timeout` (no answer in time), `refused`
/// (nothing listens there), `eperm` (this device may not send there), `unreachable` (no
/// route there), `tls` (the TLS failed, as for another machine's certificate), `auth` (the
/// daemon turned the device away) or `other`.
pub(crate) fn failure_class(err: &anyhow::Error) -> &'static str {
    use std::io::ErrorKind;
    for cause in err.chain() {
        // A race inside this attempt, as through a hub to the hub's own addresses.
        if let Some(failed) = cause.downcast_ref::<Failed>() {
            return failed.class();
        }
        if cause.is::<rustls::Error>() {
            return "tls";
        }
        if cause.is::<TurnedAway>() {
            return "auth";
        }
        let Some(io) = cause.downcast_ref::<std::io::Error>() else {
            continue;
        };
        // An io error's source is its inner error's source, not the inner error itself.
        if io
            .get_ref()
            .is_some_and(|inner| inner.is::<rustls::Error>())
        {
            return "tls";
        }
        match io.kind() {
            ErrorKind::TimedOut => return "timeout",
            ErrorKind::ConnectionRefused => return "refused",
            ErrorKind::PermissionDenied => return "eperm",
            ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable => return "unreachable",
            _ => {}
        }
    }
    "other"
}

/// A timeout of `what`, which [`failure_class`] tells from other failures.
fn timed_out(what: String) -> anyhow::Error {
    std::io::Error::new(std::io::ErrorKind::TimedOut, what).into()
}

/// Whether `err` is this device not permitted to send to an address at all, as a sandbox that
/// does not let the app open the socket: nothing that a moment changes, unlike a daemon that
/// restarts, a connection cut while it is made, or a network with no route there yet, as
/// right after a wake.
fn blocked_here(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
}

/// A connection to the daemon at `address`, up to its WebSocket upgrade: the daemon is
/// there, and was told nothing yet. An address through a hub leads where `via` says.
async fn reach(address: &str, connector: &TlsConnector, via: &Via) -> anyhow::Result<Ws> {
    let reaching = async {
        match address::hub(address) {
            Some(hub) => {
                let stream = via.stream(&hub).await?;
                upgrade(secure(Box::new(stream), connector).await?, None).await
            }
            None if address::relay(address).is_some() => {
                let stream = via.relay_stream(address).await?;
                upgrade(secure(Box::new(stream), connector).await?, None).await
            }
            None => direct(address, via, connector, None).await,
        }
    };
    let reached = crate::rt::time::timeout(CONNECT_TIMEOUT, reaching)
        .await
        .unwrap_or_else(|_| Err(timed_out(format!("no answer in {CONNECT_TIMEOUT:?}"))));
    via.note(address, &reached);
    reached
}

/// A connection to the daemon at `address`, its own or a tunnel's whose upgrade carries
/// `headers`, up to its WebSocket upgrade, with the WebSocket configured as `config` says.
pub(crate) async fn direct(
    address: &str,
    via: &Via,
    connector: &TlsConnector,
    config: Option<WebSocketConfig>,
) -> anyhow::Result<Ws> {
    upgrade(dial(address, via, connector).await?, config).await
}

/// A connection to the daemon at `address`, its own, a tunnel's (sending the headers `via`
/// holds for it on the tunnel's upgrade) or through one of `via`'s WireGuard tunnels, up to
/// its TLS, pinned through `connector`.
pub(crate) async fn dial(
    address: &str,
    via: &Via,
    connector: &TlsConnector,
) -> anyhow::Result<TlsStream<Watched>> {
    let stream: Box<dyn Io> = if address::is_tunnel(address) {
        Box::new(tunnel::open(address, via.headers(address), via).await?)
    } else if let Some(stream) = through_gateway(address, via).await {
        stream?
    } else if let Some((tunnel, inner)) = address::wireguard(address) {
        let tunnels = via
            .tunnels()
            .context("a machine is first signed in to at an address of its own")?;
        if let Some(pass) = via
            .pass_wireguard()
            .filter(|_| tunnel == crate::wireguard::HUB)
        {
            Box::new(tunnels.connect_pass(pass, inner).await?)
        } else if tunnel == crate::wireguard::HUB {
            let hub = via
                .machine()
                .context("a machine is first signed in to at an address of its own")?;
            Box::new(tunnels.connect_hub(hub, inner).await?)
        } else {
            Box::new(tunnels.connect(tunnel, inner).await?)
        }
    } else {
        tcp(address).await?
    };
    secure(stream, connector).await
}

/// A TCP connection to `address`, `host:port`.
#[cfg(not(target_arch = "wasm32"))]
async fn tcp(address: &str) -> anyhow::Result<Box<dyn Io>> {
    let tcp = TcpStream::connect(address).await.context("connecting")?;
    tcp.set_nodelay(true)?;
    Ok(Box::new(tcp))
}

/// A browser opens no TCP connection: it reaches a machine only at a `wss://` address.
#[cfg(target_arch = "wasm32")]
async fn tcp(address: &str) -> anyhow::Result<Box<dyn Io>> {
    anyhow::bail!(
        "a browser reaches a machine only at a wss:// address, a tunnel's or its hub's, not at \
         {address}"
    )
}

/// A stream to `address`, a socket's or a WireGuard tunnel's, that the herder daemon on this
/// device opens by its own routes: a socket, a WireGuard config imported here, or the hub's
/// WireGuard it enrolled in; `None` to open it here. A sign-in pass's peer is this client's
/// alone, so a route through it stays here.
async fn through_gateway(address: &str, via: &Via) -> Option<anyhow::Result<Box<dyn Io>>> {
    let pass_peer = via.pass_wireguard().is_some()
        && address::wireguard(address).is_some_and(|(tunnel, _)| tunnel == crate::wireguard::HUB);
    if pass_peer {
        return None;
    }
    via.through_gateway(address).await
}

/// The TLS, pinned through `connector`, of a connection to a daemon on `stream`.
async fn secure(
    stream: Box<dyn Io>,
    connector: &TlsConnector,
) -> anyhow::Result<TlsStream<Watched>> {
    // The certificate is pinned by fingerprint, so the name is never checked.
    let name = ServerName::try_from("herder").context("the TLS server name")?;
    connector
        .connect(name, Watched::new(stream))
        .await
        .context("TLS")
}

/// The WebSocket upgrade of a connection to a daemon, configured as `config` says.
async fn upgrade(tls: TlsStream<Watched>, config: Option<WebSocketConfig>) -> anyhow::Result<Ws> {
    // The daemon reads nothing of the URL: inside a tunnel, its own address is as good.
    let request = "wss://herder/".into_client_request()?;
    let (ws, _) = tokio_tungstenite::client_async_with_config(request, tls, config)
        .await
        .context("the WebSocket upgrade")?;
    Ok(ws)
}

/// Says `hello` on `ws`, and takes what the daemon answers.
async fn greet(ws: &mut Ws, hello: &ClientHello) -> anyhow::Result<Opened> {
    let text = serde_json::to_string(&ClientMessage::Hello(hello.clone()))?;
    ws.send(Message::text(text)).await?;
    match receive(ws).await? {
        ServerMessage::Hello(hello) if hello.protocol_version == PROTOCOL_VERSION => {
            Ok(Opened::Hello(Box::new(hello)))
        }
        ServerMessage::Hello(hello) => Err(anyhow!(
            "the daemon speaks protocol {}, this client {PROTOCOL_VERSION}",
            hello.protocol_version
        )),
        ServerMessage::SignInChallenge {
            challenge,
            registration,
            hosts,
        } if hello.sign_in => Ok(Opened::SignIn {
            challenge: Box::new(challenge),
            registration,
            hosts,
        }),
        ServerMessage::Error { error, .. } => Err(TurnedAway(error.message).into()),
        _ => Err(anyhow!("the daemon did not say hello")),
    }
}

/// The next message the daemon sends on `ws`.
pub(crate) async fn receive(ws: &mut Ws) -> anyhow::Result<ServerMessage> {
    loop {
        let text = match ws.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_))) | None => bail!("the daemon closed the connection"),
            Some(Ok(_)) => continue,
            Some(Err(err)) => return Err(err.into()),
        };
        return Ok(serde_json::from_str(&text)?);
    }
}

/// Wait before retry `attempt` (0 for the first): exponential from [`BACKOFF_BASE`], capped at
/// [`BACKOFF_CAP`], then a random cut of up to half, so clients do not retry in lockstep.
fn backoff(attempt: u32, cap: Duration) -> Duration {
    let full = BACKOFF_BASE
        .saturating_mul(2u32.saturating_pow(attempt))
        .min(cap);
    let mut byte = [0u8; 1];
    // Without randomness the wait is just not jittered.
    let _ = SystemRandom::new().fill(&mut byte);
    full - full / 2 * u32::from(byte[0]) / 255
}

#[cfg(test)]
mod tests {
    use herder_protocol::{Bytes, Image};

    use super::*;

    /// A prompt whose message has exactly `bytes` bytes.
    fn prompt(bytes: usize) -> Command {
        let command = |text: String| Command {
            id: CommandId::new("c1"),
            body: CommandBody::SendPrompt {
                session_id: SessionId::new("s1"),
                text,
                images: Vec::new(),
                files: Vec::new(),
            },
            trace: None,
        };
        let empty = message_bytes(&command(String::new()));
        command("x".repeat(bytes - empty))
    }

    #[test]
    fn a_hubs_placements_are_live_values_each_list_replacing_the_last() {
        let at = herder_protocol::Timestamp::now();
        let placement = |id: &str| herder_protocol::Placement {
            placement_id: herder_protocol::PlacementId::new(id),
            person_id: PersonId::new("p1"),
            project_id: herder_protocol::ProjectId::new("herder"),
            provider: herder_protocol::Provider::Claude,
            needs: Vec::new(),
            requested_at: at,
            state: herder_protocol::PlacementState::Waiting {
                reason: herder_protocol::WaitReason::NotCloned,
                message: "no online machine has herder cloned".into(),
            },
        };
        let mut live = Live::default();
        let sent = vec![placement("a"), placement("b")];
        assert!(live.apply(&ServerMessage::Placements {
            placements: sent.clone()
        }));
        assert_eq!(live.placements, sent);
        assert!(live.apply(&ServerMessage::Placements {
            placements: vec![placement("b")]
        }));
        assert_eq!(live.placements, vec![placement("b")]);
    }

    #[test]
    fn a_command_is_measured_as_the_message_it_is_sent_as() {
        let command = Command {
            id: CommandId::new("c1"),
            body: CommandBody::SendPrompt {
                session_id: SessionId::new("s1"),
                text: "see \"this\"\n".to_owned(),
                images: vec![Image {
                    media_type: "image/png".to_owned(),
                    data: Bytes(vec![7; 1000]),
                }],
                files: Vec::new(),
            },
            trace: None,
        };
        let sent = serde_json::to_string(&ClientMessage::Command(command.clone())).unwrap();
        assert_eq!(message_bytes(&command), sent.len());
    }

    #[test]
    fn only_a_command_over_the_message_limit_is_too_large_to_send() {
        assert_eq!(too_large(&prompt(MAX_MESSAGE_BYTES)), None);
        let Some(Error::Local { message }) = too_large(&prompt(MAX_MESSAGE_BYTES + 1)) else {
            panic!("expected the command refused");
        };
        assert_eq!(
            message,
            "too large to send: 17 MB, and one message may have at most 16 MB; \
             attach fewer or smaller images and files"
        );
    }

    #[test]
    fn backoff_doubles_up_to_the_cap_with_jitter() {
        for attempt in 0..40 {
            let full = BACKOFF_BASE
                .saturating_mul(2u32.saturating_pow(attempt))
                .min(BACKOFF_CAP);
            let wait = backoff(attempt, BACKOFF_CAP);
            assert!(wait <= full && wait >= full / 2, "{attempt}: {wait:?}");
        }
        assert!(backoff(0, BACKOFF_CAP) <= BACKOFF_BASE);
        assert!(backoff(30, BACKOFF_CAP) >= BACKOFF_CAP / 2);
        assert!(backoff(30, AWAY_CAP) >= AWAY_CAP / 2);
    }

    /// An address this device may not send to at all, as one the sandbox forbids, is not
    /// dialled again while another address of the race is still out: it would fail the same
    /// way. One a daemon refuses is, as a daemon restarting refuses for a moment, and one with
    /// no route yet, as right after a wake.
    #[tokio::test(start_paused = true)]
    async fn an_address_blocked_here_is_not_dialled_again_in_a_race() {
        for (kind, again) in [
            (std::io::ErrorKind::PermissionDenied, false),
            // As right after a wake, until the network is up.
            (std::io::ErrorKind::NetworkUnreachable, true),
            (std::io::ErrorKind::ConnectionRefused, true),
        ] {
            let dials = Arc::new(Mutex::new(Vec::new()));
            let addresses = ["wg://blocked".to_owned(), "silent".to_owned()];
            let attempt = |address: String| {
                let dials = Arc::clone(&dials);
                async move {
                    dials.lock().unwrap().push(address.clone());
                    if address == "silent" {
                        tokio::time::sleep(CONNECT_TIMEOUT).await;
                        bail!("no answer in {CONNECT_TIMEOUT:?}");
                    }
                    Err(anyhow::Error::new(std::io::Error::from(kind)).context("opening"))
                }
            };
            let raced: Result<((), String), Failed> = race(&addresses, attempt).await;
            assert!(raced.is_err());
            let blocked = dials
                .lock()
                .unwrap()
                .iter()
                .filter(|address| *address == "wg://blocked")
                .count();
            assert_eq!(blocked > 1, again, "{kind:?}: dialled {blocked} times");
        }
    }

    /// A home address reached through the system's own VPN, slower than the head start, is
    /// not raced through a WireGuard tunnel imported here with the same config: dialling it
    /// would take the router's peer from the system's VPN. The tunnel goes once the plain
    /// address failed, and the hub's own WireGuard, of a key of this device's, races as ever.
    #[tokio::test(start_paused = true)]
    async fn an_imported_tunnel_waits_for_its_plain_address_to_fail() {
        let dials = Arc::new(Mutex::new(Vec::new()));
        let addresses = [
            "192.168.2.10:7447".to_owned(),
            "wg://home/192.168.2.10:7447".to_owned(),
        ];
        let attempt = |answers: bool| {
            let dials = Arc::clone(&dials);
            move |address: String| {
                let dials = Arc::clone(&dials);
                async move {
                    dials.lock().unwrap().push(address.clone());
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if answers || address.starts_with("wg://") {
                        Ok(())
                    } else {
                        bail!("no answer")
                    }
                }
            }
        };
        let ((), address) = race(&addresses, attempt(true)).await.unwrap();
        assert_eq!(address, "192.168.2.10:7447");
        assert_eq!(*dials.lock().unwrap(), ["192.168.2.10:7447"]);

        dials.lock().unwrap().clear();
        let ((), address) = race(&addresses, attempt(false)).await.unwrap();
        assert_eq!(address, "wg://home/192.168.2.10:7447");

        let hub = [
            "192.168.2.10:7447".to_owned(),
            format!("wg://{}/10.77.0.1:7447", crate::wireguard::HUB),
        ];
        dials.lock().unwrap().clear();
        race(&hub, attempt(true)).await.unwrap();
        assert_eq!(dials.lock().unwrap().len(), 2, "the hub's WireGuard races");
    }

    /// After a wake the network may take seconds to come up: an address with no route until
    /// then is dialled again at least every [`RETRY_CAP`], and connects within that of the
    /// network being up, not after a wait that doubled to eight seconds meanwhile.
    #[tokio::test(start_paused = true)]
    async fn an_address_that_fails_until_the_network_is_up_connects_soon_after() {
        let start = Instant::now();
        let up = start + Duration::from_secs(4);
        let addresses = ["home".to_owned(), "silent".to_owned()];
        let attempt = |address: String| async move {
            if address == "silent" {
                tokio::time::sleep(CONNECT_TIMEOUT).await;
                bail!("no answer in {CONNECT_TIMEOUT:?}");
            }
            if Instant::now() < up {
                let unreachable = std::io::Error::from(std::io::ErrorKind::NetworkUnreachable);
                return Err(anyhow::Error::new(unreachable).context("connecting"));
            }
            Ok(())
        };
        let ((), address) = race(&addresses, attempt).await.unwrap();
        assert_eq!(address, "home");
        let took = start.elapsed();
        assert!(took <= Duration::from_secs(4) + RETRY_CAP, "{took:?}");
    }

    /// Each failure has a class telemetry can count, from the error's causes, not its words;
    /// and each kind of route says how its addresses failed.
    #[test]
    fn failures_are_classed_by_their_cause_and_route() {
        use std::io::{Error as Io, ErrorKind};
        let io = |kind: ErrorKind| anyhow::Error::new(Io::from(kind)).context("connecting");
        let tls = Io::new(
            ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadSignature),
        );
        let cases = [
            (timed_out("no answer in 10s".into()), "timeout"),
            (io(ErrorKind::ConnectionRefused), "refused"),
            (io(ErrorKind::PermissionDenied), "eperm"),
            (io(ErrorKind::HostUnreachable), "unreachable"),
            (anyhow::Error::new(tls).context("TLS"), "tls"),
            (TurnedAway("device refused".into()).into(), "auth"),
            (anyhow!("the daemon did not say hello"), "other"),
        ];
        for (err, class) in cases {
            assert_eq!(failure_class(&err), class, "{err:#}");
        }

        let failed = Failed {
            message: String::new(),
            routes: vec![
                ("192.168.1.2:7447".into(), "timeout"),
                ("10.0.0.2:7447".into(), "refused"),
                ("wg://home/10.0.0.2:7447".into(), "eperm"),
                ("100.100.1.2:7447".into(), "timeout"),
            ],
        };
        let outcomes: HashMap<_, _> = route_outcomes(&failed).into_iter().collect();
        let word = |class: &str| crate::telemetry::Measure::Word(class.into());
        assert_eq!(outcomes["route_home_network"], word("refused_timeout"));
        assert_eq!(outcomes["route_own_vpn"], word("eperm"));
        assert_eq!(outcomes["route_system_vpn"], word("timeout"));
        assert_eq!(outcomes.len(), 3);
        assert_eq!(failed.class(), "other");
        // Through a hub, the hub's own race is what the attempt failed of.
        let hub = Failed {
            message: String::new(),
            routes: vec![("192.168.1.2:7447".into(), "timeout")],
        };
        let through = anyhow::Error::new(hub).context("the hub");
        assert_eq!(failure_class(&through), "timeout");
    }

    #[test]
    fn connections_that_keep_ending_young_wait_longer_each_time() {
        // One that worked, and the first that did not, are replaced as fast as ever.
        for flaps in [0, 1] {
            assert!(flap_wait(flaps) <= BACKOFF_BASE);
        }
        // From the second in a row on, longer each time.
        let mut least = Duration::from_secs(1);
        for flaps in 2..7 {
            let wait = flap_wait(flaps);
            assert!(wait >= least.min(BACKOFF_CAP / 2), "{flaps}: {wait:?}");
            assert!(wait <= (least * 2).min(BACKOFF_CAP), "{flaps}: {wait:?}");
            least *= 2;
        }
        assert!(flap_wait(u32::MAX) >= BACKOFF_CAP / 2);
    }

    #[test]
    fn the_silence_limit_follows_the_slowest_recent_round_trip_within_bounds() {
        let ms = Duration::from_millis;
        let mut quality = Quality::default();
        // Nothing measured yet, and a good link: held to the floor, found dead as soon.
        assert_eq!(quality.silence_limit(), SILENCE_FLOOR);
        for rtt in [40, 900, 1600] {
            quality.pong(ms(rtt));
            assert_eq!(quality.silence_limit(), SILENCE_FLOOR);
        }
        // A slow round trip gets three of itself, until it is no longer among the latest.
        quality.pong(ms(4000));
        assert_eq!(quality.silence_limit(), ms(12_000));
        for _ in 1..RECENT_PONGS {
            quality.pong(ms(100));
        }
        assert_eq!(quality.silence_limit(), ms(12_000));
        quality.pong(ms(100));
        assert_eq!(quality.silence_limit(), SILENCE_FLOOR);
        // However slow, a dead link is found within the cap.
        quality.pong(ms(60_000));
        assert_eq!(quality.silence_limit(), SILENCE_CAP);
        // A new connection starts again from the floor.
        quality.connected();
        assert_eq!(quality.silence_limit(), SILENCE_FLOOR);
    }

    #[test]
    fn quality_sums_up_the_latest_round_trips_of_the_current_connection() {
        let ms = Duration::from_millis;
        let mut quality = Quality::default();
        assert_eq!(quality.view(), ConnectionQuality::default());

        quality.connected();
        assert!(quality.view().connected_since.is_some());
        for rtt in [30, 10, 20] {
            quality.pong(ms(rtt));
        }
        quality.missed_pongs = 1;
        let view = quality.view();
        assert_eq!(view.reconnects, 0);
        assert_eq!(view.last_rtt_ms, Some(20));
        assert_eq!(view.average_rtt_ms, Some(20));
        assert_eq!(view.min_rtt_ms, Some(10));
        assert_eq!(view.max_rtt_ms, Some(30));

        // Only the latest RECENT_PONGS count.
        for _ in 0..RECENT_PONGS {
            quality.pong(ms(5));
        }
        let view = quality.view();
        assert_eq!((view.min_rtt_ms, view.max_rtt_ms), (Some(5), Some(5)));

        // Round trips belong to a connection; the counters to the client.
        quality.disconnected();
        let view = quality.view();
        assert_eq!(view.connected_since, None);
        assert_eq!(view.last_rtt_ms, None);
        quality.connected();
        let view = quality.view();
        assert_eq!(view.reconnects, 1);
        assert_eq!(view.missed_pongs, 1);
        assert_eq!(view.average_rtt_ms, None);
    }
}
