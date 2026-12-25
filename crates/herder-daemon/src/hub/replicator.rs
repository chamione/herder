//! The host maintains control and journal backup on independent connections to the hub.
//!
//! It connects as a paired device, takes the hub's cursors from its hello, sends each
//! session's summary and the events after its cursor, then follows the journal as it grows.
//! It reads the journal on its own and learns of new events through [`WakeOnEvent`], which
//! only wakes it, so a slow or unreachable hub never holds up a session. When the hub is
//! unreachable it retries with a backoff of up to [`BACKOFF_CAP`]. When the host backs up
//! images (`[hub] attachments`), every image a batch's prompts carried goes just ahead of
//! the batch; otherwise none does. While connected, it carries the host's secret requests
//! too ([`HostSecrets`]), its schedule commands ([`HubCommands`]) and the skill library
//! ([`super::host_skills`]), and, unless `[hub] relay` is off, opens this host's end of every
//! relay stream the hub asks for, so clients reach the host through the hub
//! (`docs/hub-relay.md`).
//!
//! The `[hub]` table's switches say which of the two it does: with `backup` off it sends the
//! hub nothing of the journal, and with `secrets` off it carries no secret requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use herder_client_core::auth::{DeviceKey, client_config};
use herder_protocol::{
    Account, ArtifactEditId, ArtifactEditStatus, Attachment, AttachmentData, Batch, DeviceId,
    Event, FetchedSecret, HostFacts, HostHello, HostMessage, HostSecretFetch, HubHello, HubMessage,
    Item, ItemId, JournalRecord, MAX_BATCH_EVENTS, PersonId, PersonalAgentCommand,
    PersonalAgentOutcome, PlacedSessionOutcome, PlacedSessionResult, REPLICATION_VERSION,
    RejectReason, RelayGrant, RunOffer, ScheduleCommand, ScheduleCommandOutcome, SecretError,
    SecretFetch, SecretInfo, Seq, SessionHead, SessionId, SessionStatus, SessionSummary,
};
use tokio::sync::mpsc::{Receiver, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::artifacts::Upload;
use super::client::{self, LastHeard, Ws};
use super::host_secrets::{Ask, HostSecrets};
use super::host_skills::SkillsSync;
use super::hub_commands::{self, HubCommands};
use super::pin;
use super::route::HubRoute;
use super::store::SecretUse;
use super::{BUILD, cloudflare_relay};
use crate::config::HubConfig;
use crate::data_dir::write_private;
use crate::session::artifact_edit::ArtifactEdits;
use crate::session::hub_work::HubWork;
use crate::session::hub_work::PlacedStart;
use crate::session::{EventSink, SessionManager};
use crate::ws::{Host, Relayed};

/// File in the data dir holding the key this host pairs with the hub as.
const DEVICE_FILE: &str = "hub-device.pem";

/// Time to connect and get the hub's hello.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// First wait before reconnecting; it doubles on every failed attempt up to [`BACKOFF_CAP`].
const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Longest wait between attempts to reach the hub.
pub const BACKOFF_CAP: Duration = Duration::from_secs(60);

/// How often an idle connection is pinged.
const KEEPALIVE: Duration = Duration::from_secs(5);

/// How often sessions other hosts took over are checked for again, until that is settled.
const RELEASE_RETRY: Duration = Duration::from_secs(20);

/// Silence after which the hub is taken for gone and the connection dropped, whatever the
/// replicator waits on then: a write into a tunnel that went silent waits for good.
const SILENCE: Duration = Duration::from_secs(15);

/// Bound the bytes between round trips across all sessions. An indivisible event,
/// attachment or summary larger than this travels alone.
const WINDOW_BYTES: usize = 256 * 1024;

/// Passes everything on to `next`, and wakes the replicator on every durable event.
pub struct WakeOnEvent {
    /// Where everything goes on to.
    pub next: Arc<dyn EventSink>,
    /// Notified on every event.
    pub notify: Arc<Notify>,
}

impl EventSink for WakeOnEvent {
    fn event(&self, event: &Event) {
        self.next.event(event);
        self.notify.notify_one();
    }

    fn snapshot(&self, session_id: &SessionId, item: &Item) {
        self.next.snapshot(session_id, item);
    }

    fn delta(&self, session_id: &SessionId, item_id: &ItemId, text: &str) {
        self.next.delta(session_id, item_id, text);
    }

    fn sessions_changed(&self, sessions: &[SessionHead]) {
        // A project resolved by discovery changes summaries without an event.
        self.notify.notify_one();
        self.next.sessions_changed(sessions);
    }

    fn accounts_changed(&self, accounts: &[Account]) {
        self.next.accounts_changed(accounts);
    }
}

/// Streams a host's sessions to its hub.
pub struct Replicator {
    /// Where the hub is and how it is pinned.
    pub hub: HubConfig,
    /// The key this host pairs with the hub as; see [`Replicator::device_key`].
    pub device: DeviceKey,
    /// This host.
    pub host: Host,
    /// Whose journals are replicated.
    pub sessions: SessionManager,
    /// Notified when the journal grows; see [`WakeOnEvent`].
    pub changed: Arc<Notify>,
    /// The host's secret requests, sent while connected.
    pub secrets: Arc<HostSecrets>,
    /// The host's schedule commands, sent while connected.
    pub commands: Arc<HubCommands>,
    /// Serves the clients the hub relays to this host, once the daemon's server is up;
    /// until then, and for a host that runs none, the hub's requests go unanswered.
    pub relayed: Arc<OnceLock<Relayed>>,
    /// The way to the hub through its WireGuard, when its address cannot be reached.
    pub route: Arc<HubRoute>,
}

impl Replicator {
    /// The device key in `data_dir`, created the first time.
    pub fn device_key(data_dir: &Path) -> Result<DeviceKey> {
        let path = data_dir.join(DEVICE_FILE);
        match std::fs::read_to_string(&path) {
            Ok(pem) => {
                DeviceKey::from_pem(&pem).with_context(|| format!("reading {}", path.display()))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let key = DeviceKey::generate()?;
                write_private(data_dir, DEVICE_FILE, key.to_pem().as_bytes())?;
                Ok(key)
            }
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Replicates until `shutdown`, reconnecting whenever the connection fails.
    pub async fn run(self, shutdown: CancellationToken) {
        let connector = match client_config(&self.hub.fingerprint, &self.device) {
            Ok(config) => TlsConnector::from(Arc::new(config)),
            Err(err) => return warn!("cannot replicate to the hub: {err:#}"),
        };
        // The hub's token for its Cloudflare relay, kept across connections to the hub: the
        // relay reaches this host while the hub is down too.
        let grants = tokio::sync::watch::Sender::new(None);
        if self.hub.relay {
            tokio::spawn(cloudflare_relay::machine(
                self.host.id.clone(),
                grants.subscribe(),
                self.serve_relayed(),
                shutdown.child_token(),
            ));
        }
        // The hub carries this host's children on other machines.
        self.sessions.remote_children().link(self.host.id.clone());
        // Pair exactly once, then let each socket retry without dropping its sibling.
        let ready = Notify::new();
        let (child_messages, received) = tokio::sync::mpsc::unbounded_channel();
        tokio::select! {
            () = shutdown.cancelled() => {},
            () = self.control(&connector, &grants, &ready, &child_messages) => {},
            () = self.take_child_messages(received) => {},
            () = self.backups(&connector, &ready), if self.hub.backup => {},
        }
    }

    async fn control(
        &self,
        connector: &TlsConnector,
        grants: &tokio::sync::watch::Sender<Option<RelayGrant>>,
        ready: &Notify,
        child_messages: &UnboundedSender<HubMessage>,
    ) {
        let mut attempt = 0;
        loop {
            let mut connected = false;
            let result = self
                .connection(connector, &mut connected, grants, ready, child_messages)
                .await;
            if connected {
                attempt = 0;
            }
            let wait = backoff(attempt);
            let err = result
                .err()
                .unwrap_or_else(|| anyhow!("the hub closed the connection"));
            // Sessions missing their hub accounts say why.
            self.secrets.hub_failed(format!("{err:#}"));
            if attempt == 0 {
                warn!(hub = %self.hub.address, "hub control paused, retrying in {wait:?}: {err:#}");
            } else {
                debug!(hub = %self.hub.address, "cannot reach the hub, retrying in {wait:?}: {err:#}");
            }
            attempt += 1;
            tokio::time::sleep(wait).await;
        }
    }

    /// Connects once and exchanges hellos, pairing with the hub's code if this host is not
    /// paired yet, then hangs up: whether the hub takes this host.
    pub(super) async fn check(&self) -> Result<()> {
        let config = client_config(&self.hub.fingerprint, &self.device)?;
        let connector = TlsConnector::from(Arc::new(config));
        let (mut ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, self.connect(&connector, false))
            .await
            .map_err(|_| anyhow!("no answer in {CONNECT_TIMEOUT:?}"))??;
        let _ = ws.close(None).await;
        Ok(())
    }

    /// Control is ready as soon as the authenticated hello completes.
    async fn connection(
        &self,
        connector: &TlsConnector,
        connected: &mut bool,
        grants: &tokio::sync::watch::Sender<Option<RelayGrant>>,
        ready: &Notify,
        child_messages: &UnboundedSender<HubMessage>,
    ) -> Result<()> {
        let (mut ws, hello) =
            tokio::time::timeout(CONNECT_TIMEOUT, self.connect(connector, false)).await??;
        *connected = true;
        ready.notify_one();
        grants.send_replace(hello.relay_grant);
        info!(hub = %self.hub.address, wireguard = %self.route.used(), "hub control connected");
        let artifact_publication = hello.artifact_publication;
        let mut link = Link::default();
        let mut uploads = if artifact_publication && self.hub.backup {
            self.prepare_uploads(self.sessions.hub_publications().connect())
        } else {
            tokio::sync::mpsc::channel(1).1
        };
        // Without secrets, no request ever comes: the sender drops with this statement.
        let (_attached, mut asks) = if self.hub.secrets {
            let (attached, asks) = self.secrets.attach();
            (Some(attached), asks)
        } else {
            (None, tokio::sync::mpsc::unbounded_channel().1)
        };
        // Schedule commands go whatever the switches say: the hub authorizes each.
        let (_attached_commands, mut commands) = self.commands.attach();
        // So do skill library writes, and the hub's library comes back.
        let skills = self.sessions.skills().cloned();
        let (_attached_skills, mut forwards) = match &skills {
            Some(skills) => {
                let (attached, forwards) = skills.attach();
                (Some(attached), forwards)
            }
            None => (None, tokio::sync::mpsc::unbounded_channel().1),
        };
        let mut skills_sync = SkillsSync::new(skills.clone());
        // A host that publishes artifacts runs its owners' edits too, if it runs any.
        let mut editing = if artifact_publication && self.hub.backup {
            self.sessions.artifact_edits().cloned().map(Editing::new)
        } else {
            None
        };
        if let Some(editing) = &mut editing {
            editing.send_editors(&mut ws).await?;
        }
        // A host that takes hub work tells the hub what it is and has, and keeps the runs it
        // holds.
        let mut working = self.sessions.hub_work().cloned().map(Working::new);
        let mut facts = if let Some(working) = &mut working {
            working.connected(&self.sessions, &mut ws).await?;
            working.watch_facts(&self.sessions)
        } else {
            tokio::sync::mpsc::channel(1).1
        };
        // Children on other machines: what waits for the hub goes now, and as it comes.
        let children = Arc::clone(self.sessions.remote_children());
        let _carrying = children.connect();
        let mut child_news = children.subscribe();
        child_news.mark_unchanged();
        for message in children.outbox() {
            send(&mut ws, message).await?;
        }
        let mut keepalive = tokio::time::interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);

        let mut heard = Instant::now();
        let bytes_heard = LastHeard::of(&ws);
        loop {
            // Every turn on the connection ends by the time the hub has been silent for
            // `SILENCE`, so a link that died without a word, a write waiting on it included, is
            // noticed and dialled again.
            let mut deadline = heard + SILENCE;

            let turn = async {
                tokio::select! {
                    Some(ask) = asks.recv() => send(&mut ws, link.ask(ask)).await?,
                    Some(ask) = commands.recv() => send(&mut ws, link.carry(ask)).await?,
                    Some(forward) = forwards.recv() => {
                        send(&mut ws, skills_sync.forward(forward)).await?;
                    }
                    Some(prepared) = uploads.recv() => {
                        let (summary, upload) = prepared?;
                        // The publisher may have given up while the journal was busy, and
                        // publishes anew: this version must not land too.
                        if !upload.answer.is_closed() {
                            // Ownership must be visible before the hub accepts the publication,
                            // even if backup hasn't reached this new session yet.
                            if let Some(summary) = summary {
                                send(&mut ws, HostMessage::Session(summary)).await?;
                            }
                            send(&mut ws, link.upload(upload)).await?;
                        }
                    }
                    () = Editing::changed(&mut editing) => {
                        if let Some(editing) = &mut editing {
                            editing.send_statuses(&mut ws).await?;
                        }
                    }
                    () = Working::changed(&mut working) => {
                        if let Some(working) = &mut working {
                            working.send_updates(&mut ws).await?;
                        }
                    }
                    Some(facts) = facts.recv() => {
                        if let Some(working) = &mut working {
                            working.send_facts(facts, &mut ws).await?;
                        }
                    }
                    Ok(()) = child_news.changed() => {
                        for message in children.outbox() {
                            send(&mut ws, message).await?;
                        }
                    }
                    _ = keepalive.tick() => {
                        // Updates no one acknowledged go again.
                        for message in children.outbox() {
                            send(&mut ws, message).await?;
                        }
                        if let Some(editing) = &mut editing {
                            editing.send_editors(&mut ws).await?;
                        }
                        if let Some(working) = &mut working {
                            working.renew_due(&mut ws).await?;
                        }
                        ws.send(Message::Ping(Default::default())).await?;
                    }

                    frame = ws.next() => {
                        heard = Instant::now();
                        let frame = frame.context("the hub closed the connection")??;
                        self.secrets.hub_answered();
                        match frame {
                            Message::Text(text) => match serde_json::from_str(&text)? {
                                HubMessage::ProviderLogins { logins } => {
                                    self.secrets.set_provider_logins(logins);
                                }
                                HubMessage::Skills { skills } => {
                                    for upload in skills_sync.library(skills).await {
                                        send(&mut ws, upload).await?;
                                    }
                                }
                                HubMessage::SkillWriteResult(result) => {
                                    skills_sync.result(result).await;
                                }
                                HubMessage::RelayOpen { stream_id, device_id } => {
                                    self.open_relay(connector, stream_id, device_id);
                                }
                                HubMessage::RelayGrant { grant } => {
                                    grants.send_replace(grant);
                                }
                                HubMessage::SignInChallenge { request_id, device } => {
                                    // Not served yet, the host has no challenge to give: the
                                    // hub leaves it out.
                                    let challenge = self.relayed.get().and_then(|relayed| relayed.challenge(&device));
                                    if let Some(challenge) = challenge {
                                        send(&mut ws, HostMessage::SignInChallenge { request_id, challenge }).await?;
                                    }
                                }
                                HubMessage::EditArtifact(edit) => {
                                    if let Some(editing) = &mut editing {
                                        editing.sent.remove(&edit.edit_id);
                                        self.sessions.take_artifact_edit(edit);
                                    }
                                }
                                HubMessage::OfferRun(offer) => {
                                    let answer = match &working {
                                        Some(working) => working.offered(&self.sessions, offer),
                                        None => HostMessage::DeclineRun { run_id: offer.run_id },
                                    };
                                    send(&mut ws, answer).await?;
                                }
                                HubMessage::RunLease { run_id, .. } => {
                                    if let Some(working) = &working {
                                        working.work.leased(&self.sessions, &run_id);
                                    }
                                }
                                HubMessage::RunWithdrawn { run_id } => {
                                    if let Some(working) = &working {
                                        working.work.withdrawn(&self.sessions, &run_id);
                                    }
                                }
                                message @ (HubMessage::StartPlacedSession(_)
                                | HubMessage::StartPersonalAgent(_)) => {
                                    let placed = PlacedStart::of(message);
                                    match (&working, placed) {
                                        (Some(working), Some(placed)) => working.work.start_placed(&self.sessions, placed),
                                        (None, Some(placed)) => {
                                            let refused = PlacedSessionResult {
                                                placement_id: placed.placement_id().clone(),
                                                outcome: PlacedSessionOutcome::Refused {
                                                    message: "this machine takes no hub work".into(),
                                                },
                                            };
                                            send(&mut ws, HostMessage::PlacedSessionStarted(refused)).await?;
                                        }
                                        (_, None) => {}
                                    }
                                }
                                message @ (HubMessage::SpawnChild(_)
                                | HubMessage::ChildSpawnResult(_)
                                | HubMessage::ChildCommand(_)
                                | HubMessage::ChildCommandResult(_)
                                | HubMessage::ChildUpdate(_)
                                | HubMessage::ChildUpdateAck(_)) => {
                                    // Taken beside the connection. The receiver lives as
                                    // long as the replicator, so this cannot fail.
                                    let _ = child_messages.send(message);
                                }
                                message @ (HubMessage::HubSessions(_)
                                | HubMessage::SessionMessage(_)
                                | HubMessage::SessionMessageResult(_)
                                | HubMessage::SessionAnswer(_)
                                | HubMessage::SessionAnswerResult(_)) => {
                                    self.sessions.hub_session_message(message).await;
                                }
                                message @ (HubMessage::AgentPrompt(_)
                                | HubMessage::AgentPromptResult(_)
                                | HubMessage::AgentPost(_)
                                | HubMessage::AgentStop(_)) => {
                                    self.sessions.bot_agent_message(message).await;
                                }
                                message => link.receive(message)?,
                            },
                            Message::Close(_) => bail!("the hub closed the connection"),
                            _ => {}
                        }
                    }
                }
                anyhow::Ok(())
            };
            let mut turn = std::pin::pin!(turn);
            loop {
                if let Ok(turned) = tokio::time::timeout_at(deadline, &mut turn).await {
                    turned?;
                    break;
                }
                // Part of a message too large to come whole in time is a sign of life too.
                let until = bytes_heard.at() + SILENCE;
                if until <= deadline {
                    bail!("the hub stopped answering for {SILENCE:?}");
                }
                deadline = until;
            }
        }
    }

    /// Takes the hub's messages about children on other machines, in the order they came. Beside
    /// the connection, not in its turns: they write to the journal, and waiting for a slow disk
    /// there would pass for the hub's silence. One queue outlives every connection, so an
    /// update the hub sends again after a reconnect waits for the first and is not applied twice.
    async fn take_child_messages(&self, mut messages: UnboundedReceiver<HubMessage>) {
        while let Some(message) = messages.recv().await {
            self.sessions.child_message(message).await;
        }
    }

    /// Each of `uploads` with its session's summary, in order, until the receiver drops. The
    /// summary comes from the journal, so it is read beside the connection, as the facts are
    /// ([`Working::watch_facts`]).
    fn prepare_uploads(&self, mut uploads: Receiver<Upload>) -> Receiver<Result<PreparedUpload>> {
        let (prepared, ready) = tokio::sync::mpsc::channel(1);
        let (sessions, host) = (self.sessions.clone(), self.host.id.clone());
        tokio::spawn(async move {
            let preparing = async {
                while let Some(upload) = uploads.recv().await {
                    let found = sessions.summaries(&host).await.map(|summaries| {
                        let summary = summaries
                            .into_iter()
                            .find(|summary| summary.session_id == upload.file.session_id);
                        (summary, upload)
                    });
                    if prepared.send(found).await.is_err() {
                        return;
                    }
                }
            };
            tokio::select! {
                () = prepared.closed() => {},
                () = preparing => {},
            }
        });
        ready
    }

    /// Opens this host's end of the relay stream `stream_id` on a connection of its own, and
    /// serves the client the hub knows as `device` in it. Not awaited: the stream outlives
    /// this replication connection, and opening it must not hold replication up.
    fn open_relay(&self, connector: &TlsConnector, stream_id: String, device: DeviceId) {
        let Some(relayed) = self.relayed.get().filter(|_| self.hub.relay).cloned() else {
            return debug!(%stream_id, "not opening a relay stream: this host serves none");
        };
        let (hub, connector) = (self.hub.clone(), connector.clone());
        let route = Arc::clone(&self.route);
        tokio::spawn(async move {
            let accepting = client::accept_relay(&hub, &connector, &route, &stream_id);
            match tokio::time::timeout(CONNECT_TIMEOUT, accepting).await {
                Ok(Ok((stream, peer))) => relayed.serve(stream, peer, device),
                Ok(Err(err)) => info!(%stream_id, "cannot open a relay stream: {err:#}"),
                Err(_) => info!(%stream_id, "cannot open a relay stream in {CONNECT_TIMEOUT:?}"),
            }
        });
    }

    /// Serves each client that reaches this host through the hub's Cloudflare relay as one the
    /// hub relays, once the daemon's server is up.
    fn serve_relayed(&self) -> Arc<dyn Fn(cloudflare_relay::Opened) + Send + Sync> {
        let relayed = Arc::clone(&self.relayed);
        Arc::new(move |opened| match relayed.get() {
            Some(relayed) => {
                relayed.serve(opened.stream, opened.peer, DeviceId::new(opened.device));
            }
            None => debug!("not serving a relayed client: this host serves none yet"),
        })
    }

    /// Makes this host's sessions that another host took over read-only; returns whether
    /// that is settled: it worked, or the hub refused it, which no retry changes. The first
    /// refusal of a run is a warning, `refused` from then on.
    async fn release_recovered(&self, refused: &mut bool) -> bool {
        let released = release_recovered(
            &self.hub,
            &self.device,
            &self.route,
            &self.host,
            &self.sessions,
        );
        match released.await {
            Ok(()) => true,
            Err(err) if retries(&err) => {
                warn!("cannot check for sessions other hosts took over: {err:#}");
                false
            }
            Err(err) => {
                if std::mem::replace(refused, true) {
                    debug!("not checking for sessions other hosts took over: {err:#}");
                } else {
                    warn!(
                        "not checking for sessions other hosts took over until the next \
                         connection to the hub: {err:#}"
                    );
                }
                true
            }
        }
    }

    /// Backups reuse the paired identity but never install or clear control state.
    async fn connect(&self, connector: &TlsConnector, backup_only: bool) -> Result<(Ws, HubHello)> {
        let mut ws = client::dial(&self.hub, connector, &self.route).await?;
        let (fingerprint, addresses) = self.relayed.get().map_or((None, Vec::new()), |relayed| {
            let (fingerprint, addresses) = relayed.card();
            (Some(fingerprint), addresses)
        });
        let hello = HostMessage::Hello(HostHello {
            backup_only,
            fingerprint,
            addresses,
            replication_version: REPLICATION_VERSION,
            host_id: self.host.id.clone(),
            host_name: self.host.name.clone(),
            build: BUILD.to_owned(),
            pairing_code: if backup_only {
                None
            } else {
                self.hub.pairing_code.clone()
            },
            attachments_cap: self.hub.images_cap(),
            relay: !backup_only && self.hub.relay,
            cloudflare_relay: !backup_only && self.hub.relay,
            wireguard_key: self
                .route
                .public_key()
                .inspect_err(|err| warn!("cannot make a WireGuard key for the hub: {err:#}"))
                .ok(),
        });
        ws.send(Message::text(serde_json::to_string(&hello)?))
            .await?;
        loop {
            let text = match ws.next().await {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Close(_))) | None => bail!("the hub closed the connection"),
                Some(Ok(_)) => continue,
                Some(Err(err)) => return Err(err.into()),
            };
            return match serde_json::from_str(&text)? {
                HubMessage::Hello(mut hello)
                    if hello.replication_version == REPLICATION_VERSION =>
                {
                    if backup_only {
                        return Ok((ws, hello));
                    }
                    let through = hello.cliproxyapi_relay.then(|| {
                        pin::Through::new(
                            self.hub.clone(),
                            connector.clone(),
                            Arc::clone(&self.route),
                        )
                    });
                    self.secrets
                        .set_cliproxyapi(hello.cliproxyapi.take(), through);
                    if let Err(err) = self
                        .route
                        .set_enrollment(&self.hub.fingerprint, hello.wireguard.take())
                    {
                        warn!("cannot keep the hub's WireGuard enrollment: {err:#}");
                    }
                    Ok((ws, hello))
                }
                HubMessage::Hello(hello) => Err(anyhow!(
                    "the hub speaks replication {}, this host {REPLICATION_VERSION}",
                    hello.replication_version
                )),
                HubMessage::Error { error } => Err(anyhow!("the hub refused: {}", error.message)),
                _ => Err(anyhow!("the hub did not say hello")),
            };
        }
    }

    async fn backups(&self, connector: &TlsConnector, ready: &Notify) {
        ready.notified().await;
        let mut refused = false;
        let mut attempt = 0;
        loop {
            let start = Instant::now();
            let result = self.backup(connector, &mut refused).await;
            if start.elapsed() >= BACKOFF_CAP {
                attempt = 0;
            }
            let wait = backoff(attempt);
            warn!(hub = %self.hub.address, "backup paused, retrying in {wait:?}: {result:?}");
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    async fn backup(&self, connector: &TlsConnector, refused: &mut bool) -> Result<()> {
        let (mut ws, hello) =
            tokio::time::timeout(CONNECT_TIMEOUT, self.connect(connector, true)).await??;
        let mut backup = Backup::new(hello);
        let mut released = self.release_recovered(refused).await;
        let mut retry = tokio::time::interval_at(Instant::now() + RELEASE_RETRY, RELEASE_RETRY);
        loop {
            self.pump(&mut ws, &mut backup).await?;
            if backup.bytes > 0 {
                backup.fence(&mut ws).await?;
            }
            // Notifications reduce latency. A keepalive also reconciles the snapshot
            // in case a journal or project change happened without a notification.
            let more = std::mem::take(&mut backup.more);
            tokio::select! {
                () = self.changed.notified() => {},
                () = tokio::task::yield_now(), if more => {},
                _ = retry.tick(), if !released => released = self.release_recovered(refused).await,
                () = tokio::time::sleep(KEEPALIVE) => backup.fence(&mut ws).await?,
                frame = ws.next() => match frame.context("backup closed")?? {
                    Message::Ping(_) | Message::Pong(_) => {},
                    _ => bail!("backup interrupted"),
                },
            }
        }
    }

    /// One batch per session per pass, including when a single journal is far behind.
    async fn pump(&self, ws: &mut Ws, backup: &mut Backup) -> Result<()> {
        for (i, summary) in self
            .sessions
            .summaries(&self.host.id)
            .await?
            .into_iter()
            .enumerate()
        {
            if i % 64 == 0 {
                tokio::task::yield_now().await;
            }
            let session_id = summary.session_id.clone();
            let head = summary.head_seq;
            if let Some(message) = backup.changed(summary)? {
                backup.write(ws, message).await?;
            }
            if backup.stopped.contains(&session_id) {
                continue;
            }
            let sent = backup.acked.get(&session_id).copied().unwrap_or(0);
            if sent > head {
                warn!(%session_id, "hub cursor {sent} exceeds local head {head}");
                backup.stopped.insert(session_id);
                continue;
            }
            if sent < head {
                let mut events = self
                    .sessions
                    .read_records_since(&session_id, sent, MAX_BATCH_EVENTS)
                    .await?;
                // Never split a journal record. Count the encoded bytes, including raw JSON.
                let mut size = 0;
                for (i, event) in events.iter().enumerate() {
                    size += serde_json::to_vec(event)?.len() + 1;
                    if i > 0 && size > WINDOW_BYTES {
                        events.truncate(i);
                        break;
                    }
                }
                let Some(last) = events.last().map(|event| event.seq) else {
                    continue;
                };
                let images = if self.hub.attachments {
                    attachments(&events)
                } else {
                    Vec::new()
                };
                for attachment in images {
                    match self
                        .sessions
                        .attachment_data(&session_id, &attachment)
                        .await
                    {
                        Ok(data) => {
                            let image = AttachmentData {
                                session_id: session_id.clone(),
                                attachment,
                                data,
                            };
                            backup.write(ws, HostMessage::Attachment(image)).await?;
                        }
                        // The hub never gets an image this host lost; its journal still
                        // names it.
                        Err(error) => warn!(
                            %session_id,
                            attachment_id = %attachment.attachment_id,
                            "an image is not replicated: {}",
                            error.message
                        ),
                    }
                }

                backup
                    .write(
                        ws,
                        HostMessage::Batch(Batch {
                            session_id: session_id.clone(),
                            events,
                        }),
                    )
                    .await?;
                backup.pending.push((session_id, last, head));
            }
        }
        Ok(())
    }
}

async fn next_reply(ws: &mut Ws) -> Result<HubMessage> {
    loop {
        match ws.next().await.context("backup closed")?? {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Ping(_) | Message::Pong(_) => {}
            _ => bail!("backup interrupted"),
        }
    }
}

#[derive(Default)]
struct Backup {
    acked: HashMap<SessionId, Seq>,
    stopped: HashSet<SessionId>,
    published: BTreeMap<SessionId, String>,
    bytes: usize,
    /// Expected replies in send order, with the batch end and the local head.
    pending: Vec<(SessionId, Seq, Seq)>,
    more: bool,
}

impl Backup {
    fn new(hello: HubHello) -> Self {
        Self {
            acked: hello
                .acked
                .into_iter()
                .map(|c| (c.session_id, c.after_seq))
                .collect(),
            published: hello.summary_hashes,
            ..Self::default()
        }
    }

    fn changed(&mut self, summary: SessionSummary) -> Result<Option<HostMessage>> {
        let hash = super::summary_hash(&summary)?;
        if self.published.get(&summary.session_id) == Some(&hash) {
            return Ok(None);
        }
        self.published.insert(summary.session_id.clone(), hash);
        Ok(Some(HostMessage::Session(summary)))
    }

    async fn write(&mut self, ws: &mut Ws, message: HostMessage) -> Result<()> {
        let text = serde_json::to_string(&message)?;
        if self.pending.len() >= 32 || (self.bytes > 0 && self.bytes + text.len() > WINDOW_BYTES) {
            self.fence(ws).await?;
        }
        self.bytes += text.len();
        tokio::time::timeout(SILENCE, ws.send(Message::text(text))).await??;
        Ok(())
    }

    /// The hub reads in order. A pong bounds queued bytes but never advances an event cursor.
    async fn fence(&mut self, ws: &mut Ws) -> Result<()> {
        tokio::time::timeout(SILENCE, async {
            ws.send(Message::Ping(Default::default())).await?;
            for (session_id, last, head) in self.pending.drain(..) {
                let reply = next_reply(ws).await?;

                match reply {
                    HubMessage::Ack(cursor)
                        if cursor.session_id == session_id && cursor.after_seq >= last =>
                    {
                        self.more |= cursor.after_seq < head;
                        self.acked.insert(session_id, cursor.after_seq);
                    }
                    HubMessage::Rejected { cursor, reason } if cursor.session_id == session_id => {
                        match reason {
                            RejectReason::Gap => {
                                self.acked.insert(session_id, cursor.after_seq);
                                self.more = true;
                            }
                            RejectReason::Conflict => {
                                warn!(%session_id, "the hub holds a different history");
                                self.stopped.insert(session_id);
                            }
                        }
                    }
                    _ => bail!("unexpected backup response"),
                }
            }
            loop {
                match ws.next().await.context("backup closed")?? {
                    Message::Pong(_) => return Ok(()),
                    Message::Ping(_) => {}
                    _ => bail!("expected a backup pong"),
                }
            }
        })
        .await??;
        self.bytes = 0;
        Ok(())
    }
}

/// A connection's side of this host's artifact edits.
struct Editing {
    edits: Arc<ArtifactEdits>,
    changes: tokio::sync::watch::Receiver<u64>,
    /// The editors last sent.
    editors: Option<Vec<PersonId>>,
    /// The status of each edit as the hub last heard it, or as it stood on connecting.
    sent: HashMap<ArtifactEditId, ArtifactEditStatus>,
}

impl Editing {
    fn new(edits: Arc<ArtifactEdits>) -> Self {
        let mut changes = edits.subscribe();
        changes.mark_unchanged();
        // What changed while the hub was away goes when the hub sends those edits again.
        let sent = edits.statuses().into_iter().collect();
        Self {
            edits,
            changes,
            editors: None,
            sent,
        }
    }

    /// Returns when a status changed; never without edits.
    async fn changed(editing: &mut Option<Self>) {
        let Some(editing) = editing else {
            return std::future::pending().await;
        };
        if editing.changes.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Tells the hub this host's owners when they changed.
    async fn send_editors(&mut self, ws: &mut Ws) -> Result<()> {
        let mut people = self.edits.editors();
        people.sort();
        if self.editors.as_ref() != Some(&people) {
            self.editors = Some(people.clone());
            send(ws, HostMessage::ArtifactEditors { people }).await?;
        }
        Ok(())
    }

    /// Sends every status the hub has not heard.
    async fn send_statuses(&mut self, ws: &mut Ws) -> Result<()> {
        for (edit_id, status) in self.edits.statuses() {
            if self.sent.get(&edit_id) != Some(&status) {
                self.sent.insert(edit_id.clone(), status.clone());
                send(ws, HostMessage::ArtifactEditStatus { edit_id, status }).await?;
            }
        }
        Ok(())
    }
}

/// A connection's side of the work the hub hands this host.
struct Working {
    work: Arc<HubWork>,
    changes: tokio::sync::watch::Receiver<u64>,
    /// The facts last sent.
    facts: Option<HostFacts>,
    /// When the leases this host holds were last renewed.
    renewed: Instant,
}

impl Working {
    fn new(work: Arc<HubWork>) -> Self {
        let mut changes = work.subscribe();
        changes.mark_unchanged();
        Self {
            work,
            changes,
            facts: None,
            renewed: Instant::now(),
        }
    }

    /// Returns when a run, or the hub work's settings, have news for the hub; never without
    /// hub work.
    async fn changed(working: &mut Option<Self>) {
        let Some(working) = working else {
            return std::future::pending().await;
        };
        if working.changes.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// On a new connection: first the runs whose leases ran out meanwhile stop, as the hub
    /// may have handed them to another host; then the facts, every lease this host still
    /// holds renewed, and the news the last connection did not carry.
    async fn connected(&mut self, sessions: &SessionManager, ws: &mut Ws) -> Result<()> {
        self.work.fence(sessions);
        let facts = self.work.facts(sessions).await;
        self.send_facts(facts, ws).await?;
        self.renew(ws).await?;
        self.send_updates(ws).await
    }

    /// Gathers the facts on each keepalive and each change, such as an owner's of the
    /// permission cap, until the receiver drops. Beside the connection, not in its turns: they
    /// come from the journal, and waiting for a slow disk there would pass for the hub's
    /// silence.
    fn watch_facts(&self, sessions: &SessionManager) -> Receiver<HostFacts> {
        let (found, facts) = tokio::sync::mpsc::channel(1);
        let (work, sessions) = (Arc::clone(&self.work), sessions.clone());
        let mut changes = self.changes.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = found.closed() => return,
                    _ = every.tick() => {},
                    Ok(()) = changes.changed() => {},
                }
                if found.send(work.facts(&sessions).await).await.is_err() {
                    return;
                }
            }
        });
        facts
    }

    /// On each keepalive: renews the leases when due.
    async fn renew_due(&mut self, ws: &mut Ws) -> Result<()> {
        if self.renewed.elapsed() >= super::RENEW_EVERY {
            self.renew(ws).await?;
        }
        Ok(())
    }

    /// Answers the hub's offer of a run ([`HubWork::offered`]).
    fn offered(&self, sessions: &SessionManager, offer: RunOffer) -> HostMessage {
        let heard_always_on = self.facts.as_ref().is_some_and(|facts| facts.always_on);
        self.work.offered(sessions, offer, heard_always_on)
    }

    /// Tells the hub `facts` when they changed.
    async fn send_facts(&mut self, facts: HostFacts, ws: &mut Ws) -> Result<()> {
        if self.facts.as_ref() != Some(&facts) {
            self.facts = Some(facts.clone());
            send(ws, HostMessage::HostFacts(facts)).await?;
        }
        Ok(())
    }

    async fn renew(&mut self, ws: &mut Ws) -> Result<()> {
        self.renewed = Instant::now();
        for run_id in self.work.held() {
            send(ws, HostMessage::RenewRunLease { run_id }).await?;
        }
        Ok(())
    }

    async fn send_updates(&mut self, ws: &mut Ws) -> Result<()> {
        for message in self.work.outbox() {
            send(ws, message).await?;
        }
        Ok(())
    }
}

