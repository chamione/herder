//! A host reading the hub's session list the way clients do, to see which of its sessions
//! another host took over.
//!
//! The host connects with its own device key, paired with the hub, and speaks the client
//! protocol: hello, then `sync`, which the hub answers once the lists are sent. Nothing is
//! subscribed. A host never reads other hosts' journals.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::task::{Context as TaskContext, Poll, ready};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use herder_client_core::auth::{DeviceKey, client_config};
use herder_protocol::{
    ClientHello, ClientMessage, ErrorCode, PROTOCOL_VERSION, RelayError, RelayRoute, ServerMessage,
    SessionHead,
};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};

use super::BUILD;
use super::route::HubRoute;
use crate::config::HubConfig;
use crate::ws::tunnel::{self, Frames, Io};

/// A connection to the hub.
pub(super) type Ws = WebSocketStream<TlsStream<Heard>>;

/// The byte stream to the hub, noting when bytes last came. A large message takes a slow
/// link long to bring, and shows as a frame only once it is whole.
pub(super) struct Heard {
    io: Box<dyn Io>,
    last: LastHeard,
}

/// When bytes last came from the hub.
#[derive(Clone)]
pub(super) struct LastHeard(Arc<Mutex<Instant>>);

impl LastHeard {
    /// Of the connection `ws`.
    pub(super) fn of(ws: &Ws) -> Self {
        ws.get_ref().get_ref().0.last.clone()
    }

