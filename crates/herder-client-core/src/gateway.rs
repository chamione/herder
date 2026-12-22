//! This device's herder daemon as the way out for every connection the client makes
//! (`docs/remote-access.md`, The daemon is the brain).
//!
//! Where a daemon of the user's runs on the device itself (a Mac with herder's background
//! service, a Linux box with `herder service install`), that daemon owns every outside
//! connection: its routes, the WireGuard configs imported on the device, herder's WireGuard on
//! the hub. The client then opens no socket of its own to another machine. It asks the daemon,
//! over loopback and signed in to it as its owner, for a stream to the address
//! ([`RelayRoute::Gateway`]), and runs its own TLS to the machine inside that stream, so the
//! daemon carries ciphertext only and grants nothing.
//!
//! The client finds the daemon by the note it leaves in the profile they share
//! ([`ANNOUNCED`], written by [`crate::wireguard::Tunnels::announce`]): which machine it is,
//! the port it listens on at loopback, its certificate, and a key for the clients that share
//! the profile. The note is read again before every connection, so a daemon that started
//! after the client, or started again, is used from the next one on. The client need not be
//! signed in to the daemon: an app signing in to its first machine, its hub, goes through it
//! too, and never opens a WireGuard tunnel of its own beside the daemon's. A daemon that does
//! not take the client as a gateway (one from before, or a key gone stale) is not used until
//! its note changes. One that does not answer, as when its service is stopped, leaves the
//! client connecting directly, as it does where no daemon runs, and saying so
//! ([`GatewayState::Down`]) until it answers again. iOS runs no daemon, so it never looks.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::io;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::pin::Pin;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::task::{Context, Poll};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
#[cfg(target_arch = "wasm32")]
use herder_protocol::HostId;
#[cfg(not(target_arch = "wasm32"))]
use herder_protocol::{HostId, RelayError, RelayErrorCode, RelayRoute};
#[cfg(not(target_arch = "wasm32"))]
use rustls::pki_types::ServerName;
#[cfg(not(target_arch = "wasm32"))]
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
#[cfg(not(target_arch = "wasm32"))]
use tokio::net::TcpStream;
#[cfg(not(target_arch = "wasm32"))]
use tokio::sync::watch;
#[cfg(not(target_arch = "wasm32"))]
use tokio_rustls::TlsConnector;
#[cfg(not(target_arch = "wasm32"))]
use tokio_rustls::client::TlsStream;
#[cfg(not(target_arch = "wasm32"))]
use tokio_tungstenite::tungstenite;
#[cfg(not(target_arch = "wasm32"))]
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[cfg(not(target_arch = "wasm32"))]
use crate::address;
#[cfg(not(target_arch = "wasm32"))]
use crate::auth::{DeviceKey, client_config};
#[cfg(not(target_arch = "wasm32"))]
use crate::tunnel::{self, Frames, Io};

#[cfg(not(target_arch = "wasm32"))]
/// How long the daemon on this device gets to take a connection: it is on loopback.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(not(target_arch = "wasm32"))]
/// The file in the profile where the daemon on the device says which machine it is.
pub(crate) const ANNOUNCED: &str = "gateway.json";

#[cfg(not(target_arch = "wasm32"))]
/// What the daemon on the device says in [`ANNOUNCED`], private to the user (0600).
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Announced {
    /// The machine the daemon is.
    pub(crate) host_id: HostId,
    /// The port it listens on at loopback.
    pub(crate) port: u16,
    /// Its certificate's fingerprint, which the client pins.
    pub(crate) fingerprint: String,
    /// What a client sharing the profile shows to be let through: who can read the profile
    /// holds its WireGuard and device keys anyway. New at every start of the daemon.
    pub(crate) key: String,
}

/// How this client's connections to other machines leave the device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GatewayState {
    /// Each on its own: no herder daemon of the user's runs on this device, as on an iPhone.
    #[default]
    Direct,
    /// Through the herder daemon on this device, the machine `host_id`, which owns every
    /// route, VPN and tunnel.
    Through {
        /// The machine whose daemon runs on this device.
        host_id: HostId,
    },
    /// Directly for now: the herder daemon on this device, the machine `host_id`, does not
    /// answer, as when its service is stopped. Its connections go back through it once it does.
    Down {
        /// The machine whose daemon runs on this device.
        host_id: HostId,
        /// Why it did not answer.
        error: String,
    },
}

#[cfg(not(target_arch = "wasm32"))]
/// The daemon on this device, and whether it answers.
pub(crate) struct Gateway {
    /// Where the daemon on this device says which machine it is.
    announced: PathBuf,
    /// The key the client's TLS to the daemon presents: the daemon lets the client through
    /// by the note's key, not by a device it knows, so it is any.
    device: OnceLock<Result<DeviceKey, String>>,
    /// Told when the state changes, for the apps to show it.
    changed: OnceLock<Arc<watch::Sender<u64>>>,
    state: Mutex<State>,
    /// How many streams through the daemon each imported WireGuard tunnel carries now.
    carried: Carried,
}

