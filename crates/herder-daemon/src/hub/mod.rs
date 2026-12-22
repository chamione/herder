//! The hub: the same daemon in `mode = "hub"`, keeping durable copies of every host's
//! session journals, and the host side that streams them there.
//!
//! The hub runs no sessions. It listens for hosts and clients on the daemon's port with the
//! daemon's TLS identity, and pairs both as devices: hosts with `herder pair --host`, clients
//! with `herder pair`. The first message tells them apart: a host says a replication hello, a
//! client the client protocol's. A device that has paired replicates as the host its first
//! hello names, and only as that host. A host device reads nothing: it is refused as a client
//! ([`auth::DeviceRole`]), so all it sees is its own replication cursors. Every host's journals and fleet index go into one database, `<data_dir>/db/hub.db`
//! ([`HubStore`]). Clients get every replicated session, read-only ([`fleet`]).
//!
//! A host is online while its control connection is open. The host pings an idle
//! connection, so one silent for [`LIVENESS_TIMEOUT`] is taken for a host that is gone and
//! closed.
//!
//! The hub also forwards: a client paired with it reaches a host that replicates to it
//! through a relay stream, whose bytes the hub copies and cannot read ([`relay`]). With
//! `tunnel` set it takes the connections `cloudflared` delivers, as a daemon does, so one
//! public hostname reaches the hub and, through it, every host. The hub can set that
//! hostname up in Cloudflare and run `cloudflared` for it itself ([`cloudflare`]).
//!
//! A host whose config has a `[hub]` table runs a [`Replicator`], which streams every
//! session's journal there under [`herder_protocol::replication`], resuming from the cursors
//! in the hub's hello. An owner links a host to a hub, or unlinks it, from a client while
//! the host runs ([`Link`]).
//!
//! A person can fork any session the hub holds onto another host, whether its host is up
//! or gone: their client reads it from the hub and relays it there
//! ([`crate::session::fork`]). A host never reads other hosts' sessions. A host that replicates a session id
//! another host replicated before takes it over: the hub then shows the session on that
//! host, and the old host makes its copy read-only.
//!
//! The hub keeps a host's images only up to the cap its hello gives, and drops archived
//! sessions after its retention period; a host and its sessions go only when an owner forgets
//! it ([`retention`]).
//!
//! The hub keeps secrets too, encrypted under its master key, in sets its owners grant to
//! hosts ([`SecretsKey`]). A host fetches their values over its replication connection, for its
//! sessions or for its own use, and keeps them in memory only ([`HostSecrets`]).
//!
//! The hub keeps the skill library every linked machine has ([`skill_library`]): it sends it
//! to each host over its replication connection, and hosts forward their clients' changes to
//! it there ([`host_skills`]).
//!
//! The hub keeps its owners' scheduled jobs and their clock, and hands each run to one of the
//! owners' hosts marked 24/7, over that host's replication connection
//! ([`schedules`]); the host runs it in a session of its own
//! ([`crate::session::hub_work`]).

fn summary_hash(summary: &herder_protocol::SessionSummary) -> anyhow::Result<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    Ok(STANDARD.encode(Sha256::digest(serde_json::to_vec(summary)?)))
}

mod artifact_storage;
pub(crate) mod artifacts;
mod chat;
mod client;
pub mod cliproxyapi;
pub mod cloudflare;
mod cloudflare_relay;
/// How long a token `get_relay_token` gives a device lasts.
pub(crate) use cloudflare_relay::CLIENT_TTL as RELAY_CLIENT_TTL;
pub(crate) mod children;
mod conn;
pub(crate) mod edits;
mod fleet;
mod host_secrets;
mod host_skills;
mod hub_commands;
mod hub_sessions;
mod icons;
pub mod install;
mod link;
pub mod local_preview;
pub(crate) mod personal_agent;
pub(crate) mod personal_agents;
pub mod pin;
pub(crate) mod placements;
mod presence;
pub(crate) mod preview;
mod push;
mod relay;
pub mod remote_access;
mod replicator;
mod retention;
pub mod route;
mod schedule_commands;
pub(crate) mod schedules;
mod secrets;
mod sign_in;
mod skill_library;
#[cfg(test)]
mod skill_tests;
mod store;
mod tasks;
pub(crate) mod upgrade;
mod web;
mod web_admin;
pub mod wireguard;

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use herder_protocol::HostId;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

pub use cliproxyapi::ClientKeys;
pub use host_secrets::{CACHE_TTL as SECRETS_CACHE_TTL, Held, HeldSecrets, HostSecrets};
pub use hub_commands::HubCommands;
pub(crate) use link::no_hub;
pub use link::{Link, Setup as LinkSetup};
pub use push::{
    Apns, ApnsKey, Delivery, KEY_ENV as APNS_KEY_ENV, KEY_ID_ENV as APNS_KEY_ID_ENV, Notification,
    TEAM_ID_ENV as APNS_TEAM_ID_ENV, Transport,
};
pub use replicator::{Replicator, WakeOnEvent};
pub use retention::{Admin, Forgot, PRUNE_EVERY};
pub use schedules::{Clock, LEASE, RENEW_EVERY};
pub use secrets::{KEY_ENV as SECRETS_KEY_ENV, SecretsKey};
pub use store::{
    HostRecord, HubStore, Kept, Outcome, PickedTask, Result as StoreResult, TaskRunSpec,
    TrackerLink,
};

use crate::auth::{self, Auth};
use crate::config::Retention;
use crate::fanout::Fanout;
use crate::listen;
use crate::login::Logins;
use crate::terminal::{self, Terminals};
use crate::ws::{self, Host, Tls, tunnel};
use crate::{Config, DataDir};
use fleet::Fleet;

/// Build name and version, sent in hellos.
pub(crate) const BUILD: &str = concat!("herder/", env!("CARGO_PKG_VERSION"));

/// Silence after which a host's connection is closed and the host shown offline: three of
/// the host's keepalive pings.
pub const LIVENESS_TIMEOUT: Duration = Duration::from_secs(60);

/// The hub's server for hosts and clients.
pub struct Server {
    shared: Arc<Shared>,
}

struct Shared {
    tls: Tls,
    auth: Arc<Auth>,
    store: Arc<Mutex<HubStore>>,
    fanout: Arc<Fanout>,
    fleet: Fleet,
    clients: ws::Server<Fleet>,
    /// Silence after which a host is taken for gone; [`LIVENESS_TIMEOUT`] but in tests.
    liveness: Duration,
    /// How long archived sessions are kept.
    retention: Retention,
    /// Hosts whose copy of a session another host just took over; their connections drop.
    superseded: tokio::sync::broadcast::Sender<HostId>,
    /// Encrypts secrets' values; without it the hub keeps no secrets.
    secrets_key: Option<Arc<SecretsKey>>,
    /// The CLIProxyAPI hosts get client keys for, when the hub has one and keeps secrets.
    cliproxyapi: OnceLock<Arc<ClientKeys>>,
    /// The relay streams between clients and hosts.
    relays: Arc<relay::Relays>,
    /// Count the connections not authenticated yet.
    gates: tunnel::Gates,
    /// The hub itself, as its hosts' and clients' hellos name it.
    host_id: HostId,
    /// The Durable Object relay in the owner's Cloudflare account, once deployed.
    cloudflare_relay: Arc<cloudflare_relay::Relay>,
    /// Pushes notifications about what hosts replicate.
    pusher: push::Pusher,
    /// What the web listener serves: the published artifacts while publishing is on.
    web: Arc<web::WebState>,
    /// The scheduled jobs, their clock, and the runs handed to hosts.
    schedules: Arc<schedules::Schedules>,
    /// Children on other machines, placed on hosts and carried between them.
    children: children::Children,
    /// Messages to sessions on other machines the hub forwarded and has no result of yet.
    session_messages: hub_sessions::SessionMessages,
    /// Sessions people asked for on the best machine.
    placements: Arc<placements::Placements>,
    /// Each person's personal agent.
    agents: Arc<personal_agents::PersonalAgents>,
    /// The Basecamp and Jira tasks the hub runs.
    tasks: Arc<tasks::Tasks>,
}

impl Shared {
    /// Drops the connections of `hosts`, whose copies of a session another host took over,
    /// so they reconnect and stop the session.
    fn supersede(&self, hosts: Vec<HostId>) {
        for host in hosts {
            info!(host_id = %host, "another host took over a session of this host");
            // No receiver means the host is not connected.
            let _ = self.superseded.send(host);
        }
    }
}

