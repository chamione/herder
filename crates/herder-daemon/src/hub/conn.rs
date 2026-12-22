//! One connection to the hub, direct or delivered by `cloudflared` inside a tunnel's
//! frames: TLS with the peer's device certificate, then the WebSocket upgrade, whose path
//! tells an end of a relay stream ([`relay`]) from the rest, and on `/` the first message,
//! which tells a host from a client. A client is served by the daemon's client server over
//! the fleet view; a host gets the hellos, then its messages are
//! handled one at a time: an image is durable before the next is read, and a batch is
//! acknowledged once durable. An image the host's cap leaves no room for is dropped, never
//! failing the connection.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use herder_protocol::{
    ArtifactEditId, Cursor, DeviceId, HostId, HostMessage, HubHello, HubMessage, HubSkill,
    ProviderLogin, REPLICATION_VERSION, RelayGrant, RelayRoute, ReplicationError,
    ReplicationErrorCode, SkillWriteOutcome, SkillWriteResult,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::store::{self, Kept, Outcome, SecretUse};
use super::upgrade::{self, Upgrade as Upgrading};
use super::{BUILD, Shared, blocking, cliproxyapi, cloudflare_relay, relay, secrets};
use crate::auth::DeviceRole;
use crate::ws::{self, Transport, Ws, tunnel};

/// A connection whose upgrade request is read and not answered yet.
pub(super) type Upgrade = Upgrading<tokio_rustls::server::TlsStream<tunnel::Metered>>;

/// Time a peer gets for the TLS and WebSocket handshakes, and again for its hello.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Serves a connection accepted on a listen address, or, with `tunneled`, on the tunnel
/// listener, where it first takes `cloudflared`'s WebSocket upgrade.
pub(super) async fn run(
    incoming: Incoming,
    peer: SocketAddr,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    if let Incoming::Direct(stream) | Incoming::Tunneled(stream) = &incoming {
        let _ = stream.set_nodelay(true);
        // A relay stream's peer that is gone must not hold the other end's connection open.
        if let Err(err) = ws::notice_a_gone_peer(stream) {
            debug!(%peer, "cannot set the socket's keepalive: {err}");
        }
        #[cfg(target_os = "linux")]
        if let Err(err) = ws::hold_back_unsent(stream) {
            debug!(%peer, "cannot limit the socket's unsent bytes: {err}");
        }
    }
    let opened = tokio::select! {
        () = cancel.cancelled() => return,
        opened = tokio::time::timeout(HANDSHAKE_TIMEOUT, open(&shared, incoming, peer)) => opened,
    };
    serve_opened(opened, peer, shared, cancel).await;
}

/// Serves a connection the relay Worker delivered in `frames`, counted by `pass` until it
/// authenticated, exactly as one from the tunnel listener.
pub(super) async fn run_relayed(
    frames: Box<dyn tunnel::Io>,
    pass: tunnel::Pass,
    peer: SocketAddr,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    let opening = secure(&shared, Transport::Relay(frames), pass);
    let opened = tokio::select! {
        () = cancel.cancelled() => return,
        opened = tokio::time::timeout(HANDSHAKE_TIMEOUT, opening) => opened,
    };
    serve_opened(opened, peer, shared, cancel).await;
}

/// Serves a connection whose handshakes up to its upgrade request ended as `opened`.
async fn serve_opened(
    opened: Result<Result<(Upgrade, String, tunnel::Pass)>, tokio::time::error::Elapsed>,
    peer: SocketAddr,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    let (upgrade, device, pass) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(err)) => return info!(%peer, "handshake failed: {err:#}"),
        Err(_) => return info!(%peer, "handshake timed out"),
    };
    if upgrade.path() != "/" {
        let Some(route) = RelayRoute::parse(upgrade.path()) else {
            debug!(%peer, path = upgrade.path(), "refused an upgrade to an unknown path");
            let _ = tokio::time::timeout(Duration::from_secs(1), upgrade.refuse(404, None)).await;
            return;
        };
        return relay::serve(upgrade, route, &shared, &device, pass, peer, cancel).await;
    }
    let ws = tokio::select! {
        () = cancel.cancelled() => return,
        ws = tokio::time::timeout(HANDSHAKE_TIMEOUT, upgrade.accept(ws::ws_config())) => ws,
    };
    let mut ws = match ws {
        Ok(Ok(ws)) => ws,
        Ok(Err(err)) => return info!(%peer, "upgrade failed: {err:#}"),
        Err(_) => return info!(%peer, "upgrade timed out"),
    };
    let first = tokio::select! {
        () = cancel.cancelled() => return,
        first = tokio::time::timeout(HANDSHAKE_TIMEOUT, first_text(&mut ws)) => first,
    };
    let first = match first {
        Ok(Ok(Some(first))) => first,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => return info!(%peer, "no hello: {err:#}"),
        Err(_) => return info!(%peer, "no hello within {HANDSHAKE_TIMEOUT:?}"),
    };
    if !is_host(&first) {
        return shared
            .clients
            .serve(ws, device, first, pass, peer, cancel)
            .await;
    }
    let result = tokio::select! {
        () = cancel.cancelled() => Ok(()),
        result = serve(&mut ws, &first, &shared, &device, pass, &cancel) => result,
    };
    if let Err(err) = result {
        info!(%peer, "host connection failed: {err:#}");
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
}