#[cfg(not(target_arch = "wasm32"))]
type Carried = Arc<Mutex<HashMap<String, usize>>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct State {
    /// The daemon on this device, of the client's machines.
    found: Option<Local>,
    /// Why it last did not answer, while it has not since.
    down: Option<String>,
    /// What a daemon that refused this client as a gateway announced: not tried again until it
    /// announces something else.
    not_a_gateway: Option<Announced>,
}

#[cfg(not(target_arch = "wasm32"))]
/// A daemon on this device, at a loopback address.
#[derive(Clone, PartialEq, Eq)]
struct Local {
    announced: Announced,
    address: String,
}

#[cfg(not(target_arch = "wasm32"))]
/// Why a stream through a daemon on this device was not opened.
enum Failure {
    /// The daemon did not answer: the client connects directly meanwhile.
    Down(anyhow::Error),
    /// The daemon takes no client as a gateway, or not with this key.
    NotAGateway,
    /// The daemon could not reach the address: the route failed.
    Refused(anyhow::Error),
    /// The daemon opens no connection to the address: it is of no machine in the device's
    /// profile, as one being signed in to. The client opens it itself.
    Unknown,
}

#[cfg(not(target_arch = "wasm32"))]
impl Gateway {
    /// The daemon on the device whose note is in the profile directory `profile`.
    pub(crate) fn new(profile: &std::path::Path) -> Self {
        Self {
            announced: profile.join(ANNOUNCED),
            device: OnceLock::new(),
            changed: OnceLock::new(),
            state: Mutex::default(),
            carried: Carried::default(),
        }
    }