/// A publication to send the hub, after the summary of its session.
type PreparedUpload = (Option<SessionSummary>, Upload);

/// Requests on the control connection only.
#[derive(Default)]
struct Link {
    /// Secret requests sent and not answered yet, by request id.
    pending: HashMap<u64, Pending>,
    /// The id of the last secret request sent.
    requested: u64,
}

/// Who waits for the answer to a secret request.
enum Pending {
    Artifact(tokio::sync::oneshot::Sender<Result<String, herder_protocol::ArtifactPublishRefusal>>),
    List(oneshot::Sender<Vec<SecretInfo>>),
    Fetch(oneshot::Sender<Result<Vec<FetchedSecret>, SecretError>>),
    Schedule(oneshot::Sender<ScheduleCommandOutcome>),
    PersonalAgent(oneshot::Sender<PersonalAgentOutcome>),
}

impl Pending {
    /// Whether the requester stopped waiting for the answer.
    fn abandoned(&self) -> bool {
        match self {
            Self::Artifact(answer) => answer.is_closed(),
            Self::List(answer) => answer.is_closed(),
            Self::Fetch(answer) => answer.is_closed(),
            Self::Schedule(answer) => answer.is_closed(),
            Self::PersonalAgent(answer) => answer.is_closed(),
        }
    }
}

