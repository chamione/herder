//! The daemon as the gateway of the clients on its own machine (`docs/remote-access.md`, The
//! daemon is the brain).
//!
//! Where a daemon runs, it owns every outside connection of its machine: the apps and the TUI
//! there open none of their own to another machine. A client asks for a connection to an
//! address with [`RelayRoute::Gateway`] on a connection to this daemon over loopback, and the
//! daemon opens it by its own routes: a TCP socket, a WireGuard config imported in the
//! machine's profile (`wg://<tunnel>/<host:port>`), or herder's WireGuard on the hub it is
//! linked to (`wg://hub/<ip:port>`), with its own enrollment there. Once it is open the daemon
//! answers the upgrade and copies bytes between the two. The client's TLS to the far machine
//! runs inside, pinned and with its own device key, so the daemon forwards ciphertext and
//! grants nothing: the far machine authenticates and authorizes the device as on any route.
//!
//! Only a client on this machine that shares its profile may use it: it connects from loopback
//! and shows the key the daemon wrote into the profile's `gateway.json`, 0600, beside the
//! WireGuard and device keys whoever reads it holds anyway ([`Tunnels::admits`]). It need not
//! be signed in here, so an app that signs in to its first machine goes through it too. It
//! reaches only an address of a machine in the machine's profile (as the apps and the TUI saved it, routes
//! included), the socket under one of its tunnel or relay URLs, this machine's hub, or any
//! address through a WireGuard config imported in the profile, which must be one tunnel, the
//! daemon's ([`Tunnels::allows`]). Every refusal is logged.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use herder_client_core::wireguard::Tunnels;
use herder_protocol::{RelayError, RelayErrorCode};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use super::conn::Upgrade;
use super::tunnel::{Frames, Io, Pass};
use super::{Backend, Shared};
use crate::hub::Link;

/// How long a dial gets, as a client gives a route before it gives up on it.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// The tunnel id of the hub's own WireGuard in a `wg://` address, as clients write it.
const HUB_TUNNEL: &str = "hub";

/// Serves a client's request, from `peer`, for a connection to `target`.
pub(super) async fn serve<B: Backend>(
    upgrade: Upgrade,
    target: String,
    pass: Pass,
    peer: SocketAddr,
    shared: Arc<Shared<B>>,
    cancel: CancellationToken,
) {
    let refuse = |code: RelayErrorCode, message: String| RelayError { code, message };
    drop(pass);
    let Some(tunnels) = shared.gateway.get() else {
        let _ = upgrade.refuse(404, None).await;
        return;
    };
    let refusal = if !peer.ip().is_loopback() {
        Some("only a client on this machine may connect through its herder")
    } else if !tunnels.admits(upgrade.authorization()) {
        Some("only a client sharing this machine's herder profile may connect through it")
    } else {
        None
    };
    if let Some(message) = refusal {
        let refusal = refuse(RelayErrorCode::Forbidden, message.to_owned());
        info!(%peer, target, "refused a gateway stream: {message}");
        let _ = upgrade.refuse(refusal.code.status(), Some(&refusal)).await;
        return;
    }
    let link = shared.link.get().map(Arc::as_ref);
    // Only the machines the device's profile has, routes through its imported configs, and
    // this machine's hub: no proxy to anywhere a client names.
    let hub = link.and_then(Link::hub).map(|hub| hub.address);
    if !tunnels.allows(&target) && hub.as_deref() != Some(target.as_str()) {
        let refusal = refuse(
            RelayErrorCode::UnknownHost,
            format!("{target} is no address of a machine this device has"),
        );
        info!(%peer, target, "refused a gateway stream: {}", refusal.message);
        let _ = upgrade.refuse(refusal.code.status(), Some(&refusal)).await;
        return;
    }
    let dialling = tokio::time::timeout(DIAL_TIMEOUT, dial(&target, tunnels, link));
    let dialled = tokio::select! {
        () = cancel.cancelled() => return,
        dialled = dialling => dialled,
    }
    .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer in {DIAL_TIMEOUT:?}")));
    let far = match dialled {
        Ok(far) => far,
        Err(err) => {
            debug!(%peer, target, "a gateway stream found no way: {err:#}");
            let refusal = refuse(RelayErrorCode::Unreachable, format!("{target}: {err:#}"));
            let _ = upgrade.refuse(refusal.code.status(), Some(&refusal)).await;
            return;
        }
    };
    let ws = match upgrade.accept(super::ws_config()).await {
        Ok(ws) => ws,
        Err(err) => return debug!(%peer, "gateway upgrade failed: {err:#}"),
    };
    info!(%peer, target, "gateway stream opened");
    // The stream ends as soon as either side does: a client that gave up on a far side gone
    // silent must not leave it held open, and its tunnel up, for good.
    let (mut near_read, mut near_write) = tokio::io::split(Frames::new(ws));
    let (mut far_read, mut far_write) = tokio::io::split(far);
    let ended = tokio::select! {
        () = cancel.cancelled() => "the daemon is shutting down".to_owned(),
        sent = tokio::io::copy(&mut near_read, &mut far_write) => ended("the client", sent),
        received = tokio::io::copy(&mut far_read, &mut near_write) => ended(&target, received),
    };
    debug!(%peer, target, "gateway stream ended: {ended}");
}

/// How a stream's copy from `side` ended.
fn ended(side: &str, copied: std::io::Result<u64>) -> String {
    match copied {
        Ok(_) => format!("{side} closed it"),
        Err(err) => format!("{side}: {err}"),
    }
}

/// A connection to `target` by this machine's routes: its WireGuard `tunnels`, herder's
/// WireGuard on the hub of `link`, or a socket.
async fn dial(target: &str, tunnels: &Tunnels, link: Option<&Link>) -> Result<Box<dyn Io>> {
    if let Some(rest) = target.strip_prefix("wg://") {
        let (tunnel, inner) = rest
            .split_once('/')
            .with_context(|| format!("{target} is not wg://<tunnel>/<host:port>"))?;
        if tunnel == HUB_TUNNEL {
            let link = link.context("this machine is linked to no hub")?;
            return Ok(Box::new(link.connect_hub_wireguard(inner).await?));
        }
        return Ok(Box::new(tunnels.connect(tunnel, inner).await?));
    }
    if target.contains("://") {
        bail!("{target} is no address this machine's herder opens a connection to");
    }
    let tcp = TcpStream::connect(target).await.context("connecting")?;
    tcp.set_nodelay(true)?;
    // A far machine gone without a word ends the stream, as the client's own socket would.
    super::conn::notice_a_gone_peer(&tcp)?;
    Ok(Box::new(tcp))
}