    pub(super) fn at(&self) -> Instant {
        // One assignment changes it, so a poisoned one is whole.
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AsyncRead for Heard {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.io).poll_read(cx, buf))?;
        if buf.filled().len() > before {
            *self.last.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Heard {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// Outer TLS, for a hub behind a `wss://` tunnel: the public web PKI, as a browser checks
/// it. The hub's own certificate is pinned inside.
static WEB_PKI: LazyLock<Result<Arc<rustls::ClientConfig>, String>> = LazyLock::new(|| {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = crate::ring_provider();
    rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map(|builder| Arc::new(builder.with_root_certificates(roots).with_no_client_auth()))
        .map_err(|err| err.to_string())
});

/// Time to open a relay connection to the hub and get its answer.
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);

/// How long reading the hub's session list may take.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the hub's address gets to answer, the WebSocket upgrade included, before the
/// connection goes through the hub's WireGuard: away from the hub's network, an address the
/// system has no route to may not fail for over a minute.
const DIRECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens a WebSocket to the hub over TLS, pinned through `connector`.
pub(super) async fn dial(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
) -> Result<Ws> {
    Ok(dial_with(hub, connector, route, "/", None).await?.0)
}

/// [`dial`] to `path`, with the WebSocket configured as `config` says; also the address of
/// the socket's peer: the hub, the edge of the tunnel to it, or the hub inside its own
/// WireGuard or one imported on this machine. The hub's address goes first, and the WireGuard
/// when it fails, unless it failed a short while ago ([`HubRoute::prefers_tunnel`]). A refused
/// upgrade fails with the hub's reason.
async fn dial_with(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
    path: &str,
    config: Option<WebSocketConfig>,
) -> Result<(Ws, SocketAddr)> {
    if route.prefers_tunnel()
        && let Ok(Some(dialled)) = through_wireguard(hub, connector, route, path, config).await
    {
        return Ok(dialled);
    }
    let direct = async {
        let (stream, peer) = reach(&hub.address).await?;
        upgrade(stream, peer, connector, path, config).await
    };
    let failed = match tokio::time::timeout(DIRECT_TIMEOUT, direct).await {
        Ok(Ok(dialled)) => {
            route.reached_directly();
            return Ok(dialled);
        }
        Ok(Err(err)) => err,
        Err(_) => anyhow!("no answer in {DIRECT_TIMEOUT:?}"),
    };
    route.direct_failed();
    match through_wireguard(hub, connector, route, path, config).await {
        Ok(Some(dialled)) => Ok(dialled),
        Ok(None) => Err(failed),
        Err(err) => Err(failed.context(format!("{err:#}; at {}", hub.address))),
    }
}

/// [`dial_with`] through the hub's WireGuard, or a WireGuard config imported on this machine
/// that covers the hub's address; `None` when there is neither.
async fn through_wireguard(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
    path: &str,
    config: Option<WebSocketConfig>,
) -> Result<Option<(Ws, SocketAddr)>> {
    let Some((stream, peer)) = route.connect(&hub.fingerprint, &hub.address).await? else {
        return Ok(None);
    };
    let dialled = upgrade(Box::new(stream), peer, connector, path, config)
        .await
        .context("through WireGuard")?;
    Ok(Some(dialled))
}

/// The WebSocket to `path` over `stream`, inside TLS pinned through `connector`.
async fn upgrade(
    stream: Box<dyn Io>,
    peer: SocketAddr,
    connector: &TlsConnector,
    path: &str,
    config: Option<WebSocketConfig>,
) -> Result<(Ws, SocketAddr)> {
    // The certificate is pinned by fingerprint, so the name is never checked.
    let name = ServerName::try_from("herder").context("the TLS server name")?;
    let stream = Heard {
        io: stream,
        last: LastHeard(Arc::new(Mutex::new(Instant::now()))),
    };
    let tls = connector.connect(name, stream).await.context("TLS")?;
    // The hub reads only the path of the URL.
    let request = format!("wss://herder{path}").into_client_request()?;
    match tokio_tungstenite::client_async_with_config(request, tls, config).await {
        Ok((ws, _)) => Ok((ws, peer)),
        Err(tungstenite::Error::Http(response)) => {
            let refusal = response
                .body()
                .as_deref()
                .and_then(|body| serde_json::from_slice::<RelayError>(body).ok());
            match refusal {
                Some(error) => bail!("the hub refused: {}", error.message),
                None => bail!("the hub refused the upgrade: {}", response.status()),
            }
        }
        Err(err) => Err(err).context("the WebSocket upgrade"),
    }
}

/// Keeps what a relay stream carries for a client in this host's outbox, where what the
/// client waits on goes first, rather than in the socket's buffer: the hub reads only as fast
/// as the client's link takes it, so megabytes of a catch-up would wait there, and an answer
/// behind them.
fn hold_back_unsent(tcp: &TcpStream) {
    #[cfg(target_os = "linux")]
    if let Err(err) = crate::ws::hold_back_unsent(tcp) {
        tracing::debug!("cannot limit the socket's unsent bytes: {err}");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tcp;
}

/// The byte stream to the hub at `address`: a TCP socket to `host:port`, or, for the URL of
/// a tunnel to the hub such as a Cloudflare Tunnel's public hostname, the frames of the
/// WebSocket the tunnel relays, as clients reach a daemon behind one (`docs/public-access.md`).
async fn reach(address: &str) -> Result<(Box<dyn Io>, SocketAddr)> {
    if !address.contains("://") {
        let tcp = TcpStream::connect(address).await.context("connecting")?;
        tcp.set_nodelay(true)?;
        hold_back_unsent(&tcp);
        let peer = tcp.peer_addr()?;
        return Ok((Box::new(tcp), peer));
    }
    let (ws, peer) = outer(address, &[]).await?;
    Ok((Box::new(Frames::new(ws)), peer))
}

/// A WebSocket that carries a connection to the hub in its binary frames.
pub(super) type Outer = WebSocketStream<Box<dyn Io>>;

/// Opens the WebSocket at `url` (`wss://` checked against the public web PKI, or `ws://`),
/// with `headers` on its upgrade; also the address of the socket's peer.
pub(super) async fn outer(url: &str, headers: &[(String, String)]) -> Result<(Outer, SocketAddr)> {
    let parsed = url::Url::parse(url).context("the tunnel's URL")?;
    let host = parsed.host_str().context("the tunnel URL names no host")?;
    let host = host.trim_matches(['[', ']']);
    let port = parsed
        .port_or_known_default()
        .context("the tunnel URL names no port")?;
    let tcp = TcpStream::connect((host, port))
        .await
        .context("connecting")?;
    tcp.set_nodelay(true)?;
    hold_back_unsent(&tcp);
    let peer = tcp.peer_addr()?;
    let stream: Box<dyn Io> = if parsed.scheme() == "wss" {
        let config = WEB_PKI.as_ref().map_err(|err| anyhow!("TLS: {err}"))?;
        let name = ServerName::try_from(host.to_owned()).context("the tunnel's server name")?;
        let tls = TlsConnector::from(Arc::clone(config))
            .connect(name, tcp)
            .await
            .context("the tunnel's TLS")?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };
    let mut request = url.into_client_request()?;
    for (name, value) in headers {
        request.headers_mut().insert(
            HeaderName::from_bytes(name.as_bytes()).context("a header name")?,
            HeaderValue::from_str(value).context("a header value")?,
        );
    }
    match tokio_tungstenite::client_async_with_config(request, stream, Some(tunnel::config())).await
    {
        Ok((ws, _)) => Ok((ws, peer)),
        Err(tungstenite::Error::Http(response)) => {
            let body = response.body().as_deref().unwrap_or_default();
            bail!(
                "{url} refused the WebSocket upgrade: {} {}",
                response.status(),
                String::from_utf8_lossy(body).trim()
            )
        }
        Err(err) => Err(err).context("the tunnel's WebSocket upgrade"),
    }
}

/// Opens this host's end of the relay stream `stream_id`, which the hub asked for: the
/// stream a client's connection runs in, and the address of the socket's peer.
pub(super) async fn accept_relay(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
    stream_id: &str,
) -> Result<(Box<dyn Io>, SocketAddr)> {
    open_relay(
        hub,
        connector,
        route,
        &RelayRoute::Stream(stream_id.to_owned()),
    )
    .await
}

/// Opens a stream to the hub's CLIProxyAPI, for a host the hub forwards there: it
/// carries the HTTP a CLI speaks to the proxy.
pub(super) async fn open_proxy(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
) -> Result<Box<dyn Io>> {
    let opening = open_relay(hub, connector, route, &RelayRoute::Proxy);
    let (stream, _) = tokio::time::timeout(RELAY_TIMEOUT, opening)
        .await
        .map_err(|_| anyhow!("no answer from the hub in {RELAY_TIMEOUT:?}"))??;
    Ok(stream)
}

/// A relay connection to the hub for `route`: the stream the hub opened for it, and the
/// address of the socket's peer.
async fn open_relay(
    hub: &HubConfig,
    connector: &TlsConnector,
    route: &HubRoute,
    relay: &RelayRoute,
) -> Result<(Box<dyn Io>, SocketAddr)> {
    // Each frame goes out as written: what runs inside decides what to batch.
    let (ws, peer) =
        dial_with(hub, connector, route, &relay.path(), Some(tunnel::config())).await?;
    Ok((Box::new(Frames::new(ws)), peer))
}

/// The hub's refusal to let this host read its session list, which a retry does not change:
/// a host-only device (one that does not take handoffs) may only replicate.
#[derive(Debug, thiserror::Error)]
#[error("the hub refused: {0}")]
pub(super) struct Refused(pub(super) String);

/// Every session the hub holds, each on the host that has it now, read as `device`.
pub(super) async fn sessions(
    hub: &HubConfig,
    device: &DeviceKey,
    route: &HubRoute,
) -> Result<Vec<SessionHead>> {
    tokio::time::timeout(READ_TIMEOUT, read_sessions(hub, device, route))
        .await
        .map_err(|_| anyhow!("the hub did not answer in {READ_TIMEOUT:?}"))?
        .with_context(|| format!("reading the hub at {}", hub.address))
}

async fn read_sessions(
    hub: &HubConfig,
    device: &DeviceKey,
    route: &HubRoute,
) -> Result<Vec<SessionHead>> {
    let connector = TlsConnector::from(Arc::new(client_config(&hub.fingerprint, device)?));
    let mut ws = said_hello(hub, &connector, route).await?;
    let token = "read".to_owned();
    let sync = ClientMessage::Sync {
        token: token.clone(),
    };
    ws.send(Message::text(serde_json::to_string(&sync)?))
        .await?;
    let mut sessions = Vec::new();
    loop {
        let text = match ws.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_))) | None => bail!("the hub closed the connection"),
            Some(Ok(_)) => continue,
            Some(Err(err)) => return Err(err.into()),
        };
        match serde_json::from_str(&text)? {
            ServerMessage::Sessions { sessions: listed } => sessions = listed,
            ServerMessage::Error { error, .. } if error.code == ErrorCode::Forbidden => {
                return Err(Refused(error.message).into());
            }
            ServerMessage::Error { error, .. } => bail!("the hub refused: {}", error.message),
            ServerMessage::Synced { token: synced } if synced == token => break,
            _ => {}
        }
    }
    let _ = ws.close(None).await;
    Ok(sessions)
}

/// A connection to the hub through `connector`, its hello sent.
async fn said_hello(hub: &HubConfig, connector: &TlsConnector, route: &HubRoute) -> Result<Ws> {
    let mut ws = dial(hub, connector, route).await?;
    let hello = ClientMessage::Hello(ClientHello {
        protocol_version: PROTOCOL_VERSION,
        client: BUILD.to_owned(),
        resume: Vec::new(),
        pairing_code: hub.pairing_code.clone(),
        sign_in: false,
        passkey: false,
        deflate: false,
    });
    ws.send(Message::text(serde_json::to_string(&hello)?))
        .await?;
    Ok(ws)
}