impl Link {
    /// The id of a new request whose answer goes to `waiting`. Requests whose requester gave
    /// up, such as a publication that timed out, are forgotten here.
    fn request(&mut self, waiting: Pending) -> u64 {
        self.pending.retain(|_, waiting| !waiting.abandoned());
        self.requested += 1;
        self.pending.insert(self.requested, waiting);
        self.requested
    }

    /// The message asking the hub for `ask`, whose answer goes where `ask` says.
    fn ask(&mut self, ask: Ask) -> HostMessage {
        match ask {
            Ask::List(answer) => {
                let request_id = self.request(Pending::List(answer));
                HostMessage::ListSecrets { request_id }
            }
            Ask::Fetch {
                used,
                secrets,
                answer,
            } => {
                let request_id = self.request(Pending::Fetch(answer));
                match used {
                    SecretUse::Session(session_id) => HostMessage::FetchSecrets(SecretFetch {
                        request_id,
                        session_id,
                        secrets,
                    }),
                    SecretUse::Host(purpose) => HostMessage::FetchHostSecrets(HostSecretFetch {
                        request_id,
                        purpose,
                        secrets,
                    }),
                }
            }
        }
    }

    /// The message carrying `ask` to the hub, whose answer goes where `ask` says.
    fn carry(&mut self, ask: hub_commands::Ask) -> HostMessage {
        let person = ask.person;
        match ask.command {
            hub_commands::Carried::Schedule { command, answer } => {
                let request_id = self.request(Pending::Schedule(answer));
                HostMessage::ScheduleCommand(ScheduleCommand {
                    request_id,
                    person,
                    command,
                })
            }
            hub_commands::Carried::PersonalAgent { command, answer } => {
                let request_id = self.request(Pending::PersonalAgent(answer));
                HostMessage::PersonalAgentCommand(PersonalAgentCommand {
                    request_id,
                    person,
                    command,
                })
            }
        }
    }