/// A connection the hub took, by what carried it.
pub(super) enum Incoming {
    /// A TCP connection to one of its listeners.
    Direct(TcpStream),
    /// One `cloudflared` delivered on its tunnel listener.
    Tunneled(TcpStream),
    /// One an enrolled device opened through herder's WireGuard; its peer is the device's
    /// address inside the tunnel.
    WireGuard(herder_wireguard::TcpStream),
}

/// The handshakes of a connection up to its upgrade request, which is read and not answered
/// yet, once a gate lets it in: on a tunneled one, the upgrade from `cloudflared` first.
async fn open(
    shared: &Shared,
    incoming: Incoming,
    peer: SocketAddr,
) -> Result<(Upgrade, String, tunnel::Pass)> {
    let (transport, pass) = match incoming {
        Incoming::Tunneled(stream) => {
            let (frames, pass, _) = tunnel::accept(stream, &shared.gates.tunnel)
                .await
                .context("the tunnel's WebSocket upgrade")?;
            (Transport::Tunnel(Box::new(frames)), pass)
        }
        Incoming::Direct(stream) => (Transport::Tcp(stream), shared.gates.direct(peer)?),
        Incoming::WireGuard(stream) => (
            Transport::Relay(Box::new(stream)),
            shared.gates.direct(peer)?,
        ),
    };
    secure(shared, transport, pass).await
}

/// The TLS handshake on `transport` and the upgrade request after it, read and not answered
/// yet.
async fn secure(
    shared: &Shared,
    transport: Transport,
    pass: tunnel::Pass,
) -> Result<(Upgrade, String, tunnel::Pass)> {
    let (tls, device) = ws::secure(&shared.tls, pass.meter(transport)).await?;
    let upgrade = upgrade::read(tls).await?;
    Ok((upgrade, device, pass))
}