    /// Tells `changed` what it finds of the daemon on this device.
    pub(crate) fn serve(&self, changed: Arc<watch::Sender<u64>>) {
        let _ = self.changed.set(changed);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Every change leaves the state whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How connections leave the device now.
    pub(crate) fn state(&self) -> GatewayState {
        let state = self.lock();
        match (&state.found, &state.down) {
            (None, _) => GatewayState::Direct,
            (Some(local), None) => GatewayState::Through {
                host_id: local.announced.host_id.clone(),
            },
            (Some(local), Some(error)) => GatewayState::Down {
                host_id: local.announced.host_id.clone(),
                error: error.clone(),
            },
        }
    }

    /// Whether a stream through the daemon runs in the imported WireGuard tunnel `id`.
    pub(crate) fn carries(&self, id: &str) -> bool {
        self.carried
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .is_some_and(|streams| *streams > 0)
    }

    /// A stream to `target`, an address of `machine` (`None` for one being signed in to),
    /// through the daemon on this device; `None` when the client connects directly: no daemon
    /// runs here, it is `machine` itself, or it does not answer.
    pub(crate) async fn open(
        &self,
        machine: Option<&HostId>,
        target: &str,
    ) -> Option<anyhow::Result<Box<dyn Io>>> {
        if cfg!(target_os = "ios") {
            return None;
        }
        let local = self.found()?;
        // The daemon itself is reached at its own addresses.
        if Some(&local.announced.host_id) == machine {
            return None;
        }
        let device = match self
            .device
            .get_or_init(|| DeviceKey::generate().map_err(|err| format!("{err:#}")))
        {
            Ok(device) => device,
            Err(err) => {
                tracing::warn!("cannot make a key to reach this device's herder: {err}");
                return None;
            }
        };
        match stream(&local, device, target).await {
            Ok(stream) => {
                self.answered();
                Some(Ok(self.carry(stream, target)))
            }
            Err(Failure::Refused(err)) => {
                self.answered();
                Some(Err(err))
            }
            Err(Failure::Unknown) => {
                self.answered();
                None
            }
            Err(Failure::NotAGateway) => {
                tracing::info!(
                    host = %local.announced.host_id,
                    "this device's herder refused this client as a gateway; connecting \
                     directly until it starts again"
                );
                let mut state = self.lock();
                state.not_a_gateway = Some(local.announced);
                state.found = None;
                state.down = None;
                drop(state);
                self.tell();
                None
            }
            Err(Failure::Down(err)) => {
                let error = format!("{err:#}");
                let mut state = self.lock();
                let changed = state.down.as_ref() != Some(&error);
                state.down = Some(error);
                drop(state);
                if changed {
                    tracing::info!(
                        host = %local.announced.host_id,
                        "this device's herder does not answer; connecting directly: {err:#}"
                    );
                    self.tell();
                }
                None
            }
        }
    }

    /// The daemon in use answered.
    fn answered(&self) {
        if self.lock().down.take().is_some() {
            self.tell();
        }
    }

    fn tell(&self) {
        if let Some(changed) = self.changed.get() {
            changed.send_modify(|version| *version += 1);
        }
    }

    /// `stream`, counted for the imported tunnel `target` goes through while it is open.
    fn carry(&self, stream: Box<dyn Io>, target: &str) -> Box<dyn Io> {
        let tunnel = address::wireguard(target)
            .map(|(tunnel, _)| tunnel)
            .filter(|tunnel| *tunnel != crate::wireguard::HUB);
        let Some(tunnel) = tunnel else {
            return stream;
        };
        *self
            .carried
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(tunnel.to_owned())
            .or_default() += 1;
        Box::new(Counted {
            stream,
            carried: Arc::clone(&self.carried),
            tunnel: tunnel.to_owned(),
        })
    }

    /// The daemon on this device, as its note in the profile says, read afresh, unless it
    /// refused this client as a gateway since it wrote the note.
    fn found(&self) -> Option<Local> {
        let local = std::fs::read(&self.announced)
            .ok()
            .and_then(|note| serde_json::from_slice::<Announced>(&note).ok())
            .map(|announced| Local {
                address: format!("127.0.0.1:{}", announced.port),
                announced,
            });
        let mut state = self.lock();
        let local = local.filter(|local| state.not_a_gateway.as_ref() != Some(&local.announced));
        if state.found == local {
            return local;
        }
        state.found.clone_from(&local);
        state.down = None;
        drop(state);
        if let Some(local) = &local {
            tracing::info!(
                host = %local.announced.host_id,
                address = local.address,
                "found this device's herder: connecting through it"
            );
        }
        self.tell();
        local
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The TLS to `local`, pinned to its certificate, presenting `device`.
async fn secure(local: &Local, device: &DeviceKey) -> anyhow::Result<TlsStream<TcpStream>> {
    let connector = TlsConnector::from(Arc::new(client_config(
        &local.announced.fingerprint,
        device,
    )?));
    let reaching = async {
        let tcp = TcpStream::connect(&local.address)
            .await
            .context("connecting")?;
        tcp.set_nodelay(true)?;
        // The certificate is pinned by fingerprint, so the name is never checked.
        let name = ServerName::try_from("herder").context("the TLS server name")?;
        connector.connect(name, tcp).await.context("TLS")
    };
    tokio::time::timeout(LOCAL_TIMEOUT, reaching)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer in {LOCAL_TIMEOUT:?}")))
}

#[cfg(not(target_arch = "wasm32"))]
/// A stream to `target` through `local`, once the daemon reached it.
async fn stream(local: &Local, device: &DeviceKey, target: &str) -> Result<Box<dyn Io>, Failure> {
    let tls = secure(local, device).await.map_err(|err| {
        Failure::Down(err.context(format!("this device's herder at {}", local.address)))
    })?;
    let url = format!(
        "wss://herder{}",
        RelayRoute::Gateway(target.to_owned()).path()
    );
    let mut request = url
        .into_client_request()
        .map_err(|err| Failure::Refused(err.into()))?;
    let key = format!("Bearer {}", local.announced.key).parse().map_err(
        |err: tungstenite::http::header::InvalidHeaderValue| Failure::Refused(err.into()),
    )?;
    request
        .headers_mut()
        .insert(tungstenite::http::header::AUTHORIZATION, key);
    match tokio_tungstenite::client_async_with_config(request, tls, Some(tunnel::config())).await {
        Ok((ws, _)) => Ok(Box::new(Frames::new(ws))),
        Err(tungstenite::Error::Http(response)) => {
            let refusal = response
                .body()
                .as_deref()
                .and_then(|body| serde_json::from_slice::<RelayError>(body).ok());
            match refusal {
                Some(error) if error.code == RelayErrorCode::UnknownHost => Err(Failure::Unknown),
                Some(error)
                    if matches!(
                        error.code,
                        RelayErrorCode::Unreachable | RelayErrorCode::BadRequest
                    ) =>
                {
                    Err(Failure::Refused(anyhow::anyhow!(
                        "through this device's herder: {}",
                        error.message
                    )))
                }
                _ => Err(Failure::NotAGateway),
            }
        }
        Err(err) => Err(Failure::Refused(
            anyhow::Error::new(err).context("through this device's herder"),
        )),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// A stream through the daemon in an imported WireGuard tunnel, counted while open.
struct Counted {
    stream: Box<dyn Io>,
    carried: Carried,
    tunnel: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Counted {
    fn drop(&mut self) {
        let mut carried = self.carried.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(streams) = carried.get_mut(&self.tunnel) {
            *streams -= 1;
            if *streams == 0 {
                carried.remove(&self.tunnel);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// A browser has no daemon on its device to go out through: it connects directly, by
/// WebSocket, always.
#[cfg(target_arch = "wasm32")]
pub(crate) struct Gateway;

#[cfg(target_arch = "wasm32")]
impl Gateway {
    pub(crate) fn serve(&self, _: std::sync::Arc<tokio::sync::watch::Sender<u64>>) {}

    pub(crate) fn state(&self) -> GatewayState {
        GatewayState::Direct
    }

    pub(crate) fn carries(&self, _: &str) -> bool {
        false
    }

    pub(crate) async fn open(
        &self,
        _: Option<&herder_protocol::HostId>,
        _: &str,
    ) -> Option<anyhow::Result<Box<dyn crate::tunnel::Io>>> {
        None
    }
}