    fn upload(&mut self, upload: Upload) -> HostMessage {
        let request_id = self.request(Pending::Artifact(upload.answer));
        HostMessage::PublishArtifact {
            request_id,
            version: upload.version,
            title: upload.title,
            file: upload.file,
            edit: upload.edit,
        }
    }

    fn receive(&mut self, message: HubMessage) -> Result<()> {
        match message {
            HubMessage::Ack(_) | HubMessage::Rejected { .. } => {
                bail!("backup reply on control connection")
            }
            HubMessage::Error { error } => bail!("the hub refused: {}", error.message),
            // A requester that gave up gets nothing.
            HubMessage::SecretList {
                request_id,
                secrets,
            } => {
                if let Some(Pending::List(answer)) = self.pending.remove(&request_id) {
                    let _ = answer.send(secrets);
                }
            }
            HubMessage::SecretValues {
                request_id,
                secrets,
            } => {
                if let Some(Pending::Fetch(answer)) = self.pending.remove(&request_id) {
                    let _ = answer.send(Ok(secrets));
                }
            }
            HubMessage::SecretsRefused { request_id, error } => {
                if let Some(Pending::Fetch(answer)) = self.pending.remove(&request_id) {
                    let _ = answer.send(Err(error));
                }
            }
            HubMessage::ArtifactPublished { request_id, url } => {
                if let Some(Pending::Artifact(answer)) = self.pending.remove(&request_id) {
                    let _ = answer.send(Ok(url));
                }
            }
            HubMessage::ArtifactPublishRefused { request_id, reason } => {
                if let Some(Pending::Artifact(answer)) = self.pending.remove(&request_id) {
                    let _ = answer.send(Err(reason));
                }
            }
            HubMessage::ScheduleCommandResult(result) => {
                if let Some(Pending::Schedule(answer)) = self.pending.remove(&result.request_id) {
                    let _ = answer.send(result.outcome);
                }
            }
            HubMessage::PersonalAgentCommandResult(result) => {
                if let Some(Pending::PersonalAgent(answer)) =
                    self.pending.remove(&result.request_id)
                {
                    let _ = answer.send(result.outcome);
                }
            }
            // Taken by the connection's loop, for the host's secrets and its relayed clients.
            HubMessage::ProviderLogins { .. }
            | HubMessage::RelayOpen { .. }
            | HubMessage::RelayGrant { .. }
            | HubMessage::SignInChallenge { .. }
            | HubMessage::Hello(_)
            | HubMessage::EditArtifact(_)
            | HubMessage::OfferRun(_)
            | HubMessage::RunLease { .. }
            | HubMessage::RunWithdrawn { .. }
            | HubMessage::StartPlacedSession(_)
            | HubMessage::StartPersonalAgent(_)
            | HubMessage::Skills { .. }
            | HubMessage::SkillWriteResult(_)
            | HubMessage::Unknown => {}
            // Children on other machines are taken before.
            HubMessage::SpawnChild(_)
            | HubMessage::ChildSpawnResult(_)
            | HubMessage::ChildCommand(_)
            | HubMessage::ChildCommandResult(_)
            | HubMessage::ChildUpdate(_)
            | HubMessage::ChildUpdateAck(_)
            // So are sessions on other machines.
            | HubMessage::HubSessions(_)
            | HubMessage::SessionMessage(_)
            | HubMessage::SessionMessageResult(_)
            | HubMessage::SessionAnswer(_)
            | HubMessage::SessionAnswerResult(_)
            // And bots' prompts to personal agents.
            | HubMessage::AgentPrompt(_)
            | HubMessage::AgentPromptResult(_)
            | HubMessage::AgentPost(_)
            | HubMessage::AgentStop(_) => {}
        }
        Ok(())
    }
}