/// The first text frame, or `None` when the peer closes first.
async fn first_text(ws: &mut Ws) -> Result<Option<String>> {
    loop {
        let Some(frame) = ws.next().await else {
            return Ok(None);
        };
        match frame.context("reading the first message")? {
            Message::Text(text) => return Ok(Some(text.as_str().to_owned())),
            Message::Binary(_) => bail!("messages must be JSON text frames"),
            Message::Close(_) => return Ok(None),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

/// Whether a first message is a host's hello: only that one carries a replication version.
/// Read without building the message: it comes from a peer not authenticated yet, and JSON
/// parsed into a tree takes many times its size in memory.
fn is_host(first: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Hello {
        replication_version: Option<serde::de::IgnoredAny>,
    }
    serde_json::from_str::<Hello>(first).is_ok_and(|hello| hello.replication_version.is_some())
}

/// Handles the host's messages after its hello, `first`, until it closes the connection,
/// breaks the protocol or falls silent; `pass` counts a tunneled one until it authenticated.
async fn serve(
    ws: &mut Ws,
    first: &str,
    shared: &Shared,
    device: &str,
    pass: tunnel::Pass,
    cancel: &CancellationToken,
) -> Result<()> {
    let hello = match serde_json::from_str(first) {
        Ok(HostMessage::Hello(hello)) => hello,
        Ok(_) => return fail(ws, bad("the first message must be a hello")).await,
        Err(err) => return fail(ws, bad(&format!("invalid message: {err}"))).await,
    };
    let identity = match shared.auth.authenticate(
        device,
        if hello.backup_only {
            None
        } else {
            hello.pairing_code.as_deref()
        },
        &hello.build,
        DeviceRole::Host,
        cancel,
    ) {
        Ok(identity) => identity,
        Err(error) => {
            let error = ReplicationError {
                code: ReplicationErrorCode::Forbidden,
                message: error.message,
            };
            return fail(ws, error).await;
        }
    };
    drop(pass);
    if hello.replication_version != REPLICATION_VERSION {
        let answer = HubHello {
            summary_hashes: Default::default(),
            artifact_publication: false,
            replication_version: REPLICATION_VERSION,
            build: BUILD.to_owned(),
            acked: Vec::new(),
            cliproxyapi: None,
            cliproxyapi_relay: false,
            relay_grant: None,
            wireguard: None,
        };
        send(ws, HubMessage::Hello(answer)).await?;
        bail!(
            "host {} speaks replication {}, this hub {REPLICATION_VERSION}",
            hello.host_id,
            hello.replication_version
        );
    }
    let paired: Vec<DeviceId> = shared
        .auth
        .devices()
        .into_iter()
        .map(|(device, _)| device.device_id)
        .collect();
    let host = hello.host_id.clone();
    let cap = hello.attachments_cap;
    let bound = {
        let (device, host, name) = (identity.device_id.clone(), host.clone(), hello.host_name);
        blocking(&shared.store, move |store| {
            store.bind(&device, &host, &name, cap, &paired)
        })
        .await?
    };
    if !bound {
        let error = ReplicationError {
            code: ReplicationErrorCode::Forbidden,
            message: format!(
                "this device replicates as another host, or another paired device replicates \
                 as {host}; revoke that device on the hub with `herder pair --revoke`"
            ),
        };
        return fail(ws, error).await;
    }
    if hello.backup_only {
        let result = backup(ws, shared, &host, cap).await;
        // Don't lose a final update if the socket closed between refresh ticks.
        shared.fleet.refresh().await;
        shared.fleet.refresh_hosts().await;
        return result;
    }
    // Before the hello, so the host finds its key as soon as it may ask for it, and is told
    // where the proxy is only once it holds one.
    let mut proxy = None;
    // Whether the host reaches the proxy through this hub, which names no address for it.
    let mut proxy_relayed = false;
    if let (Some(keys), Some(key)) = (shared.cliproxyapi.get(), &shared.secrets_key) {
        match keys.ensure_host(&shared.store, key, &host).await {
            Ok(minted) => {
                if minted {
                    info!(host_id = %host, "CLIProxyAPI key minted for the host");
                }
                if cliproxyapi::set_name(&host).is_some() {
                    proxy = keys.endpoint().map(str::to_owned);
                    proxy_relayed = proxy.is_none();
                }
            }
            Err(err) => warn!(host_id = %host, "cannot give the host a CLIProxyAPI key: {err:#}"),
        }
    }
    info!(
        host_id = %host,
        device_id = %identity.device_id,
        build = %hello.build,

        "host connected"
    );
    // A host told where the proxy is runs its logins as accounts.
    let logins = match shared.cliproxyapi.get() {
        Some(keys) if proxy.is_some() || proxy_relayed => Some(keys.management().subscribe()),
        _ => None,
    };
    // A host that takes streams through the Cloudflare relay holds a token for it, renewed
    // on this connection.
    let mut grants = hello
        .cloudflare_relay
        .then(|| shared.cloudflare_relay.subscribe());
    let grant = grants.as_mut().and_then(|deployed| {
        deployed.mark_unchanged();
        host_grant(shared, &host)
    });
    // A host away from the hub's network reaches it through its WireGuard, with the key it
    // enrolls here on every connection.
    let wireguard = match &hello.wireguard_key {
        Some(key) => match shared
            .fleet
            .enroll_wireguard(&identity.device_id, key)
            .await
        {
            Ok(enrollment) => Some(enrollment),
            Err(error) if error.code == herder_protocol::ErrorCode::Unsupported => None,
            Err(error) => {
                warn!(host_id = %host, "cannot enroll the host's WireGuard key: {}", error.message);
                None
            }
        },
        None => None,
    };
    // Watched from before the hello, so a change after it reconnects the host.
    let mut publication = shared.web.artifacts.subscribe();
    let publishing = publication.borrow_and_update().is_some();
    let answer = HubHello {
        summary_hashes: Default::default(),
        artifact_publication: publishing,
        replication_version: REPLICATION_VERSION,
        build: BUILD.to_owned(),
        acked: Vec::new(),
        cliproxyapi: proxy,
        cliproxyapi_relay: proxy_relayed,
        relay_grant: grant,
        wireguard,
    };
    send(ws, HubMessage::Hello(answer)).await?;

    // Before the host is shown online, so it is never online without its relay.
    let mut relay = hello.relay.then(|| {
        let fingerprint = hello.fingerprint.as_ref().map(|f| f.to_ascii_lowercase());
        shared.relays.host_connected(&host, fingerprint)
    });
    let presence = shared.fleet.presence();
    let card = hello
        .fingerprint
        .clone()
        .map(|fingerprint| (fingerprint.to_ascii_lowercase(), hello.addresses.clone()));
    presence.connected(&host, card);
    shared.fleet.refresh_hosts().await;
    // A host that publishes artifacts may run their edits; it is sent them once it says
    // whose.
    let editing = shared.web.edits.get().map(|edits| {
        let (id, receiver) = edits.connect(&host);
        (Arc::clone(edits), id, receiver)
    });
    let (edits, due) = match editing {
        Some((edits, id, receiver)) => (Some((edits, id)), Some(receiver)),
        None => (None, None),
    };
    // Scheduled work goes to the host once it reports its facts.
    let (work_id, work) = shared.schedules.connect(&host);
    let state = Watched {
        logins,
        grants: &mut grants,
        due,
        work,
        publication,
        publishing,
        skills: shared.fleet.skills().subscribe(),
    };
    let result = receive(ws, shared, &host, state, &mut relay).await;
    shared.schedules.disconnect(&host, work_id);
    if let Some((edits, id)) = edits {
        edits.disconnect(&host, id);
    }
    drop(relay);
    let seen = presence.disconnected(&host);
    let device = identity.device_id.clone();
    blocking(&shared.store, move |store| store.seen(&device, seen)).await?;
    shared.fleet.refresh_hosts().await;
    info!(host_id = %host, online = presence.online(&host), "host disconnected");
    result
}

async fn store_summary(
    shared: &Shared,
    host: &HostId,
    summary: herder_protocol::SessionSummary,
) -> Result<()> {
    let host = host.clone();
    let superseded = blocking(&shared.store, move |store| {
        let superseded = store.claim(&host, &summary.session_id)?;
        store.put_summary(&host, &summary)?;
        Ok(superseded)
    })
    .await?;
    shared.supersede(superseded);

    Ok(())
}

/// A backup socket never replaces a relay registration, attaches a work queue, or
/// announces the host online. Reconnects on this socket only resume journal transfer.
async fn backup(ws: &mut Ws, shared: &Shared, host: &HostId, cap: Option<u64>) -> Result<()> {
    let mut superseded = shared.superseded.subscribe();
    let owner = host.clone();
    let (acked, summaries) = blocking(&shared.store, move |store| {
        Ok((store.cursors(&owner)?, store.summaries(&owner)?))
    })
    .await?;
    let summary_hashes = tokio::task::spawn_blocking(move || {
        summaries
            .into_iter()
            .map(|summary| {
                let hash = super::summary_hash(&summary)?;
                Ok((summary.session_id, hash))
            })
            .collect::<Result<_>>()
    })
    .await??;
    send(
        ws,
        HubMessage::Hello(HubHello {
            replication_version: REPLICATION_VERSION,
            build: BUILD.to_owned(),
            acked,
            summary_hashes,
            artifact_publication: false,
            cliproxyapi: None,
            cliproxyapi_relay: false,
            relay_grant: None,
            wireguard: None,
        }),
    )
    .await?;
    let mut dirty = false;
    let mut refresh = tokio::time::interval(Duration::from_millis(250));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut deadline = tokio::time::Instant::now() + shared.liveness;
    loop {
        let frame = tokio::select! {
            _ = refresh.tick(), if dirty => {
                shared.fleet.refresh().await;
                shared.fleet.refresh_hosts().await;
                dirty = false;
                continue;
            }
            other = superseded.recv() => match other {
                Ok(other) if other != *host => continue,
                _ => bail!("another host took over a session"),
            },
            frame = tokio::time::timeout_at(deadline, ws.next()) => frame?,
        };
        let Some(frame) = frame else { return Ok(()) };
        deadline = tokio::time::Instant::now() + shared.liveness;
        let message = match frame? {
            Message::Text(text) => serde_json::from_str(&text),
            Message::Close(_) => return Ok(()),
            Message::Binary(_) => return fail(ws, bad("expected JSON")).await,
            _ => continue,
        };
        let reply = match message {
            Ok(HostMessage::Session(summary)) => {
                store_summary(shared, host, summary).await?;
                dirty = true;
                continue;
            }
            Ok(HostMessage::Batch(batch)) => {
                let session_id = batch.session_id.clone();
                let owner = host.clone();
                let stored = blocking(&shared.store, move |store| {
                    let superseded = store.claim(&owner, &batch.session_id)?;
                    let held = store.held(&owner, &batch.session_id)?;
                    let outcome = store.append(&owner, &batch)?;
                    let current = store.recovered_to(&owner, &batch.session_id)?.is_none();
                    Ok((outcome, batch, superseded, current, held))
                })
                .await;
                match stored {
                    Ok((Outcome::Acked(after_seq), batch, superseded, current, held)) => {
                        shared.supersede(superseded);
                        if let Some(newest) = batch.events.last() {
                            shared.fleet.presence().stored(host, newest.at);
                        }
                        // A copy another host took over is kept but never shown: its session goes on
                        // elsewhere at the same seqs.
                        if current {
                            shared.fleet.publish(&batch);
                            // Only events the hub held none of are news: a re-sent batch
                            // pushes nothing again.
                            let fresh = batch.events.partition_point(|event| event.seq <= held);
                            shared
                                .pusher
                                .stored(host, &session_id, &batch.events[fresh..]);
                            shared
                                .agents
                                .stored(host, &session_id, &batch.events[fresh..]);
                        }
                        dirty = true;
                        HubMessage::Ack(Cursor {
                            session_id,
                            after_seq,
                        })
                    }
                    Ok((Outcome::Rejected { held, reason }, _, superseded, _, _)) => {
                        shared.supersede(superseded);
                        warn!(host_id = %host, %session_id, ?reason, "batch rejected");
                        HubMessage::Rejected {
                            cursor: Cursor {
                                session_id,
                                after_seq: held,
                            },
                            reason,
                        }
                    }
                    Err(err) => match err.downcast::<store::BadBatch>() {
                        Ok(bad_batch) => return fail(ws, bad(&bad_batch.to_string())).await,
                        Err(err) => return Err(err),
                    },
                }
            }
            Ok(HostMessage::Attachment(image)) => {
                let (owner, session_id) = (host.clone(), image.session_id.clone());
                let attachment_id = image.attachment.attachment_id.clone();
                let stored = blocking(&shared.store, move |store| {
                    store.put_attachment(&owner, &image, cap)
                })
                .await;
                match stored {
                    Ok(Kept::Stored { evicted }) => {
                        if evicted > 0 {
                            debug!(host_id = %host, evicted, "oldest images evicted for a new one");
                        }
                        dirty = true;
                        continue;
                    }
                    Ok(Kept::Off) => {
                        debug!(host_id = %host, %session_id, %attachment_id, "image dropped: this host backs up no images");
                        continue;
                    }
                    Ok(Kept::OverCap) => {
                        warn!(host_id = %host, %session_id, %attachment_id, "image dropped: bigger than this host's cap");
                        continue;
                    }
                    Err(err) => match err.downcast::<store::BadBatch>() {
                        Ok(bad_batch) => return fail(ws, bad(&bad_batch.to_string())).await,
                        Err(err) => return Err(err),
                    },
                }
            }
            _ => return fail(ws, bad("expected journal data")).await,
        };
        send(ws, reply).await?;
    }
}

/// What a host's connection watches besides its messages.
struct Watched<'a> {
    /// The logins of the hub's CLIProxyAPI, for a host told where the proxy is.
    logins: Option<watch::Receiver<Option<Vec<ProviderLogin>>>>,
    /// The Cloudflare relay, for a host that takes streams through it.
    grants: &'a mut Option<watch::Receiver<Option<cloudflare_relay::Deployed>>>,
    /// The artifact edits due to run on the host, once it said whose it runs.
    due: Option<mpsc::UnboundedReceiver<ArtifactEditId>>,
    /// Scheduled work for the host: offers of runs, and runs taken back.
    work: mpsc::UnboundedReceiver<HubMessage>,
    /// The published artifacts, which an owner may turn on or off.
    publication: watch::Receiver<Option<Arc<super::artifacts::Artifacts>>>,
    /// Whether the hub's hello said it publishes artifacts.
    publishing: bool,
    /// The skill library, sent after the hello and on every change.
    skills: watch::Receiver<Arc<Vec<HubSkill>>>,
}

/// Handles the host's control messages. The connection drops when an owner turns
/// artifact publication on or off, so the host's next hello says so. Sends the host its
/// logins as they are listed, the current ones first, and asks it to open its end of each
/// stream `relay` gives.
async fn receive(
    ws: &mut Ws,
    shared: &Shared,
    host: &HostId,
    watched: Watched<'_>,
    relay: &mut Option<relay::HostEnd>,
) -> Result<()> {
    let Watched {
        mut logins,
        grants,
        mut due,
        mut work,
        mut publication,
        publishing,
        mut skills,
    } = watched;
    skills.mark_changed();
    let mut renew = tokio::time::interval_at(
        tokio::time::Instant::now() + cloudflare_relay::HOST_TTL / 2,
        cloudflare_relay::HOST_TTL / 2,
    );
    if let Some(logins) = &mut logins {
        logins.mark_changed();
    }
    // Sending the host its logins is no sign of life from it.
    let mut deadline = tokio::time::Instant::now() + shared.liveness;
    // The sign-in challenges asked of the host, by request id, for their devices.
    let mut asked: HashMap<u64, tokio::sync::oneshot::Sender<herder_protocol::PasskeyChallenge>> =
        HashMap::new();
    let mut requests: u64 = 0;
    // The host's owners, as its latest facts say; none until it sends them.
    let mut owners: Vec<herder_protocol::PersonId> = Vec::new();
    loop {
        let frame = tokio::select! {
            Ok(()) = skills.changed() => {
                let library = skills.borrow_and_update().as_ref().clone();
                send(ws, HubMessage::Skills { skills: library }).await?;
                continue;
            }
            listed = next_logins(&mut logins) => {
                send(ws, HubMessage::ProviderLogins { logins: listed }).await?;
                continue;
            }
            next = next_asked(relay) => {
                match next {
                    relay::Asked::Open(relay::Open { stream_id, device_id }) => {
                        send(ws, HubMessage::RelayOpen { stream_id, device_id }).await?;
                    }
                    relay::Asked::Challenge(relay::Ask { device, answer }) => {
                        requests += 1;
                        // A device that gave up is no longer waiting.
                        asked.retain(|_, answer| !answer.is_closed());
                        asked.insert(requests, answer);
                        let request_id = requests;
                        send(ws, HubMessage::SignInChallenge { request_id, device }).await?;
                    }
                }
                continue;
            }
            () = next_grant(grants, &mut renew) => {
                let grant = host_grant(shared, host);
                send(ws, HubMessage::RelayGrant { grant }).await?;
                continue;
            }
            Some(message) = work.recv() => {
                send(ws, message).await?;
                continue;
            }
            edit_id = next_due(&mut due) => {
                if let Some(edit) = edit_message(shared, edit_id).await {
                    send(ws, HubMessage::EditArtifact(edit)).await?;
                }
                continue;
            }
            frame = tokio::time::timeout_at(deadline, ws.next()) => frame,
            changed = publication.changed() => match changed {
                Ok(()) if publication.borrow_and_update().is_some() == publishing => continue,
                Ok(()) => bail!("an owner turned artifact publication on or off"),
                // The hub is stopping.
                Err(_) => return Ok(()),
            },
        };
        let frame = match frame {
            Err(_) => bail!("the host was silent for {:?}", shared.liveness),
            Ok(None) => return Ok(()),
            Ok(Some(frame)) => frame.context("reading from the host")?,
        };
        deadline = tokio::time::Instant::now() + shared.liveness;
        shared.fleet.presence().heard(host);
        let message = match frame {
            Message::Text(text) => {
                serde_json::from_str(&text).map_err(|err| format!("invalid message: {err}"))
            }
            Message::Binary(_) => Err("messages must be JSON text frames".to_owned()),
            Message::Close(_) => return Ok(()),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
        };
        let reply = match message {
            Ok(HostMessage::Hello(_)) => return fail(ws, bad("already said hello")).await,
            Ok(HostMessage::Batch(_) | HostMessage::Attachment(_)) => {
                return fail(ws, bad("journal data requires the backup connection")).await;
            }
            // A publication can arrive before the first backup of its session.
            Ok(HostMessage::Session(summary)) => {
                store_summary(shared, host, summary).await?;
                shared.fleet.refresh().await;
                shared.fleet.refresh_hosts().await;
                continue;
            }
            Ok(HostMessage::ListSecrets { request_id }) => {
                secrets::list(&shared.store, host, request_id).await?
            }
            Ok(HostMessage::FetchSecrets(fetch)) => {
                let key = shared.secrets_key.as_ref();
                let used = SecretUse::Session(fetch.session_id);
                secrets::fetch(
                    &shared.store,
                    key,
                    host,
                    fetch.request_id,
                    used,
                    fetch.secrets,
                )
                .await?
            }
            Ok(HostMessage::FetchHostSecrets(fetch)) => {
                let key = shared.secrets_key.as_ref();
                let used = SecretUse::Host(fetch.purpose);
                secrets::fetch(
                    &shared.store,
                    key,
                    host,
                    fetch.request_id,
                    used,
                    fetch.secrets,
                )
                .await?
            }
            Ok(HostMessage::PublishArtifact {
                request_id,
                version,
                title,
                file,
                edit,
            }) => {
                let result = if let Some(artifacts) = shared.web.artifacts() {
                    // Only the ownership check holds the hub store: writing the artifact
                    // happens after, so replication never waits on artifact storage.
                    let session = file.session_id.clone();
                    let owner = blocking(&shared.store, move |store| store.host_of(&session)).await;
                    match owner {
                        Ok(owner) if owner.as_ref() == Some(host) => match edit {
                            None => {
                                artifacts
                                    .publish(host.clone(), version, title, file, false)
                                    .await
                            }
                            Some(edit) => {
                                publish_edit(shared, host, edit, version, title, file).await
                            }
                        },
                        Ok(_) => Err(herder_protocol::ArtifactPublishRefusal::Forbidden),
                        Err(_) => Err(herder_protocol::ArtifactPublishRefusal::Unavailable),
                    }
                } else {
                    Err(herder_protocol::ArtifactPublishRefusal::Disabled)
                };
                match result {
                    Ok(url) => HubMessage::ArtifactPublished { request_id, url },
                    Err(reason) => HubMessage::ArtifactPublishRefused { request_id, reason },
                }
            }
            Ok(HostMessage::ArtifactEditors { people }) => {
                if let Some(edits) = shared.web.edits.get().cloned() {
                    let owner = host.clone();
                    let saved =
                        tokio::task::spawn_blocking(move || edits.set_editors(&owner, people))
                            .await;
                    if let Ok(Err(err)) = saved {
                        warn!(host_id = %host, "cannot keep the host's artifact editors: {err:#}");
                    }
                }
                continue;
            }
            Ok(HostMessage::ArtifactEditStatus { edit_id, status }) => {
                if let Some(edits) = shared.web.edits.get().cloned() {
                    let owner = host.clone();
                    let saved =
                        tokio::task::spawn_blocking(move || edits.status(&owner, &edit_id, status))
                            .await;
                    if let Ok(Err(err)) = saved {
                        warn!(host_id = %host, "cannot keep an artifact edit's status: {err:#}");
                    }
                }
                continue;
            }
            Ok(HostMessage::SignInChallenge {
                request_id,
                challenge,
            }) => {
                if let Some(answer) = asked.remove(&request_id) {
                    let _ = answer.send(challenge);
                }
                continue;
            }
            Ok(HostMessage::HostFacts(facts)) => {
                // Kept here too, for the schedule and personal agent commands the host carries.
                owners.clone_from(&facts.owners);
                let facts = HostMessage::HostFacts(facts);
                shared.schedules.host_message(host, facts).await?;
                continue;
            }
            Ok(HostMessage::PlacedSessionStarted(result)) => {
                if !shared.agents.started(host, &result) {
                    shared.placements.started(host, result);
                }
                continue;
            }
            Ok(HostMessage::ScheduleCommand(command)) => HubMessage::ScheduleCommandResult(
                super::schedule_commands::answer(shared, &owners, command).await,
            ),
            Ok(HostMessage::PersonalAgentCommand(command)) => {
                HubMessage::PersonalAgentCommandResult(
                    super::personal_agent::answer(shared, &owners, command).await,
                )
            }
            Ok(
                message @ (HostMessage::AcceptRun { .. }
                | HostMessage::DeclineRun { .. }
                | HostMessage::RenewRunLease { .. }
                | HostMessage::RunUpdate { .. }
                | HostMessage::ReleaseRun { .. }),
            ) => match shared.schedules.host_message(host, message).await? {
                Some(answer) => answer,
                None => continue,
            },
            Ok(
                message @ (HostMessage::SpawnChild(_)
                | HostMessage::ChildSpawnResult(_)
                | HostMessage::ChildCommand(_)
                | HostMessage::ChildCommandResult(_)
                | HostMessage::ChildUpdate(_)
                | HostMessage::ChildUpdateAck(_)),
            ) => match shared.children.host_message(host, message).await {
                Some(answer) => answer,
                None => continue,
            },
            Ok(HostMessage::ListHubSessions(request)) => {
                HubMessage::HubSessions(super::hub_sessions::list(shared, host, request).await)
            }
            Ok(HostMessage::SessionMessageResult(result))
                if shared.agents.note_result(host, &result) =>
            {
                continue;
            }
            Ok(
                message @ (HostMessage::SessionMessage(_)
                | HostMessage::SessionMessageResult(_)
                | HostMessage::SessionAnswer(_)
                | HostMessage::SessionAnswerResult(_)),
            ) => match super::hub_sessions::host_message(shared, host, message).await {
                Some(answer) => answer,
                None => continue,
            },
            Ok(HostMessage::AgentPrompt(prompt)) => match shared.agents.prompt(host, prompt) {
                Some(answer) => answer,
                None => continue,
            },
            Ok(HostMessage::AgentPromptResult(result)) => {
                shared.agents.prompted(host, result);
                continue;
            }
            Ok(HostMessage::AgentStop(stop)) => match shared.agents.stop(host, stop) {
                Some(answer) => answer,
                None => continue,
            },
            Ok(HostMessage::SkillWrite(write)) => {
                let outcome = match shared.fleet.skills().apply(write.write).await {
                    Ok(()) => {
                        // The writer gets the new library ahead of the answer, so its client's
                        // next status holds the change.
                        let library = skills.borrow_and_update().as_ref().clone();
                        send(ws, HubMessage::Skills { skills: library }).await?;
                        SkillWriteOutcome::Applied
                    }
                    Err(error) => SkillWriteOutcome::Refused { error },
                };
                HubMessage::SkillWriteResult(SkillWriteResult {
                    request_id: write.request_id,
                    outcome,
                })
            }
            Ok(HostMessage::Unknown) => continue,
            Err(err) => return fail(ws, bad(&err)).await,
        };
        send(ws, reply).await?;
    }
}

/// Publishes `version` for `host`'s edit request `edit`, which authorizes it in place of the
/// session that published the head; records what became of it on the edit.
async fn publish_edit(
    shared: &Shared,
    host: &HostId,
    edit: ArtifactEditId,
    version: herder_protocol::ArtifactVersion,
    title: String,
    file: herder_protocol::AttachmentData,
) -> Result<String, herder_protocol::ArtifactPublishRefusal> {
    use herder_protocol::ArtifactPublishRefusal as Refusal;
    let (Some(artifacts), Some(edits)) = (shared.web.artifacts(), shared.web.edits.get()) else {
        return Err(Refusal::Forbidden);
    };
    edits.authorize(host, &edit, &version, &file.session_id)?;
    let version_id = version.version_id.clone();
    let result = artifacts
        .publish(host.clone(), version, title, file, true)
        .await;
    let outcome = result.as_ref().map(|_| ()).map_err(|refusal| *refusal);
    let edits = Arc::clone(edits);
    let recorded =
        tokio::task::spawn_blocking(move || edits.published(&edit, &version_id, outcome)).await;
    if let Ok(Err(err)) = recorded {
        warn!("cannot record an edit's publication: {err:#}");
    }
    result
}

/// The next edit due to the host; never, for a host that is sent none.
async fn next_due(due: &mut Option<mpsc::UnboundedReceiver<ArtifactEditId>>) -> ArtifactEditId {
    match due {
        Some(receiver) => match receiver.recv().await {
            Some(edit_id) => edit_id,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

/// The message that sends `edit_id` to its host; `None` once it is not due any more, or when
/// the artifact cannot be read, which the next reconnect retries.
async fn edit_message(
    shared: &Shared,
    edit_id: ArtifactEditId,
) -> Option<herder_protocol::ArtifactEdit> {
    let edits = shared.web.edits.get()?;
    edits
        .message(&edit_id)
        .await
        .inspect_err(|err| warn!("cannot read an artifact to edit: {err:#}"))
        .ok()
        .flatten()
}

/// Returns when a host that takes streams through the Cloudflare relay needs a new token:
/// the relay was deployed, moved or removed, or the one it holds is half used. Never, for a
/// host that takes none.
async fn next_grant(
    grants: &mut Option<watch::Receiver<Option<cloudflare_relay::Deployed>>>,
    renew: &mut tokio::time::Interval,
) {
    let Some(deployed) = grants else {
        return std::future::pending().await;
    };
    tokio::select! {
        changed = deployed.changed() => {
            if changed.is_err() {
                std::future::pending::<()>().await;
            }
        }
        _ = renew.tick() => {}
    }
}

/// A token for `host` to take streams through the hub's Cloudflare relay, while it is up.
fn host_grant(shared: &Shared, host: &HostId) -> Option<RelayGrant> {
    shared.cloudflare_relay.grant(
        host.as_str(),
        cloudflare_relay::Kind::Host,
        cloudflare_relay::HOST_TTL,
    )
}

/// The next stream the host is to open its end of; never, for a host that takes none.
async fn next_asked(relay: &mut Option<relay::HostEnd>) -> relay::Asked {
    match relay {
        Some(relay) => relay.next_asked().await,
        None => std::future::pending().await,
    }
}

/// The logins once they change and have been listed; never, without a receiver or once its
/// sender is gone.
async fn next_logins(
    logins: &mut Option<watch::Receiver<Option<Vec<ProviderLogin>>>>,
) -> Vec<ProviderLogin> {
    let Some(receiver) = logins else {
        return std::future::pending().await;
    };
    loop {
        if receiver.changed().await.is_err() {
            return std::future::pending().await;
        }
        if let Some(listed) = receiver.borrow_and_update().clone() {
            return listed;
        }
    }
}

async fn send(ws: &mut Ws, message: HubMessage) -> Result<()> {
    let text = serde_json::to_string(&message)?;
    ws.send(Message::text(text))
        .await
        .context("writing to the host")
}

fn bad(message: &str) -> ReplicationError {
    ReplicationError {
        code: ReplicationErrorCode::BadRequest,
        message: message.to_owned(),
    }
}

/// Reports `error` to the host; the connection then closes.
async fn fail(ws: &mut Ws, error: ReplicationError) -> Result<()> {
    let message = error.message.clone();
    send(ws, HubMessage::Error { error }).await?;
    bail!("{message}")
}

#[cfg(test)]
mod tests {
    use super::is_host;

    #[test]
    fn a_host_is_told_by_its_replication_version_alone() {
        assert!(is_host(r#"{"type":"hello","replication_version":3}"#));
        assert!(!is_host(r#"{"type":"hello","protocol_version":3}"#));
        assert!(!is_host(r#"{"replication_version":null}"#));
        assert!(!is_host("not json"));
    }

    /// Fuzz targets, run briefly by `cargo test`, at length with `PROPTEST_CASES`: the hub
    /// reads the first message of a peer it has not authenticated to tell a host from a client.
    mod fuzz {
        use herder_protocol::{HostHello, HostId, HostMessage, REPLICATION_VERSION};
        use proptest::prelude::*;
        use serde_json::Value;

        use super::is_host;

        /// JSON of any shape, a few levels deep.
        fn json() -> impl Strategy<Value = Value> {
            let leaf = prop_oneof![
                Just(Value::Null),
                any::<bool>().prop_map(Value::Bool),
                any::<i64>().prop_map(Value::from),
                "\\PC{0,16}".prop_map(Value::String),
            ];
            leaf.prop_recursive(4, 64, 8, |inner| {
                prop_oneof![
                    prop::collection::vec(inner.clone(), 0..8).prop_map(Value::Array),
                    prop::collection::btree_map("\\PC{0,12}", inner, 0..8)
                        .prop_map(|map| Value::Object(map.into_iter().collect())),
                ]
            })
        }

        proptest! {
            /// Any object is a host's exactly when it names a replication version.
            #[test]
            fn fuzz_any_object(
                fields in prop::collection::btree_map("\\PC{0,12}", json(), 0..8),
                version in proptest::option::of(json()),
            ) {
                let mut object: serde_json::Map<String, Value> = fields.into_iter().collect();
                object.remove("replication_version");
                if let Some(version) = &version {
                    object.insert("replication_version".into(), version.clone());
                }
                let named = version.is_some_and(|version| !version.is_null());
                prop_assert_eq!(is_host(&Value::Object(object).to_string()), named);
            }

            /// Any text: a host or not, and a host's hello decoded or refused, never a panic.
            #[test]
            fn fuzz_any_text(text in "\\PC{0,512}") {
                if is_host(&text) {
                    let _ = serde_json::from_str::<HostMessage>(&text);
                }
            }

            /// A host's hello with bytes of it changed: never a panic.
            #[test]
            fn fuzz_a_hello_changed(
                edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
            ) {
                let hello = HostMessage::Hello(HostHello { backup_only: false, addresses: Vec::new(), fingerprint: None,
                    replication_version: REPLICATION_VERSION,
                    host_id: HostId::new("01JABCDEFGHJKMNPQRSTVWXYZ0"),
                    host_name: "box".into(),
                    build: "1.0".into(),
                    pairing_code: Some("ABCDE-FGHJK".into()),
                    attachments_cap: Some(1 << 30),
                    relay: true,
                    cloudflare_relay: false,
                    wireguard_key: None,
                });
                let mut bytes = serde_json::to_vec(&hello).unwrap();
                for (at, byte) in edits {
                    let at = at.index(bytes.len());
                    bytes[at] = byte;
                }
                let text = String::from_utf8_lossy(&bytes);
                if is_host(&text) {
                    let _ = serde_json::from_str::<HostMessage>(&text);
                }
            }
        }
    }
}