impl Server {
    /// A server keeping what hosts send in `store` for as long as `retention` says, and
    /// showing it to clients as the hub on `host`; `auth` decides which devices may
    /// connect, and a host silent for `liveness` is disconnected. Secrets are kept under
    /// `secrets_key`, and refused without one.
    pub fn new(
        tls: Tls,
        auth: Arc<Auth>,
        store: HubStore,
        host: Host,
        liveness: Duration,
        retention: Retention,
        secrets_key: Option<SecretsKey>,
    ) -> Self {
        let store = Arc::new(Mutex::new(store));
        let fanout = Arc::new(Fanout::default());
        let secrets_key = secrets_key.map(Arc::new);
        let relays = Arc::new(relay::Relays::default());
        let schedules = Arc::new(schedules::Schedules::new(
            Arc::clone(&store),
            Arc::clone(&auth),
            Arc::clone(&fanout),
        ));
        let placements = Arc::new(placements::Placements::new(
            Arc::clone(&schedules),
            Arc::clone(&auth),
            Arc::clone(&fanout),
        ));
        let fleet = Fleet::new(
            Arc::clone(&store),
            Arc::clone(&fanout),
            Arc::clone(&auth),
            secrets_key.clone(),
            Arc::clone(&relays),
            Arc::clone(&schedules),
            Arc::clone(&placements),
        );
        let agents = Arc::clone(fleet.agents());
        let tasks = Arc::clone(fleet.tasks());
        let host_id = host.id.clone();
        let children = children::Children::new(Arc::clone(&store), Arc::clone(&schedules));
        let pusher = push::Pusher::new(Arc::clone(&auth), Arc::clone(&store));
        let cloudflare_relay = Arc::new(cloudflare_relay::Relay::default());
        // No session has a worktree here, so no terminal ever opens.
        let terminals = Terminals::new(Arc::clone(&fanout), terminal::login_shell());
        let clients = ws::Server::new(
            tls.clone(),
            Arc::clone(&auth),
            Arc::clone(&fanout),
            fleet.clone(),
            terminals,
            Logins::default(),
            host,
        );
        let tokens = Arc::clone(&cloudflare_relay);
        let issued = clients.issue_relay_tokens(Arc::new(move |device, ttl| {
            tokens.grant(device.as_str(), cloudflare_relay::Kind::Client, ttl)
        }));
        if let Err(err) = issued {
            warn!("{err:#}");
        }
        let asking = Arc::clone(&relays);
        let carried = clients.carry_host_challenges(Arc::new(move |device| {
            let relays = Arc::clone(&asking);
            Box::pin(async move { relays.challenges(&device).await })
        }));
        if let Err(err) = carried {
            warn!("{err:#}");
        }
        let web = Arc::new(web::WebState::default());
        let _ = web.trackers.set(Arc::clone(fleet.trackers()));
        Self {
            shared: Arc::new(Shared {
                tls,
                auth,
                store,
                fanout,
                fleet,
                clients,
                liveness,
                retention,
                superseded: tokio::sync::broadcast::channel(16).0,
                secrets_key,
                cliproxyapi: OnceLock::new(),
                relays,
                gates: tunnel::Gates::new(),
                host_id,
                cloudflare_relay,
                pusher,
                web,
                schedules,
                children,
                session_messages: hub_sessions::SessionMessages::default(),
                placements,
                agents,
                tasks,
            }),
        }
    }

    /// Moves a personal agent whose machine has been gone for `grace` to another machine;
    /// [`personal_agents::GRACE`] unless set.
    pub fn personal_agent_grace(&self, grace: Duration) {
        self.shared.agents.set_grace(grace);
    }

    /// Serves published artifacts from `artifacts`, and keeps their edit requests in `root`,
    /// as an owner's settings do; once per server.
    #[cfg(test)]
    fn use_artifacts(
        &self,
        artifacts: Arc<artifacts::Artifacts>,
        root: &std::path::Path,
    ) -> Result<Arc<edits::Edits>> {
        let web = &self.shared.web;
        let edits = Arc::new(edits::Edits::open(root, web.artifacts.subscribe())?);
        anyhow::ensure!(
            web.edits.set(Arc::clone(&edits)).is_ok(),
            "artifact edits already set"
        );
        web.artifacts.send_replace(Some(artifacts));
        Ok(edits)
    }

    /// Polls the trackers every `poll_every`, instead of every minute, and waits up to
    /// `grace` for what a task run's session left; for tests.
    #[doc(hidden)]
    pub fn tracker_timing(&self, poll_every: Duration, grace: Duration) {
        self.shared.tasks.set_timing(poll_every, grace);
    }

    /// Calls Basecamp's API at `url` instead of Basecamp's own; for tests against a fake.
    #[doc(hidden)]
    pub fn use_basecamp_api(&self, url: &str) {
        self.shared.tasks.use_basecamp_api(url);
    }

    /// Answers clients' settings commands with `settings`; once per server.
    pub fn manage_settings(&self, settings: Arc<crate::settings::Settings>) -> Result<()> {
        self.shared.clients.manage_settings(settings)
    }

    /// Keeps a client key per host in the CLIProxyAPI `keys` manages, from [`Self::run`]
    /// on; once per server. Refused without a secrets key, as the keys are secrets.
    pub fn use_cliproxyapi(&self, keys: ClientKeys) -> Result<()> {
        anyhow::ensure!(
            self.shared.secrets_key.is_some(),
            "a hub with a CLIProxyAPI keeps its hosts' client keys as secrets: set \
             {SECRETS_KEY_ENV} (see deploy/README.md)"
        );
        self.shared.fleet.use_cliproxyapi(keys.management().clone());
        self.shared
            .cliproxyapi
            .set(Arc::new(keys))
            .map_err(|_| anyhow::anyhow!("the hub uses one CLIProxyAPI"))
    }

    /// Pushes notifications to the devices registered for them through `transport`, from
    /// now on; once per server. Without it the hub pushes nothing.
    pub fn use_push(&self, transport: Arc<dyn Transport>) -> Result<()> {
        self.shared.pusher.use_transport(transport)
    }

    /// Tells the time of scheduled jobs by `clock` instead of the system's; once, before
    /// [`Self::run`]. For tests, which move it on rather than wait.
    pub fn use_clock(&self, clock: Clock) -> Result<()> {
        self.shared.schedules.use_clock(clock)
    }

    /// Answers owners' remote access commands, running `tunnel` and the Durable Object relay
    /// deployed through Cloudflare's API at `api`, with the settings kept in `data_dir`, until
    /// `shutdown`; once per server.
    pub fn use_remote_access(
        &self,
        data_dir: &std::path::Path,
        api: &str,
        tunnel: Arc<cloudflare::ManagedTunnel>,
        port: u16,
        shutdown: CancellationToken,
    ) -> Result<Arc<remote_access::RemoteAccessHub>> {
        let relay = cloudflare::ManagedRelay::open(
            data_dir,
            api,
            Arc::clone(&self.shared.cloudflare_relay),
        )?;
        relay.start(shutdown.clone());
        let wireguard =
            wireguard::HubWireGuard::open(data_dir, port, Arc::downgrade(&self.shared), shutdown)?;
        let remote_access = remote_access::RemoteAccessHub::open(
            data_dir,
            Arc::clone(&self.shared.store),
            self.shared.secrets_key.clone(),
            tunnel,
            relay,
            Arc::new(wireguard),
        )?;
        self.shared
            .fleet
            .use_remote_access(Arc::clone(&remote_access));
        Ok(remote_access)
    }

    /// Uses the Durable Object relay deployed at `url`, whose Worker checks tokens signed with
    /// `secret`, as this hub's: for tests against a local `workerd`.
    #[doc(hidden)]
    pub fn use_cloudflare_relay(&self, url: &str, secret: &str) {
        self.shared
            .cloudflare_relay
            .set(Some(cloudflare_relay::Deployed {
                url: url.trim_end_matches('/').to_owned(),
                secret: secret.to_owned(),
            }));
    }

    /// The store, for reading what hosts replicated.
    pub fn store(&self) -> Arc<Mutex<HubStore>> {
        Arc::clone(&self.shared.store)
    }