/// Every image and file `records` name, in order: the prompts' and the published artifacts.
fn attachments(records: &[JournalRecord]) -> Vec<Attachment> {
    records
        .iter()
        // Only these events name attachments; skip decoding everything else.
        .filter(|record| {
            matches!(
                record.body.event_type(),
                "item_added" | "artifact_published"
            )
        })
        .flat_map(|record| record.body.decode().attachments().to_vec())
        .collect()
}

async fn send(ws: &mut Ws, message: HostMessage) -> Result<()> {
    let text = serde_json::to_string(&message)?;
    ws.send(Message::text(text))
        .await
        .context("writing to the hub")
}

/// Wait before retry `attempt` (0 for the first): doubling from [`BACKOFF_BASE`] up to
/// [`BACKOFF_CAP`].
fn backoff(attempt: u32) -> Duration {
    BACKOFF_BASE
        .saturating_mul(2u32.saturating_pow(attempt))
        .min(BACKOFF_CAP)
}

/// Whether reading the hub's session list may work on a retry after failing with `err`: not
/// once the hub refused this host the read.
pub(super) fn retries(err: &anyhow::Error) -> bool {
    err.downcast_ref::<client::Refused>().is_none()
}

/// Makes every session of this host read-only that the hub now shows on another host,
/// which took it over under the same id while this one was gone.
async fn release_recovered(
    hub: &HubConfig,
    device: &DeviceKey,
    route: &HubRoute,
    host: &Host,
    sessions: &SessionManager,
) -> Result<()> {
    let held = client::sessions(hub, device, route).await?;
    let local: HashMap<SessionId, SessionStatus> = sessions
        .sessions()
        .await?
        .into_iter()
        .map(|head| (head.session_id, head.status))
        .collect();
    for head in held {
        let (Some(holder), Some(status)) = (&head.host_id, local.get(&head.session_id)) else {
            continue;
        };
        if *holder == host.id || *status == SessionStatus::Moved {
            continue;
        }
        info!(
            session_id = %head.session_id,
            to_host = %holder,
            "another host took the session over; it is read-only here now"
        );
        sessions
            .moved_away(head.session_id.clone())
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_thousand_unchanged_summaries_need_no_replay_but_a_rename_does() {
        let mut backup = Backup::default();
        let mut summary = SessionSummary {
            session_id: SessionId::new("one"),
            project_id: herder_protocol::ProjectId::new("repo"),
            repo: "/repo".into(),
            branch: None,
            status: SessionStatus::Idle,
            prs: Vec::new(),
            parent: None,
            parent_host: None,
            task: None,
            title: None,
            summary: None,
            head_seq: 42,
            updated_at: herder_protocol::Timestamp::now(),
            chat: false,
            origin: None,
            personal_agent: None,
            schedule_run: None,
        };
        for i in 0..10_000 {
            summary.session_id = SessionId::new(i.to_string());
            backup.published.insert(
                summary.session_id.clone(),
                super::super::summary_hash(&summary).unwrap(),
            );
        }
        for i in 0..10_000 {
            summary.session_id = SessionId::new(i.to_string());
            assert!(backup.changed(summary.clone()).unwrap().is_none());
        }
        summary.title = Some("new title".into());
        assert!(backup.changed(summary).unwrap().is_some());
        assert!(backup.acked.is_empty());
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let waits: Vec<_> = (0..8).map(|attempt| backoff(attempt).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(backoff(u32::MAX), BACKOFF_CAP);
    }

    #[tokio::test(start_paused = true)]
    async fn a_publication_that_timed_out_leaves_nothing_waiting() {
        use herder_protocol::{
            ArtifactId, ArtifactVersion, ArtifactVersionId, Attachment, AttachmentData,
            AttachmentId, Bytes as FileBytes, FILE_MEDIA_TYPE,
        };

        let publications = super::super::artifacts::HostPublications::default();
        let mut uploads = publications.connect();
        let file = AttachmentData {
            session_id: SessionId::new("session"),
            attachment: Attachment {
                attachment_id: AttachmentId::new("attachment"),
                media_type: FILE_MEDIA_TYPE.to_owned(),
                size: 0,
                name: None,
            },
            data: FileBytes(Vec::new()),
        };
        let version = ArtifactVersion {
            artifact_id: ArtifactId::new("artifact"),
            version_id: ArtifactVersionId::new("version"),
            base_version_id: None,
        };
        let mut link = Link::default();
        for _ in 0..2 {
            let publication =
                publications.publish(version.clone(), "Title".to_owned(), file.clone(), None);
            let (answer, ()) = tokio::join!(publication, async {
                link.upload(uploads.recv().await.unwrap());
                assert_eq!(link.pending.len(), 1);
            });
            assert!(answer.is_err());
        }
        let (answer, _waiting) = oneshot::channel();
        link.ask(Ask::List(answer));
        assert_eq!(link.pending.len(), 1);
    }

    /// Holds the journal up from the next event on while its mutex is locked, as a slow disk
    /// does: it runs under the journal's lock.
    struct Gate(Arc<tokio::sync::Mutex<()>>);

    impl EventSink for Gate {
        fn event(&self, _: &Event) {
            drop(self.0.blocking_lock());
        }
        fn snapshot(&self, _: &SessionId, _: &Item) {}
        fn delta(&self, _: &SessionId, _: &ItemId, _: &str) {}
        fn sessions_changed(&self, _: &[SessionHead]) {}
        fn accounts_changed(&self, _: &[Account]) {}
    }

    type HubSide =
        tokio_tungstenite::WebSocketStream<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>;

    /// A hub that takes artifacts and leaves the rest to the test: each control connection a
    /// host makes, once greeted. It takes no backup.
    async fn hub(dir: &Path) -> (HubConfig, Receiver<HubSide>) {
        let tls = crate::ws::Tls::load_or_create(dir, "hub").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = HubConfig::new(
            listener.local_addr().unwrap().to_string(),
            tls.fingerprint().to_owned(),
            None,
        );
        config.relay = false;
        let (connected, connections) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                // Whatever else dials is turned away, so a host that dials again is still seen.
                let Ok(stream) = tls.acceptor().accept(tcp).await else {
                    continue;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                let Some(Ok(Message::Text(hello))) = ws.next().await else {
                    continue;
                };
                let HostMessage::Hello(hello) = serde_json::from_str(&hello).unwrap() else {
                    panic!("expected a hello");
                };
                if hello.backup_only {
                    continue;
                }
                let answer = serde_json::json!({
                    "replication_version": REPLICATION_VERSION,
                    "build": "test",
                    "acked": [],
                    "artifact_publication": true,
                });
                say(
                    &mut ws,
                    HubMessage::Hello(serde_json::from_value(answer).unwrap()),
                )
                .await;
                if connected.send(ws).await.is_err() {
                    return;
                }
            }
        });
        (config, connections)
    }

    async fn say(ws: &mut HubSide, message: HubMessage) {
        let text = serde_json::to_string(&message).unwrap();
        ws.send(Message::text(text)).await.unwrap();
    }

    /// The host's next message, or `None` for a keepalive.
    async fn hear(ws: &mut HubSide) -> Option<HostMessage> {
        loop {
            // Longer than a keepalive, shorter than the silence that ends a connection.
            let frame = tokio::time::timeout(Duration::from_secs(12), ws.next())
                .await
                .expect("the host's keepalive stopped");
            match frame.expect("the host hung up").unwrap() {
                Message::Text(text) => return Some(serde_json::from_str(&text).unwrap()),
                Message::Ping(_) => return None,
                _ => {}
            }
        }
    }

    /// The host's next message besides keepalives.
    async fn told(ws: &mut HubSide) -> HostMessage {
        loop {
            if let Some(message) = hear(ws).await {
                return message;
            }
        }
    }

    /// Two keepalives, so one that began after whatever the host was given before, and no
    /// message: what the host was given waits for the journal.
    async fn only_keepalives(ws: &mut HubSide) {
        for _ in 0..2 {
            let heard = hear(ws).await;
            assert!(heard.is_none(), "the journal is held up: {heard:?}");
        }
    }

    /// A message that takes a slow link longer than the silence that ends a connection to
    /// bring, as a placed session's images can, comes whole on the same connection.
    #[tokio::test]
    async fn a_message_that_comes_slowly_is_no_silence() {
        use tokio::io::AsyncWriteExt;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let setup = crate::session::Setup {
            store: herder_store::Store::open(dir.join("herder.db")).unwrap(),
            adapters: crate::session::Adapters::new(),
            accounts: crate::session::Accounts::new(),
            sink: Arc::new(Gate(Arc::default())),
            turn_ids: crate::session::ulid_turn_ids(),
            worktrees: crate::worktree::Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        };
        let shutdown = CancellationToken::new();
        let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
        let (config, mut connections) = hub(dir).await;
        let replicator = Replicator {
            hub: config,
            device: Replicator::device_key(dir).unwrap(),
            host: Host {
                id: herder_protocol::HostId::new("devbox"),
                name: "devbox".into(),
            },
            sessions,
            changed: Arc::default(),
            secrets: Arc::default(),
            commands: Arc::default(),
            relayed: Arc::default(),
            route: HubRoute::new(dir.to_owned(), None),
        };
        tokio::spawn(replicator.run(shutdown.clone()));
        let mut ws = tokio::time::timeout(CONNECT_TIMEOUT, connections.recv())
            .await
            .unwrap()
            .unwrap();

        // One text frame, a tenth of it every two seconds; the spaces after the JSON are part
        // of it.
        let mut text =
            serde_json::to_string(&HubMessage::ProviderLogins { logins: Vec::new() }).unwrap();
        while text.len() < 1000 {
            text.push(' ');
        }
        let mut frame = vec![0x81, 126];
        frame.extend(1000_u16.to_be_bytes());
        frame.extend(text.as_bytes());
        let started = Instant::now();
        for part in frame.chunks(frame.len().div_ceil(10)) {
            let stream = ws.get_mut();
            stream.write_all(part).await.unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        assert!(started.elapsed() > SILENCE);
        // More keepalives than came meanwhile, so the connection still stands.
        for _ in 0..started.elapsed().as_secs() / KEEPALIVE.as_secs() + 2 {
            hear(&mut ws).await;
        }
        assert!(connections.try_recv().is_err(), "the host dialled again");
        shutdown.cancel();
    }

    #[tokio::test]
    async fn a_busy_journal_holds_up_childrens_updates_and_uploads_but_not_the_keepalive() {
        use herder_protocol::{
            AccountId, ArtifactId, ArtifactVersion, ArtifactVersionId, AttachmentId,
            Bytes as FileBytes, ChildUpdate, ChildUpdateBody, EventBody, FILE_MEDIA_TYPE, HostId,
            PermissionMode, Provider, Timestamp, TurnId,
        };

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (primary, child) = (SessionId::new("primary"), SessionId::new("child"));
        let mut store = herder_store::Store::open(dir.join("herder.db")).unwrap();
        let created = EventBody::SessionCreated {
            repo: dir.display().to_string(),
            worktree: dir.display().to_string(),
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
        };
        let spawned = EventBody::ChildSpawned {
            child_session_id: child.clone(),
            host_id: Some(HostId::new("mac")),
            task: "Build".into(),
        };
        for body in [created, spawned] {
            store
                .append(herder_store::NewEvent {
                    session_id: primary.clone(),
                    at: Timestamp::now(),
                    by: None,
                    body,
                })
                .unwrap();
        }
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let setup = crate::session::Setup {
            store,
            adapters: crate::session::Adapters::new(),
            accounts: crate::session::Accounts::new(),
            sink: Arc::new(Gate(Arc::clone(&gate))),
            turn_ids: crate::session::ulid_turn_ids(),
            worktrees: crate::worktree::Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        };
        let shutdown = CancellationToken::new();
        let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
        let (config, mut connections) = hub(dir).await;
        let replicator = Replicator {
            hub: config,
            device: Replicator::device_key(dir).unwrap(),
            host: Host {
                id: HostId::new("devbox"),
                name: "devbox".into(),
            },
            sessions: sessions.clone(),
            changed: Arc::default(),
            secrets: Arc::default(),
            commands: Arc::default(),
            relayed: Arc::default(),
            route: HubRoute::new(dir.to_owned(), None),
        };
        tokio::spawn(replicator.run(shutdown.clone()));
        let mut ws = tokio::time::timeout(CONNECT_TIMEOUT, connections.recv())
            .await
            .unwrap()
            .unwrap();

        // Writing the first report to the primary's journal holds the journal up.
        let held = gate.lock().await;
        let reported = |seq| {
            HubMessage::ChildUpdate(ChildUpdate {
                child_session_id: child.clone(),
                parent_session_id: primary.clone(),
                parent_host: HostId::new("devbox"),
                seq,
                body: ChildUpdateBody::Reported {
                    turn_id: TurnId::new(format!("turn-{seq}")),
                    summary: "Done.".into(),
                    status: SessionStatus::Idle,
                },
            })
        };
        // The hub sends the first again, as after a reconnect.
        for seq in [1, 1, 2] {
            say(&mut ws, reported(seq)).await;
        }
        only_keepalives(&mut ws).await;
        let busy = tokio::time::timeout(Duration::from_millis(500), sessions.sessions()).await;
        assert!(busy.is_err(), "the journal was never held up");

        // One publisher gives up meanwhile, the next one waits.
        let publish = |artifact: &str| {
            let sessions = sessions.clone();
            let version = ArtifactVersion {
                artifact_id: ArtifactId::new(artifact),
                version_id: ArtifactVersionId::new("version"),
                base_version_id: None,
            };
            let file = AttachmentData {
                session_id: primary.clone(),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("attachment"),
                    media_type: FILE_MEDIA_TYPE.to_owned(),
                    size: 0,
                    name: None,
                },
                data: FileBytes(Vec::new()),
            };
            async move {
                let publications = sessions.hub_publications();
                publications
                    .publish(version, "Title".into(), file, None)
                    .await
            }
        };
        let given_up = tokio::time::timeout(Duration::from_millis(100), publish("given up")).await;
        assert!(given_up.is_err());
        let publishing = tokio::spawn(publish("kept"));
        only_keepalives(&mut ws).await;
        drop(held);

        // Then all of it goes, each kind in order: updates are acknowledged as they came, and
        // the hub learns whose session it is before its publication.
        let (mut acknowledged, mut published) = (Vec::new(), Vec::new());
        while acknowledged.len() < 3 || published.len() < 2 {
            match told(&mut ws).await {
                HostMessage::ChildUpdateAck(cursor) => acknowledged.push(cursor.after_seq),
                HostMessage::Session(summary) => {
                    assert_eq!(summary.session_id, primary);
                    published.push("summary".to_owned());
                }
                HostMessage::PublishArtifact {
                    request_id,
                    version,
                    ..
                } => {
                    published.push(version.artifact_id.to_string());
                    let url = "https://web.example.com/a/kept".to_owned();
                    say(&mut ws, HubMessage::ArtifactPublished { request_id, url }).await;
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert_eq!(acknowledged, [1, 1, 2]);
        assert_eq!(published, ["summary", "kept"]);
        assert!(publishing.await.unwrap().unwrap().is_some());
        let reports = sessions.read_since(&primary, 0, 100).await.unwrap();
        let reports = reports
            .iter()
            .filter(|event| matches!(event.body, EventBody::ChildReported { .. }));
        assert_eq!(reports.count(), 2, "each report is journaled once");
        assert!(connections.try_recv().is_err(), "the host dialled again");
        shutdown.cancel();
    }
}