    /// What the control socket does on the hub.
    pub fn admin(&self) -> Admin {
        Admin {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Accepts hosts and clients on every one of `listeners`, and prunes archived sessions,
    /// until `shutdown`, which also closes every connection.
    pub async fn run(self, listeners: Vec<TcpListener>, shutdown: CancellationToken) {
        self.run_tunneled(listeners, None, shutdown).await;
    }

    /// [`Server::run`], also accepting the connections `cloudflared` delivers on `tunnel`.
    pub async fn run_tunneled(
        self,
        listeners: Vec<TcpListener>,
        tunnel: Option<TcpListener>,
        shutdown: CancellationToken,
    ) {
        match listen::local_addrs(&listeners) {
            Ok(listen) => self.shared.clients.listening_on(listen),
            Err(err) => warn!("cannot tell the addresses the hub listens on: {err}"),
        }
        // Every host is offline until it connects.
        self.shared.fleet.refresh_hosts().await;
        tokio::spawn(retention::run(
            Arc::clone(&self.shared),
            shutdown.child_token(),
        ));
        if let (Some(keys), Some(key)) = (self.shared.cliproxyapi.get(), &self.shared.secrets_key) {
            tokio::spawn(Arc::clone(keys).run(
                Arc::clone(&self.shared.store),
                Arc::clone(key),
                cliproxyapi::SYNC_EVERY,
                shutdown.child_token(),
            ));
        }
        tokio::spawn(take_relayed_streams(
            Arc::clone(&self.shared),
            shutdown.child_token(),
        ));
        tokio::spawn({
            let fleet = self.shared.fleet.clone();
            let shutdown = shutdown.clone();
            async move { fleet.publish_status(shutdown).await }
        });
        tokio::spawn(Arc::clone(&self.shared.schedules).run(shutdown.child_token()));
        tokio::spawn(Arc::clone(&self.shared.placements).run(shutdown.child_token()));
        tokio::spawn(Arc::clone(&self.shared.agents).run(shutdown.child_token()));
        tokio::spawn(Arc::clone(&self.shared.tasks).run(shutdown.child_token()));
        let flusher = tokio::spawn({
            let fanout = Arc::clone(&self.shared.fanout);
            let shutdown = shutdown.clone();
            async move { fanout.run_flusher(shutdown).await }
        });
        let mut acceptor = listen::Acceptor::default();
        loop {
            let (accepted, tunneled) = tokio::select! {
                () = shutdown.cancelled() => break,
                accepted = acceptor.accept(&listeners) => (accepted, false),
                accepted = listen::accept_tunneled(tunnel.as_ref()) => (accepted, true),
            };
            match accepted {
                Ok((stream, peer)) => {
                    debug!(%peer, tunneled, "connection accepted");
                    let shared = Arc::clone(&self.shared);
                    let cancel = shutdown.child_token();
                    let incoming = if tunneled {
                        conn::Incoming::Tunneled(stream)
                    } else {
                        conn::Incoming::Direct(stream)
                    };
                    tokio::spawn(conn::run(incoming, peer, shared, cancel));
                }
                Err(err) => {
                    // Usually out of file descriptors; back off instead of spinning.
                    warn!("cannot accept a connection: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        let _ = flusher.await;
    }
}

/// Runs the hub on `config`'s data dir and port until `shutdown`.
pub async fn serve(config: &Config, shutdown: CancellationToken) -> Result<()> {
    crate::migrate::secrets_key_env(|key| std::env::var_os(key))?;
    let secrets_key = SecretsKey::from_env()?;
    let cloudflare = Cloudflare {
        api: cloudflare::API,
        cloudflared: cloudflare::cloudflared::download,
    };
    serve_with(config, secrets_key, cloudflare, shutdown).await
}

/// The name a hub on the machine `host` goes by: its own, as a hub installed next to a
/// daemon (`herder hub install`) shares the machine's host name, and two rows of one name
/// leave a person guessing which is the hub.
pub fn hub_name(host: &str) -> String {
    format!("{host} · Hub")
}

/// Where the hub reaches Cloudflare: its API, and the `cloudflared` it runs.
struct Cloudflare<'a> {
    api: &'a str,
    cloudflared: cloudflare::cloudflared::Download,
}

/// [`serve`], keeping secrets under `secrets_key` and reaching `cloudflare`.
async fn serve_with(
    config: &Config,
    secrets_key: Option<SecretsKey>,
    cloudflare: Cloudflare<'_>,
    shutdown: CancellationToken,
) -> Result<()> {
    let data_dir = DataDir::open(&config.data_dir)?;
    crate::migrate::start(config, data_dir.root())?;
    let host = Host {
        id: HostId::new(data_dir.host_id().to_string()),
        name: hub_name(&crate::host_name()),
    };
    let tls = Tls::load_or_create(&data_dir.root().join("tls"), &crate::host_name())?;
    let auth = Arc::new(Auth::open(data_dir.root())?);
    let store_path = data_dir.root().join("db/hub.db");
    let store = HubStore::open(&store_path)
        .with_context(|| format!("opening the hub database {}", store_path.display()))?;
    if secrets_key.is_none() {
        info!("no secrets key in {SECRETS_KEY_ENV}: this hub keeps no secrets");
    }
    let demoted = auth.migrate_device_roles(&store.host_devices()?)?;
    if !demoted.is_empty() {
        info!(
            devices = demoted.len(),
            "devices that replicated as hosts made host-only"
        );
    }
    let listeners = listen::bind(&config.listen).await?;
    let listen = listen::local_addrs(&listeners)?;
    let tunnel = listen::bind_tunnel(config.tunnel).await?;
    let fingerprint = tls.fingerprint().to_owned();
    let server = Server::new(
        tls,
        Arc::clone(&auth),
        store,
        host,
        LIVENESS_TIMEOUT,
        config.retention,
        secrets_key,
    );
    // Browsers sign in on the web hostname while publishing is on; the sessions they hold
    // stay, to be listed and revoked, while it is off.
    let browsers = Arc::new(auth::browser::BrowserLogins::open(data_dir.root())?);
    server
        .shared
        .clients
        .sign_in_browsers(Arc::clone(&browsers))?;
    let web = web_admin::WebAdmin::start(
        config,
        data_dir.root(),
        Arc::clone(&server.shared.web),
        web_admin::Browsers {
            logins: browsers,
            auth: Arc::clone(&server.shared.auth),
            store: Arc::clone(&server.shared.store),
        },
        shutdown.clone(),
    )
    .await?;
    server.shared.fleet.use_web(web);
    if let Some(url) = &config.cliproxyapi {
        let management = cliproxyapi::Management::from_env(url)?;
        let endpoint = config.cliproxyapi_endpoint.clone();
        server.use_cliproxyapi(ClientKeys::new(management, endpoint)?)?;
        info!(
            cliproxyapi = url,
            endpoint = config.cliproxyapi_endpoint.as_deref().unwrap_or("not set"),
            "hosts get client keys for this CLIProxyAPI"
        );
    }
    match ApnsKey::from_env()? {
        Some(key) => {
            server.use_push(Arc::new(Apns::new(key)?))?;
            info!("pushing notifications through APNs");
        }
        None => info!(
            "no APNs key in {APNS_KEY_ENV}: this hub sends no push notifications \
             (see deploy/README.md)"
        ),
    }
    let settings = Arc::new(crate::settings::Settings::new(
        config,
        None,
        shutdown.clone(),
    ));
    let public = settings.public_addresses();
    server.manage_settings(settings)?;
    let managed = cloudflare::ManagedTunnel::open(data_dir.root(), cloudflare.api, config.tunnel)?;
    managed
        .start(
            Arc::clone(&public),
            cloudflare.cloudflared,
            shutdown.clone(),
        )
        .await;
    // The tunnel reaches the hub's herder port: its first listener's.
    let port = listen.first().map_or(0, |address| address.port());
    let remote_access = server.use_remote_access(
        data_dir.root(),
        cloudflare.api,
        managed,
        port,
        shutdown.clone(),
    )?;
    remote_access.start().await;
    let control = auth::control::bind(data_dir.root())?;
    tokio::spawn(auth::control::serve(
        control,
        Arc::clone(&auth),
        auth::control::Daemon {
            fingerprint: fingerprint.clone(),
            listen: listen.clone(),
            public,
            hub: Some(server.admin()),
            remote_access: Some(remote_access),
        },
        shutdown.clone(),
    ));
    info!(
        data_dir = %data_dir.root().display(),
        listen = ?listen,
        tunnel = ?config.tunnel,
        tls_fingerprint = fingerprint,
        archive_retention_days = config.retention.archive_days,
        "herder hub started"
    );
    server
        .run_tunneled(listeners, tunnel, shutdown.clone())
        .await;
    info!("herder hub stopped");
    Ok(())
}

/// Keeps the hub itself connected to its Cloudflare relay while one is deployed, with tokens
/// it signs itself, and serves each stream a device opens to it there as a tunneled
/// connection, until `cancel`.
async fn take_relayed_streams(shared: Arc<Shared>, cancel: CancellationToken) {
    let relay = Arc::clone(&shared.cloudflare_relay);
    let host_id = shared.host_id.clone();
    let (grants, granted) = tokio::sync::watch::channel(None);
    tokio::spawn({
        let (relay, host_id, cancel) = (Arc::clone(&relay), host_id.clone(), cancel.clone());
        async move {
            let mut deployed = relay.subscribe();
            loop {
                let grant = relay.grant(
                    host_id.as_str(),
                    cloudflare_relay::Kind::Host,
                    cloudflare_relay::HOST_TTL,
                );
                grants.send_replace(grant);
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = deployed.changed() => if changed.is_err() { return },
                    () = tokio::time::sleep(cloudflare_relay::HOST_TTL / 2) => {}
                }
            }
        }
    });
    let serving = Arc::clone(&shared);
    let serve_cancel = cancel.clone();
    let serve: Arc<dyn Fn(cloudflare_relay::Opened) + Send + Sync> = Arc::new(move |opened| {
        let Some(pass) = serving.gates.tunnel.enter(opened.client.as_deref()) else {
            return warn!(
                client = opened.client.as_deref().unwrap_or("unknown"),
                "refused a connection through the Cloudflare relay: too many are not signed \
                 in yet"
            );
        };
        let (shared, cancel) = (Arc::clone(&serving), serve_cancel.child_token());
        tokio::spawn(conn::run_relayed(
            opened.stream,
            pass,
            opened.peer,
            shared,
            cancel,
        ));
    });
    cloudflare_relay::machine(host_id, granted, serve, cancel).await;
}

/// Runs `call` on the store on the blocking pool; a malformed batch comes back as
/// [`store::BadBatch`].
async fn blocking<T: Send + 'static>(
    store: &Arc<Mutex<HubStore>>,
    call: impl FnOnce(&mut HubStore) -> store::Result<T> + Send + 'static,
) -> Result<T> {
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        // Every write is one transaction, so a poisoned store is consistent.
        let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
        call(&mut store).map_err(|err| match err {
            store::Error::BadBatch(bad) => anyhow::Error::new(bad),
            err => anyhow::Error::new(err).context("the hub database failed"),
        })
    })
    .await
    .context("the hub store task panicked")?
}

#[cfg(test)]
mod tests {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;

    /// A hub's config in `tmp`, taking tunneled connections at `tunnel`.
    fn config(tmp: &std::path::Path, tunnel: Option<std::net::SocketAddr>) -> Config {
        Config {
            path: tmp.join("daemon.toml"),
            listen: vec!["127.0.0.1:0".parse().unwrap()],
            tunnel,
            public_addresses: Vec::new(),
            data_dir: tmp.join("data"),
            profile_dir: None,
            log: Default::default(),
            migrated: Vec::new(),
            accounts: Default::default(),
            binaries: Default::default(),
            clis: Default::default(),
            failover: Default::default(),
            titles: Default::default(),
            follow_ups: Default::default(),
            resources: Default::default(),
            projects: Default::default(),
            mode: crate::config::Mode::Hub,
            hub: None,
            hub_work: Default::default(),
            retention: Default::default(),
            cliproxyapi: None,
            cliproxyapi_endpoint: None,
            hub_web: None,
            hub_web_settings: None,
            mcp_servers: Vec::new(),
            bots: Vec::new(),
            self_update: None,
            telemetry: Default::default(),
        }
    }

    #[tokio::test]
    async fn serve_opens_the_hub_and_returns_once_shutdown_is_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path(), None);
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move { serve(&config, shutdown).await }
        });
        shutdown.cancel();
        task.await.unwrap().unwrap();
        assert!(tmp.path().join("data/db/hub.db").is_file());
        assert!(tmp.path().join("data/tls/cert.pem").is_file());
        assert!(tmp.path().join("data/control.sock").exists());
        // A hub runs no sessions, so it has no journal.
        assert!(!tmp.path().join("data/db/herder.db").exists());
    }

    #[tokio::test]
    async fn hub_startup_binds_the_web_address_only_when_enabled() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = occupied.local_addr().unwrap();
        for enabled in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("daemon.toml");
            std::fs::write(
                &path,
                format!(
                    "mode = 'hub'\nlisten = '127.0.0.1:0'\ndata_dir = {:?}\n\
                     [hub.web]\nenabled = {enabled}\nlisten = '{addr}'\n\
                     public_url = 'https://web.example.com'",
                    tmp.path().join("data").to_str().unwrap()
                ),
            )
            .unwrap();
            let config = Config::load_file(&path).unwrap();
            let shutdown = CancellationToken::new();
            shutdown.cancel();
            let cloudflare = Cloudflare {
                api: cloudflare::API,
                cloudflared: cloudflare::tunnel::tests::fake_cloudflared,
            };
            let result = serve_with(&config, None, cloudflare, shutdown).await;
            if enabled {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("binding hub web listener")
                );
            } else {
                result.unwrap();
            }
        }
    }

    /// Storage whose writes wait until the test lets them through.
    #[derive(Debug)]
    struct GatedStorage {
        inner: object_store::memory::InMemory,
        writing: tokio::sync::Notify,
        open: tokio::sync::Semaphore,
    }

    impl std::fmt::Display for GatedStorage {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "GatedStorage")
        }
    }

    #[async_trait::async_trait]
    impl object_store::ObjectStore for GatedStorage {
        async fn put_opts(
            &self,
            location: &object_store::path::Path,
            payload: object_store::PutPayload,
            opts: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.writing.notify_one();
            self.open.acquire().await.unwrap().forget();
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &object_store::path::Path,
            opts: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(
            &self,
            location: &object_store::path::Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            self.inner.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: futures_util::stream::BoxStream<
                'static,
                object_store::Result<object_store::path::Path>,
            >,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
        {
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
        {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &object_store::path::Path,
            to: &object_store::path::Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    /// A fake host on a replication connection to a hub, speaking raw messages.
    struct FakeHost {
        ws: client::Ws,
    }

    impl FakeHost {
        /// Connects as `host` with the device key in `dir`, pairing with `code` the first
        /// time, and reads the hub's hello.
        async fn connect(
            addr: std::net::SocketAddr,
            fingerprint: &str,
            dir: &std::path::Path,
            host: &str,
            code: Option<String>,
        ) -> Self {
            use futures_util::SinkExt;
            let device = Replicator::device_key(dir).unwrap();
            let config =
                crate::config::HubConfig::new(addr.to_string(), fingerprint.to_owned(), code);
            let connector = tokio_rustls::TlsConnector::from(Arc::new(
                herder_client_core::auth::client_config(fingerprint, &device).unwrap(),
            ));
            let route = route::HubRoute::new(dir.to_path_buf(), None);
            let mut ws = client::dial(&config, &connector, &route).await.unwrap();
            let hello = herder_protocol::HostMessage::Hello(herder_protocol::HostHello {
                backup_only: false,
                addresses: Vec::new(),
                fingerprint: None,
                replication_version: herder_protocol::REPLICATION_VERSION,
                host_id: HostId::new(host),
                host_name: host.to_owned(),
                build: "test".into(),
                pairing_code: config.pairing_code.clone(),
                attachments_cap: None,
                relay: false,
                cloudflare_relay: false,
                wireguard_key: None,
            });
            ws.send(tokio_tungstenite::tungstenite::Message::text(
                serde_json::to_string(&hello).unwrap(),
            ))
            .await
            .unwrap();
            let mut fake = Self { ws };
            let herder_protocol::HubMessage::Hello(hello) = fake.next().await else {
                panic!("the hub did not say hello");
            };
            assert!(hello.artifact_publication);
            fake
        }

        async fn say(&mut self, message: herder_protocol::HostMessage) {
            use futures_util::SinkExt;
            self.ws
                .send(tokio_tungstenite::tungstenite::Message::text(
                    serde_json::to_string(&message).unwrap(),
                ))
                .await
                .unwrap();
        }

        async fn next(&mut self) -> herder_protocol::HubMessage {
            use futures_util::StreamExt;
            loop {
                let frame = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                    .await
                    .expect("the hub said nothing")
                    .expect("the hub hung up")
                    .unwrap();
                if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
                    // The hub sends every host its skill library on connect and on each
                    // change; the tests that read it use real hosts.
                    match serde_json::from_str(&text).unwrap() {
                        herder_protocol::HubMessage::Skills { .. } => continue,
                        message => return message,
                    }
                }
            }
        }

        /// Announces the session `session` as this host's.
        async fn session(&mut self, session: &herder_protocol::SessionId) {
            self.say(herder_protocol::HostMessage::Session(
                herder_protocol::SessionSummary {
                    session_id: session.clone(),
                    project_id: herder_protocol::ProjectId::new("chat"),
                    chat: true,
                    repo: "/chats".into(),
                    branch: None,
                    status: herder_protocol::SessionStatus::Running,
                    prs: Vec::new(),
                    parent: None,
                    parent_host: None,
                    task: None,
                    title: None,
                    summary: None,
                    head_seq: 0,
                    updated_at: herder_protocol::Timestamp::now(),
                    origin: None,
                    personal_agent: None,
                    schedule_run: None,
                },
            ))
            .await;
        }

        /// Publishes `html` for `edit` from `session` after `base`; the hub's answer.
        async fn publish(
            &mut self,
            request_id: u64,
            edit: &herder_protocol::ArtifactEditId,
            artifact: &herder_protocol::ArtifactId,
            base: &herder_protocol::ArtifactVersionId,
            session: &herder_protocol::SessionId,
            html: &str,
        ) -> (
            herder_protocol::ArtifactVersionId,
            herder_protocol::HubMessage,
        ) {
            let version_id =
                herder_protocol::ArtifactVersionId::new(ulid::Ulid::generate().to_string());
            self.say(herder_protocol::HostMessage::PublishArtifact {
                request_id,
                version: herder_protocol::ArtifactVersion {
                    artifact_id: artifact.clone(),
                    version_id: version_id.clone(),
                    base_version_id: Some(base.clone()),
                },
                title: "Report".into(),
                file: herder_protocol::AttachmentData {
                    session_id: session.clone(),
                    attachment: herder_protocol::Attachment {
                        attachment_id: herder_protocol::AttachmentId::new(
                            ulid::Ulid::generate().to_string(),
                        ),
                        media_type: herder_protocol::FILE_MEDIA_TYPE.into(),
                        size: html.len() as u64,
                        name: Some("report.html".into()),
                    },
                    data: herder_protocol::Bytes(html.as_bytes().to_vec()),
                },
                edit: Some(edit.clone()),
            })
            .await;
            (version_id, self.next().await)
        }
    }

    /// A host-only machine (one that takes no handoffs) may not read the hub's session list;
    /// its check for sessions other hosts took over stops at the refusal instead of asking
    /// again on every keepalive, as the hub logged every 20 seconds.
    #[tokio::test]
    async fn a_host_only_machine_does_not_retry_a_session_read_the_hub_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("db")).unwrap();
        std::fs::create_dir(root.join("tls")).unwrap();
        let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let auth = Arc::new(Auth::open(root).unwrap());
        let hub = Server::new(
            tls,
            Arc::clone(&auth),
            HubStore::open(root.join("db/hub.db")).unwrap(),
            Host {
                id: HostId::new("hub"),
                name: "hub".into(),
            },
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let _hub = tokio::spawn(hub.run_tunneled(vec![listener], None, stop.clone()));

        let host_dir = root.join("host");
        std::fs::create_dir(&host_dir).unwrap();
        let device = Replicator::device_key(&host_dir).unwrap();
        let code = auth
            .mint_host("MacBookAir", auth::PAIRING_TTL)
            .unwrap()
            .code;
        auth.authenticate(
            &device.fingerprint(),
            Some(&code),
            "herder/test",
            auth::DeviceRole::Host,
            &CancellationToken::new(),
        )
        .unwrap();
        let config = crate::config::HubConfig::new(hub_addr.to_string(), fingerprint, None);
        let route = route::HubRoute::new(host_dir, None);

        let err = client::sessions(&config, &device, &route)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("only backs its sessions up to the hub"),
            "{err:#}"
        );
        assert!(!replicator::retries(&err), "a refusal is retried: {err:#}");

        // A hub that is not there may be back on the next keepalive.
        stop.cancel();
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gone_addr = gone.local_addr().unwrap();
        drop(gone);
        let config = crate::config::HubConfig {
            address: gone_addr.to_string(),
            ..config
        };
        let err = client::sessions(&config, &device, &route)
            .await
            .unwrap_err();
        assert!(replicator::retries(&err), "{err:#}");
    }

    /// A host whose hub's address does not answer, as a laptop away from home, reaches the hub
    /// through a WireGuard config imported into herder on the same machine whose `AllowedIPs`
    /// cover the hub's address, as the apps on it do; without one, it cannot.
    #[tokio::test]
    async fn a_host_reaches_its_hub_through_a_wireguard_imported_on_its_machine() {
        use herder_wireguard::imported::{FILE, Imported, Saved};
        use herder_wireguard::{Endpoint, IpCidr, Key, Peer};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("db")).unwrap();
        std::fs::create_dir(root.join("tls")).unwrap();
        let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let auth = Arc::new(Auth::open(root).unwrap());
        let hub = Server::new(
            tls,
            Arc::clone(&auth),
            HubStore::open(root.join("db/hub.db")).unwrap(),
            Host {
                id: HostId::new("hub"),
                name: "hub".into(),
            },
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let _hub = tokio::spawn(hub.run_tunneled(vec![listener], None, stop.clone()));

        // The hub's address on its home network, which the router's WireGuard routes to it.
        let home: std::net::Ipv4Addr = "192.0.2.1".parse().unwrap();
        let address = std::net::SocketAddr::new(home.into(), 7447);
        let device = Key::generate().unwrap();
        let router = Endpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            Key::generate().unwrap(),
            IpCidr::new(home.into(), 24),
            address,
        )
        .await
        .unwrap();
        router.set_peers(vec![Peer {
            public_key: device.public(),
            address: "192.0.2.2".parse().unwrap(),
        }]);
        let router = Arc::new(router);
        tokio::spawn({
            let router = Arc::clone(&router);
            async move {
                while let Some(accepted) = router.accept().await {
                    tokio::spawn(async move {
                        let mut far = tokio::net::TcpStream::connect(hub_addr).await.unwrap();
                        let mut near = accepted.stream;
                        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                    });
                }
            }
        });

        // The owner imported the router's config on the host's machine.
        let profile = root.join("profile");
        std::fs::create_dir(&profile).unwrap();
        let saved = Saved {
            tunnels: vec![Imported {
                id: "home".into(),
                name: "Home".into(),
                private_key: device.to_base64(),
                addresses: vec!["192.0.2.2/32".into()],
                peer_public_key: router.public_key().to_base64(),
                preshared_key: None,
                endpoint: router.local_addr().to_string(),
                allowed_ips: vec!["192.0.2.0/24".into()],
                persistent_keepalive: None,
            }],
        };
        std::fs::write(profile.join(FILE), serde_json::to_vec(&saved).unwrap()).unwrap();

        let host_dir = root.join("host");
        std::fs::create_dir(&host_dir).unwrap();
        let device_key = Replicator::device_key(&host_dir).unwrap();
        let config = crate::config::HubConfig::new(address.to_string(), fingerprint.clone(), None);
        let connector = tokio_rustls::TlsConnector::from(Arc::new(
            herder_client_core::auth::client_config(&fingerprint, &device_key).unwrap(),
        ));

        let without = route::HubRoute::new(host_dir.clone(), None);
        assert!(client::dial(&config, &connector, &without).await.is_err());

        let route = route::HubRoute::new(
            host_dir.clone(),
            Some(Arc::new(herder_client_core::wireguard::Tunnels::new(
                profile,
            ))),
        );
        client::dial(&config, &connector, &route).await.unwrap();
        assert_eq!(route.used(), "imported:Home");
        assert!(route.is_up());
        stop.cancel();
    }

    #[tokio::test]
    async fn edit_requests_reach_the_requesters_host_and_only_one_racing_edit_lands() {
        use herder_protocol::{
            ArtifactEditStatus, ArtifactId, ArtifactPublishRefusal, ArtifactVersion,
            ArtifactVersionId, HostMessage, HubMessage, PersonId, SessionId,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("db")).unwrap();
        std::fs::create_dir(root.join("tls")).unwrap();
        let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let auth = Arc::new(Auth::open(root).unwrap());
        let code = |host: &str| Some(auth.mint_host(host, auth::PAIRING_TTL).unwrap().code);
        let (laptop_code, desktop_code) = (code("laptop"), code("desktop"));
        let hub = Server::new(
            tls,
            Arc::clone(&auth),
            HubStore::open(root.join("db/hub.db")).unwrap(),
            Host {
                id: HostId::new("hub"),
                name: "hub".into(),
            },
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let artifacts = Arc::new(
            artifacts::Artifacts::open(
                root,
                Arc::new(object_store::memory::InMemory::new()),
                url::Url::parse("https://web.example.com").unwrap(),
                None,
            )
            .unwrap(),
        );
        let edits = hub.use_artifacts(Arc::clone(&artifacts), root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let hub_task = tokio::spawn(hub.run_tunneled(vec![listener], None, stop.clone()));

        // Someone else's host published the artifact.
        let artifact = ArtifactId::new(ulid::Ulid::generate().to_string());
        let first = ArtifactVersionId::new(ulid::Ulid::generate().to_string());
        artifacts
            .publish(
                HostId::new("author-host"),
                ArtifactVersion {
                    artifact_id: artifact.clone(),
                    version_id: first.clone(),
                    base_version_id: None,
                },
                "Report".into(),
                herder_protocol::AttachmentData {
                    session_id: SessionId::new("author-session"),
                    attachment: herder_protocol::Attachment {
                        attachment_id: herder_protocol::AttachmentId::new("a"),
                        media_type: herder_protocol::FILE_MEDIA_TYPE.into(),
                        size: 3,
                        name: Some("report.html".into()),
                    },
                    data: herder_protocol::Bytes(b"one".to_vec()),
                },
                false,
            )
            .await
            .unwrap();
        let alice = PersonId::new("alice");
        let (laptop_dir, desktop_dir) = (root.join("laptop"), root.join("desktop"));
        std::fs::create_dir_all(&laptop_dir).unwrap();
        std::fs::create_dir_all(&desktop_dir).unwrap();

        // Alice owns the laptop; the desktop is Bob's. Her request goes to the laptop only.
        let mut laptop =
            FakeHost::connect(addr, &fingerprint, &laptop_dir, "laptop", laptop_code).await;
        laptop
            .say(HostMessage::ArtifactEditors {
                people: vec![alice.clone()],
            })
            .await;
        let mut desktop =
            FakeHost::connect(addr, &fingerprint, &desktop_dir, "desktop", desktop_code).await;
        desktop
            .say(HostMessage::ArtifactEditors {
                people: vec![PersonId::new("bob")],
            })
            .await;
        let laptop_id = HostId::new("laptop");
        tokio::time::timeout(Duration::from_secs(10), async {
            while edits.hosts(&alice).first().map(|host| &host.host_id) != Some(&laptop_id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let darker = edits
            .request(&alice, &artifact, &first, None, "Make it darker")
            .await
            .unwrap();
        let HubMessage::EditArtifact(sent) = laptop.next().await else {
            panic!("the laptop got no edit");
        };
        assert_eq!(sent.edit_id, darker.edit_id);
        assert_eq!(sent.person_id, alice);
        assert_eq!(sent.file.data.0, b"one");
        assert_eq!(sent.request, "Make it darker");

        // A second edit from the same base, asked for while the laptop is away, waits for it
        // and comes with the first again, which never finished.
        drop(laptop);
        tokio::time::timeout(Duration::from_secs(10), async {
            while edits.hosts(&alice)[0].online {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let bolder = edits
            .request(&alice, &artifact, &first, None, "Make it bolder")
            .await
            .unwrap();
        let mut laptop = FakeHost::connect(addr, &fingerprint, &laptop_dir, "laptop", None).await;
        laptop
            .say(HostMessage::ArtifactEditors {
                people: vec![alice.clone()],
            })
            .await;
        let mut resent = Vec::new();
        for _ in 0..2 {
            let HubMessage::EditArtifact(edit) = laptop.next().await else {
                panic!("the laptop got no edit");
            };
            resent.push(edit.edit_id);
        }
        resent.sort();
        let mut expected = vec![darker.edit_id.clone(), bolder.edit_id.clone()];
        expected.sort();
        assert_eq!(resent, expected);

        // Both run; the first to publish advances the head, the other is stale.
        let (one, two) = (SessionId::new("editing-1"), SessionId::new("editing-2"));
        for (edit, session) in [(&darker, &one), (&bolder, &two)] {
            laptop.session(session).await;
            laptop
                .say(HostMessage::ArtifactEditStatus {
                    edit_id: edit.edit_id.clone(),
                    status: ArtifactEditStatus::Started {
                        session_id: session.clone(),
                    },
                })
                .await;
        }
        // Bob's host cannot publish for Alice's edit, even from a session of its own.
        let stray = SessionId::new("stray");
        desktop.session(&stray).await;
        let (_, refused) = desktop
            .publish(1, &darker.edit_id, &artifact, &first, &stray, "x")
            .await;
        assert_eq!(
            refused,
            HubMessage::ArtifactPublishRefused {
                request_id: 1,
                reason: ArtifactPublishRefusal::Forbidden
            }
        );
        let (won, published) = laptop
            .publish(2, &darker.edit_id, &artifact, &first, &one, "dark")
            .await;
        assert!(matches!(
            published,
            HubMessage::ArtifactPublished { request_id: 2, .. }
        ));
        let (_, lost) = laptop
            .publish(3, &bolder.edit_id, &artifact, &first, &two, "bold")
            .await;
        assert_eq!(
            lost,
            HubMessage::ArtifactPublishRefused {
                request_id: 3,
                reason: ArtifactPublishRefusal::Conflict
            }
        );
        assert_eq!(artifacts.head(&artifact).await.unwrap(), Some(won.clone()));
        let listed = edits.list(&alice, &artifact);
        assert_eq!(listed[0].published, vec![won]);
        assert_eq!(listed[1].outcome, Some(edits::Outcome::Stale));
        laptop
            .say(HostMessage::ArtifactEditStatus {
                edit_id: darker.edit_id.clone(),
                status: ArtifactEditStatus::Finished {
                    reply: Some("Darker now".into()),
                },
            })
            .await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while edits.list(&alice, &artifact)[0].open() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        stop.cancel();
        hub_task.await.unwrap();
    }

    /// An adapter whose every turn waits for a permit of `release`, then replies.
    struct HeldTurns {
        release: Arc<tokio::sync::Semaphore>,
        prompts: Arc<Mutex<Vec<String>>>,
    }

    impl herder_adapters::Adapter for HeldTurns {
        fn start(&self, _: herder_adapters::StartRequest) -> herder_adapters::StartFuture {
            use herder_adapters::{AdapterCommand, AdapterEvent};
            let (release, prompts) = (Arc::clone(&self.release), Arc::clone(&self.prompts));
            Box::pin(async move {
                let (commands, mut received) = tokio::sync::mpsc::unbounded_channel();
                let (events, out) = tokio::sync::mpsc::channel(16);
                tokio::spawn(async move {
                    while let Some(command) = received.recv().await {
                        match command {
                            AdapterCommand::SendPrompt { turn_id, text, .. } => {
                                prompts.lock().unwrap().push(text);
                                let started = AdapterEvent::TurnStarted {
                                    turn_id: turn_id.clone(),
                                };
                                let _ = events.send(started).await;
                                release.acquire().await.unwrap().forget();
                                let reply = serde_json::from_value(serde_json::json!({
                                    "type": "item_completed",
                                    "item": {
                                        "id": format!("reply-{turn_id}"),
                                        "turn_id": turn_id,
                                        "body": {"type": "assistant_message", "text": "Done."}
                                    }
                                }))
                                .unwrap();
                                let _ = events.send(reply).await;
                                let completed = AdapterEvent::TurnCompleted {
                                    turn_id,
                                    usage: None,
                                };
                                let _ = events.send(completed).await;
                            }
                            AdapterCommand::Shutdown => break,
                            _ => {}
                        }
                    }
                    let _ = events.send(AdapterEvent::Exited { error: None }).await;
                });
                Ok(herder_adapters::AdapterSession {
                    capabilities: herder_adapters::Capabilities {
                        native_model_switch: true,
                        native_permission_mode_switch: true,
                        reports_usage: false,
                        native_resume: true,
                    },
                    commands,
                    events: out,
                })
            })
        }
    }

    /// Waits up to ten seconds for `check` to give something.
    async fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(found) = check() {
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("timed out")
    }

    #[tokio::test]
    async fn an_owners_host_runs_their_edit_in_a_fresh_session_and_publishes_it() {
        use crate::session::artifact_edit::ArtifactEdits;
        use herder_protocol::{
            AccountId, ArtifactEdit, ArtifactEditId, ArtifactEditStatus, ArtifactId,
            ArtifactVersion, ArtifactVersionId, EventBody, PromptFile, Provider, Role, SessionId,
            TurnId, UserId,
        };

        let tmp = tempfile::tempdir().unwrap();
        let (root, host_dir) = (tmp.path().join("hub"), tmp.path().join("host"));
        std::fs::create_dir_all(root.join("db")).unwrap();
        std::fs::create_dir_all(root.join("tls")).unwrap();
        std::fs::create_dir_all(&host_dir).unwrap();
        let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let hub_auth = Arc::new(Auth::open(&root).unwrap());
        let code = hub_auth
            .mint_host("laptop", auth::PAIRING_TTL)
            .unwrap()
            .code;
        let hub = Server::new(
            tls,
            hub_auth,
            HubStore::open(root.join("db/hub.db")).unwrap(),
            Host {
                id: HostId::new("hub"),
                name: "hub".into(),
            },
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let artifacts = Arc::new(
            artifacts::Artifacts::open(
                &root,
                Arc::new(object_store::memory::InMemory::new()),
                url::Url::parse("https://web.example.com").unwrap(),
                None,
            )
            .unwrap(),
        );
        let edits = hub.use_artifacts(Arc::clone(&artifacts), &root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop_hub = CancellationToken::new();
        let hub_task = tokio::spawn(hub.run_tunneled(vec![listener], None, stop_hub.clone()));

        // Someone else's host published the artifact, from a session this host never sees.
        let artifact = ArtifactId::new(ulid::Ulid::generate().to_string());
        let first = ArtifactVersionId::new(ulid::Ulid::generate().to_string());
        artifacts
            .publish(
                HostId::new("author-host"),
                ArtifactVersion {
                    artifact_id: artifact.clone(),
                    version_id: first.clone(),
                    base_version_id: None,
                },
                "Report".into(),
                herder_protocol::AttachmentData {
                    session_id: SessionId::new("author-session"),
                    attachment: herder_protocol::Attachment {
                        attachment_id: herder_protocol::AttachmentId::new("a"),
                        media_type: herder_protocol::FILE_MEDIA_TYPE.into(),
                        size: 9,
                        name: Some("report.html".into()),
                    },
                    data: herder_protocol::Bytes(b"<p>1</p>\n".to_vec()),
                },
                false,
            )
            .await
            .unwrap();

        // The laptop: Alice owns it, Bob is a member.
        let host_auth = Arc::new(Auth::open(&host_dir).unwrap());
        auth::authenticator::enroll_known(&host_auth, "alice", Role::Owner, "alice-phone");
        auth::authenticator::enroll_known(&host_auth, "bob", Role::Member, "bob-phone");
        let person = |name: &str| {
            host_auth
                .people()
                .into_iter()
                .find(|person| person.name == name)
                .unwrap()
                .person_id
        };
        let (alice, bob) = (person("alice"), person("bob"));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let mut adapters = crate::session::Adapters::new();
        adapters.register(
            Provider::Claude,
            Arc::new(HeldTurns {
                release: Arc::clone(&release),
                prompts: Arc::clone(&prompts),
            }),
        );
        let mut accounts = crate::session::Accounts::new();
        accounts.insert(
            AccountId::new("fake"),
            crate::session::AccountConfig {
                provider: Provider::Claude,
                label: "fake".into(),
                config_dir: None,
                fallback: false,
                endpoint: None,
            },
        );
        let changed = Arc::new(tokio::sync::Notify::new());
        let stop_host = CancellationToken::new();
        let sessions = crate::session::SessionManager::open(
            crate::session::Setup {
                store: herder_store::Store::open(host_dir.join("host.db")).unwrap(),
                adapters,
                accounts,
                sink: Arc::new(WakeOnEvent {
                    next: Arc::new(crate::Fanout::default()),
                    notify: Arc::clone(&changed),
                }),
                turn_ids: Box::new(|| TurnId::new(ulid::Ulid::generate().to_string())),
                worktrees: crate::worktree::Worktrees::new(host_dir.join("worktrees")),
                attachments: host_dir.join("attachments"),
                chats: host_dir.join("chats"),
            },
            stop_host.clone(),
        )
        .await
        .unwrap();
        let host_edits = Arc::new(ArtifactEdits::open(Arc::clone(&host_auth), &host_dir).unwrap());
        sessions.edit_artifacts(Arc::clone(&host_edits)).unwrap();
        let replicate = || {
            let mut link = crate::config::HubConfig::new(
                addr.to_string(),
                fingerprint.clone(),
                Some(code.clone()),
            );
            link.relay = false;
            let stop = stop_host.child_token();
            tokio::spawn(
                Replicator {
                    hub: link,
                    device: Replicator::device_key(&host_dir).unwrap(),
                    host: Host {
                        id: HostId::new("laptop"),
                        name: "laptop".into(),
                    },
                    sessions: sessions.clone(),
                    changed: Arc::clone(&changed),
                    secrets: Arc::new(HostSecrets::default()),
                    commands: Arc::default(),
                    relayed: Arc::default(),
                    route: route::HubRoute::new(host_dir.clone(), None),
                }
                .run(stop.clone()),
            );
            stop
        };
        let replicating = replicate();
        let laptop = HostId::new("laptop");
        until(|| {
            (edits
                .hosts(&alice)
                .first()
                .map(|host| (&host.host_id, host.online))
                == Some((&laptop, true)))
            .then_some(())
        })
        .await;
        // Bob is not an owner here, so the laptop is not his to send edits to.
        assert!(edits.hosts(&bob).is_empty());

        let started = |edit: &ArtifactEditId| {
            host_edits
                .statuses()
                .into_iter()
                .find_map(|(id, status)| match status {
                    ArtifactEditStatus::Started { session_id } if &id == edit => Some(session_id),
                    _ => None,
                })
        };
        let hub_edit = |edit: &ArtifactEditId| {
            edits
                .list(&alice, &artifact)
                .into_iter()
                .find(|listed| &listed.edit_id == edit)
                .unwrap()
        };

        // Two edits from the same version run side by side, each in a fresh session as Alice,
        // with the source in its folder and nothing of the author's session.
        let darker = edits
            .request(&alice, &artifact, &first, None, "Make it darker")
            .await
            .unwrap();
        let bolder = edits
            .request(&alice, &artifact, &first, None, "Make it bolder")
            .await
            .unwrap();
        let one = until(|| started(&darker.edit_id)).await;
        let two = until(|| started(&bolder.edit_id)).await;
        assert_ne!(one, two);
        until(|| (prompts.lock().unwrap().len() == 2).then_some(())).await;
        let folder = sessions.worktree(&one).await.unwrap();
        assert_eq!(
            std::fs::read(folder.join("report.html")).unwrap(),
            b"<p>1</p>\n"
        );
        let created = sessions.read_since(&one, 0, 1).await.unwrap();
        assert_eq!(created[0].by, Some(UserId::new(alice.as_str())));
        assert!(matches!(
            created[0].body,
            EventBody::SessionCreated { chat: true, .. }
        ));
        let asked = prompts.lock().unwrap().clone();
        let prompt = asked
            .iter()
            .find(|text| text.contains("Make it darker"))
            .unwrap();
        assert!(prompt.contains(artifact.as_str()) && prompt.contains("report.html"));
        assert!(!prompt.contains("author-session"));

        // The agent publishes its file; it lands as the artifact's next version, and the
        // other edit, from the same base, cannot land after it.
        std::fs::write(folder.join("report.html"), "<p>dark</p>").unwrap();
        let publish = |session: SessionId| {
            sessions.publish(
                session,
                herder_tasktools::PublishInput {
                    title: "Report".into(),
                    html: None,
                    path: Some("report.html".into()),
                    artifact: None,
                },
            )
        };
        let published = publish(one.clone()).await.unwrap();
        assert_eq!(published.artifact.as_deref(), Some(artifact.as_str()));
        let refused = publish(two.clone()).await.unwrap_err();
        assert!(
            refused.message.contains("landed first"),
            "{}",
            refused.message
        );
        let head = artifacts.head(&artifact).await.unwrap().unwrap();
        assert_eq!(hub_edit(&darker.edit_id).published, vec![head.clone()]);
        assert_eq!(
            hub_edit(&bolder.edit_id).outcome,
            Some(edits::Outcome::Stale)
        );
        release.add_permits(2);
        until(|| {
            (hub_edit(&darker.edit_id).outcome
                == Some(edits::Outcome::Finished {
                    reply: Some("Done.".into()),
                }))
            .then_some(())
        })
        .await;

        // While the laptop is away, a retry on the latest waits, and runs once it is back.
        replicating.cancel();
        until(|| (!edits.hosts(&alice)[0].online).then_some(())).await;
        let retry = edits
            .request(&alice, &artifact, &head, None, "Make it bolder")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(started(&retry.edit_id).is_none());
        let _replicating = replicate();
        let three = until(|| started(&retry.edit_id)).await;
        until(|| (prompts.lock().unwrap().len() == 3).then_some(())).await;
        let folder = sessions.worktree(&three).await.unwrap();
        assert_eq!(
            std::fs::read(folder.join("report.html")).unwrap(),
            b"<p>dark</p>"
        );
        let prompt = prompts.lock().unwrap()[2].clone();
        assert!(
            prompt.contains("made for this request: Make it darker"),
            "{prompt}"
        );
        std::fs::write(folder.join("report.html"), "<p>dark, bold</p>").unwrap();
        publish(three).await.unwrap();
        release.add_permits(1);
        until(|| (!hub_edit(&retry.edit_id).open()).then_some(())).await;
        let (content, versions) = artifacts
            .get(artifact.as_str(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(content.file.data.0, b"<p>dark, bold</p>");
        assert_eq!(versions.len(), 3);

        // The laptop refuses to run an edit for someone who is not its owner.
        let stranger = ArtifactEditId::new("for-bob");
        sessions.take_artifact_edit(ArtifactEdit {
            edit_id: stranger.clone(),
            person_id: bob.clone(),
            artifact_id: artifact.clone(),
            base_version_id: head,
            title: "Report".into(),
            file: PromptFile {
                name: "report.html".into(),
                data: herder_protocol::Bytes(b"x".to_vec()),
            },
            versions: Vec::new(),
            request: "Anything".into(),
        });
        let failed = until(|| {
            host_edits
                .statuses()
                .into_iter()
                .find(|(id, _)| id == &stranger)
                .map(|(_, status)| status)
        })
        .await;
        assert!(
            matches!(failed, ArtifactEditStatus::Failed { .. }),
            "{failed:?}"
        );
        assert_eq!(prompts.lock().unwrap().len(), 3);

        stop_host.cancel();
        stop_hub.cancel();
        hub_task.await.unwrap();
    }

    #[tokio::test]
    async fn publish_uses_the_paired_hub_and_the_link_survives_host_shutdown() {
        use herder_protocol::{
            AccountId, EventBody, PermissionMode, Provider, SessionId, Timestamp, TurnId,
        };
        use herder_store::{NewEvent, Store};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("db")).unwrap();
        std::fs::create_dir(root.join("tls")).unwrap();
        let host_id = HostId::new("source-host");
        let session_id = SessionId::new("session");
        let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let auth = Arc::new(Auth::open(root).unwrap());
        let code = auth
            .mint_host("source-host", auth::PAIRING_TTL)
            .unwrap()
            .code;
        let hub = Server::new(
            tls,
            auth,
            HubStore::open(root.join("db/hub.db")).unwrap(),
            Host {
                id: HostId::new("hub"),
                name: "hub".into(),
            },
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let storage = Arc::new(GatedStorage {
            inner: object_store::memory::InMemory::new(),
            writing: tokio::sync::Notify::new(),
            open: tokio::sync::Semaphore::new(0),
        });
        let artifacts = Arc::new(
            artifacts::Artifacts::open(
                root,
                Arc::clone(&storage) as Arc<dyn object_store::ObjectStore>,
                url::Url::parse("https://web.example.com").unwrap(),
                None,
            )
            .unwrap(),
        );
        let hub_store = Arc::clone(&hub.shared.store);
        let web_state = Arc::clone(&hub.shared.web);
        let web_task_state = Arc::clone(&web_state);
        let web_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web_address = web_listener.local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop_hub = CancellationToken::new();
        let hub_task = tokio::spawn(hub.run_tunneled(vec![listener], None, stop_hub.clone()));
        let web_task = tokio::spawn(web::serve(web_listener, web_task_state, stop_hub.clone()));

        let mut journal = Store::open(root.join("db/host.db")).unwrap();
        journal
            .append(NewEvent {
                session_id: session_id.clone(),
                at: Timestamp::now(),
                by: None,
                body: EventBody::SessionCreated {
                    repo: root.display().to_string(),
                    worktree: root.display().to_string(),
                    branch: None,
                    provider: Provider::Claude,
                    account_id: AccountId::new("fake"),
                    model: "fake".into(),
                    permission_mode: PermissionMode::Ask,
                    parent: None,
                    parent_host: None,
                    task: None,
                    failover_pin: None,
                    chat: false,
                    origin: None,
                    personal_agent: None,
                    schedule_run: None,
                },
            })
            .unwrap();
        let stop_host = CancellationToken::new();
        let changed = Arc::new(tokio::sync::Notify::new());
        let sessions = crate::session::SessionManager::open(
            crate::session::Setup {
                store: journal,
                adapters: crate::session::Adapters::new(),
                accounts: crate::session::Accounts::new(),
                sink: Arc::new(WakeOnEvent {
                    next: Arc::new(crate::Fanout::default()),
                    notify: Arc::clone(&changed),
                }),
                turn_ids: Box::new(|| TurnId::new("turn")),
                worktrees: crate::worktree::Worktrees::new(root.join("worktrees")),
                attachments: root.join("attachments"),
                chats: root.join("chats"),
            },
            stop_host.clone(),
        )
        .await
        .unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let project_config = crate::projects::ProjectsConfig {
            entries: vec![crate::projects::ProjectEntry {
                paths: vec![root.to_path_buf()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let repo = crate::projects::Repo {
            path: root.to_path_buf(),
            origin: None,
        };
        let mut projects = crate::projects::resolve(&host_id, &[repo], &project_config.entries);
        sessions
            .manage_projects(
                host_id.clone(),
                Arc::new(crate::projects::Overrides::new(
                    root.join("daemon.toml"),
                    root.join("icons"),
                    project_config,
                )),
            )
            .unwrap();
        sessions.set_projects(&projects).await;
        let mut link = crate::config::HubConfig::new(addr.to_string(), fingerprint, Some(code));
        link.relay = false;
        let host_task = tokio::spawn(
            Replicator {
                hub: link,
                device: Replicator::device_key(root).unwrap(),
                host: Host {
                    id: host_id.clone(),
                    name: "source-host".into(),
                },
                sessions: sessions.clone(),
                changed,
                secrets: Arc::new(HostSecrets::default()),
                commands: Arc::default(),
                relayed: Arc::default(),
                route: route::HubRoute::new(root.to_path_buf(), None),
            }
            .run(stop_host.clone()),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let owner = blocking(&hub_store, {
                    let session_id = session_id.clone();
                    move |store| store.host_of(&session_id)
                })
                .await
                .unwrap();
                if owner.as_ref() == Some(&host_id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        // An owner turns publication on while the host is connected: it reconnects to hear so.
        assert!(!sessions.hub_publications().connected());
        web_state
            .artifacts
            .send_replace(Some(Arc::clone(&artifacts)));
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sessions.hub_publications().connected() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let html = r#"<button onclick="this.textContent='clicked'">Click</button>"#;
        let publishing = tokio::spawn({
            let (sessions, session_id) = (sessions.clone(), session_id.clone());
            async move {
                sessions
                    .publish(
                        session_id,
                        herder_tasktools::PublishInput {
                            title: "Test artifact".into(),
                            html: Some(html.into()),
                            path: None,
                            artifact: None,
                        },
                    )
                    .await
            }
        });
        // While the artifact is being written, the hub store stays free for replication.
        tokio::time::timeout(Duration::from_secs(10), storage.writing.notified())
            .await
            .unwrap();
        let free = tokio::time::timeout(Duration::from_secs(5), async {
            while hub_store.try_lock().is_err() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        storage
            .open
            .add_permits(tokio::sync::Semaphore::MAX_PERMITS);
        assert!(
            free.is_ok(),
            "the hub store was held while the artifact was written"
        );
        let result = publishing.await.unwrap().unwrap();
        let first_url = result.url.clone().unwrap();
        let link = url::Url::parse(&first_url).unwrap();
        let artifact_id = link.path().strip_prefix("/a/").unwrap();
        assert_eq!(result.artifact.as_deref(), Some(artifact_id));
        // A revision lands on the same link, as the artifact's next version.
        let revised = r#"<p>Revised</p>"#;
        let next = sessions
            .publish(
                session_id.clone(),
                herder_tasktools::PublishInput {
                    title: "Test artifact".into(),
                    html: Some(revised.into()),
                    path: None,
                    artifact: result.artifact.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(next.url.as_deref(), Some(first_url.as_str()));
        assert_eq!(next.artifact, result.artifact);
        // Only an artifact this session published can be revised.
        let unknown = sessions
            .publish(
                session_id.clone(),
                herder_tasktools::PublishInput {
                    title: "Test artifact".into(),
                    html: Some(revised.into()),
                    path: None,
                    artifact: Some(ulid::Ulid::generate().to_string()),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(unknown.code, herder_tasktools::ErrorCode::InvalidArguments);
        projects[0].private_artifacts = true;
        sessions.set_projects(&projects).await;
        let private = sessions
            .publish(
                session_id.clone(),
                herder_tasktools::PublishInput {
                    title: "Keep private".into(),
                    html: Some("<p>Private</p>".into()),
                    path: None,
                    artifact: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(private.url, None);
        stop_host.cancel();
        host_task.await.unwrap();
        let (content, versions) = artifacts.get(artifact_id, None).await.unwrap().unwrap();
        assert_eq!(content.file.session_id, session_id);
        assert_eq!(content.file.data.0, revised.as_bytes());
        assert_eq!(versions.len(), 2);
        assert_eq!(
            versions[0].version.base_version_id.as_ref(),
            Some(&versions[1].version.version_id)
        );
        // The first version's exact link still serves the original.
        let exact = &versions[1].version.version_id;
        let mut browser = tokio::net::TcpStream::connect(web_address).await.unwrap();
        browser.write_all(
            format!("GET /a/{artifact_id}/v/{exact}?view=preview HTTP/1.1\r\nHost: web.example.com\r\n\r\n").as_bytes(),
        ).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            Duration::from_secs(5),
            browser.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains(html));
        stop_hub.cancel();
        hub_task.await.unwrap();
        web_task.await.unwrap();
    }

    /// Sends `request` to the hub on `data_dir`'s control socket, once it is up.
    async fn control(
        data_dir: std::path::PathBuf,
        request: auth::control::Request,
    ) -> auth::control::Response {
        tokio::task::spawn_blocking(move || {
            for _ in 0..200 {
                if let Ok(response) = auth::control::request(&data_dir, &request) {
                    return response;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            panic!("the hub's control socket never answered");
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_hub_sets_up_its_tunnel_runs_cloudflared_and_is_reached_through_the_route() {
        use auth::control::{Request, Response};
        use cloudflare::fake::FakeCloudflare;
        use herder_protocol::RouteState;

        let fake = FakeCloudflare::start();
        let tmp = tempfile::tempdir().unwrap();
        let tunnel = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let config = config(tmp.path(), Some(tunnel));
        let data_dir = config.data_dir.clone();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let (shutdown, api) = (shutdown.clone(), fake.url.clone());
            async move {
                let cloudflare = Cloudflare {
                    api: &api,
                    cloudflared: cloudflare::tunnel::tests::fake_cloudflared,
                };
                let key = SecretsKey::new(&[7; 32]);
                serve_with(&config, Some(key), cloudflare, shutdown).await
            }
        });

        // As `herder hub tunnel set-up` asks, the token put as a hub secret.
        let set_up = Request::TunnelSetUp {
            account_id: Some(cloudflare::fake::ACCOUNT.into()),
            hostname: "https://hub.example.com".into(),
            api_token: herder_protocol::SecretValue::new(cloudflare::fake::TOKEN),
        };
        for _ in 0..200 {
            if data_dir.join("control.sock").exists() || task.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!task.is_finished(), "{:?}", task.await);
        let Response::Tunnel {
            tunnel: Some(mut status),
        } = control(data_dir.clone(), set_up).await
        else {
            panic!("the tunnel was not set up");
        };
        assert_eq!(status.url, "wss://hub.example.com");
        for _ in 0..400 {
            if status.state == RouteState::Up {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            let Response::Tunnel { tunnel: Some(now) } =
                control(data_dir.clone(), Request::TunnelStatus).await
            else {
                panic!("no tunnel");
            };
            status = now;
        }
        assert_eq!(status.state, RouteState::Up, "{status:?}");

        // The fake edge: what Cloudflare routes hub.example.com to, as an edge and
        // cloudflared would deliver a client's WebSocket there.
        let route = fake.held().route("hub.example.com").unwrap();
        let address = route.strip_prefix("http://").unwrap().to_owned();
        let stream = tokio::net::TcpStream::connect(&address).await.unwrap();
        let request = format!("ws://{address}/").into_client_request().unwrap();
        let (_ws, response) = tokio_tungstenite::client_async(request, stream)
            .await
            .unwrap();
        assert_eq!(response.status(), 101);

        // The hub runs cloudflared with the tunnel's token, and names the hostname to devices.
        let token = data_dir.join("cloudflare/cloudflared.token");
        for _ in 0..400 {
            if std::fs::read_to_string(&token).is_ok_and(|text| !text.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            std::fs::read_to_string(&token).unwrap().trim(),
            "token-of-tunnel1"
        );
        let Response::Address { addresses, .. } = control(data_dir.clone(), Request::Address).await
        else {
            panic!("no address");
        };
        assert!(
            addresses.contains(&"wss://hub.example.com".to_owned()),
            "{addresses:?}"
        );

        // Removed, and gone in Cloudflare.
        let Response::Tunnel { .. } = control(data_dir.clone(), Request::TunnelRemove).await else {
            panic!("the tunnel was not removed");
        };
        for _ in 0..400 {
            if fake.held().route("hub.example.com").is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(fake.held().route("hub.example.com"), None);

        shutdown.cancel();
        task.await.unwrap().unwrap();
    }
}
