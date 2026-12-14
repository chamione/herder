//! A tunnel to one WireGuard server, for connections out: the user's own VPN server, or a
//! hub's endpoint.

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use boringtun::noise::errors::WireGuardError;
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use smoltcp::wire::{IpCidr, IpProtocol, Ipv4Packet, Ipv6Packet, TcpPacket};
use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::net::{MTU, Shared, TcpStream};
use crate::{Key, TIMER_TICK};

/// Time a connection through the tunnel gets to be established, handshake included: past it,
/// the server is taken not to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What a tunnel to a WireGuard server is made of, as a `wg-quick` config has it.
#[derive(Clone)]
pub struct TunnelConfig {
    /// This device's private key.
    pub private_key: Key,
    /// The server's public key.
    pub peer_public_key: Key,
    /// The pre-shared key, when the config has one.
    pub preshared_key: Option<Key>,
    /// The server, as `host:port`.
    pub endpoint: String,
    /// This device's addresses inside the tunnel, with their prefix lengths.
    pub addresses: Vec<(std::net::IpAddr, u8)>,
    /// Seconds between keepalives while the tunnel is up, so a NAT on the way keeps the
    /// device's mapping and the server's packets reach it: `PersistentKeepalive`, or
    /// [`KEEPALIVE`].
    pub persistent_keepalive: u16,
}

/// Seconds between keepalives when a config sets none: what WireGuard recommends for a peer
/// behind a NAT, inside the 30 s a mobile carrier's NAT keeps an idle UDP mapping.
pub const KEEPALIVE: u16 = 25;

/// How long a handshake initiation waits for its answer before it is sent again, at first:
/// on a lossy mobile link a lost one would otherwise wait boringtun's 5 s, which is a
/// connection's whole [`CONNECT_TIMEOUT`]. Each retry waits twice as long, up to
/// [`HANDSHAKE_RETRY_MAX`], so a slow answer still gets its time.
const HANDSHAKE_RETRY: Duration = Duration::from_secs(1);

/// The longest a handshake initiation waits before it is sent again.
const HANDSHAKE_RETRY_MAX: Duration = Duration::from_secs(4);

/// How far back the packets go that a move to a new path sends again: those the old path
/// lost would otherwise wait for TCP's retransmission timer, a second at least and twice as
/// long after each loss. The far end drops what it already has.
const REPLAY: Duration = Duration::from_secs(2);

/// The most packets a move to a new path sends again.
const REPLAY_MAX: usize = 256;

/// WireGuard's message types, the first byte of a datagram.
const HANDSHAKE_INITIATION: u8 = 1;
const HANDSHAKE_RESPONSE: u8 = 2;

/// A tunnel to a WireGuard server, up from [`Tunnel::open`] until it is dropped: one UDP
/// socket and a task that drives it. Only connections made with [`Tunnel::connect`] go
/// through it.
pub struct Tunnel {
    shared: Arc<Shared>,
    endpoint: String,
    stop: CancellationToken,
    /// Tells the driver the device's network changed.
    roam: Arc<Notify>,
    /// Whether the server ever answered a handshake: a connection that times out says whether
    /// the server or the address behind it did not answer.
    answered: Arc<AtomicBool>,
}

/// `err` from opening the tunnel's socket to `endpoint`, said in plain words when the system
/// refused it (EPERM): on a Mac a network extension, such as a VPN or firewall app, refuses
/// the flow, or a sandbox lets the app send no UDP. Still [`io::ErrorKind::PermissionDenied`],
/// so a caller can tell that a moment changes nothing.
fn refused(err: io::Error, endpoint: &str) -> io::Error {
    if err.kind() != io::ErrorKind::PermissionDenied {
        return err;
    }
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "this device refused UDP to {endpoint} ({err}): a VPN or firewall app, such as \
             Cloudflare WARP, Little Snitch or LuLu, is blocking it; allow or exclude \
             {endpoint} there, or use another route"
        ),
    )
}

impl Tunnel {
    /// Resolves the server and opens the tunnel's socket; the handshake waits for the first
    /// connection. Needs a tokio runtime.
    pub async fn open(config: TunnelConfig) -> io::Result<Self> {
        let server = tokio::net::lookup_host(&config.endpoint)
            .await?
            .next()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{} resolves to no address", config.endpoint),
                )
            })?;
        let udp = socket(server)
            .await
            .map_err(|err| refused(err, &config.endpoint))?;
        let addresses: Vec<IpCidr> = config
            .addresses
            .iter()
            .map(|(ip, prefix)| IpCidr::new((*ip).into(), *prefix))
            .collect();
        let shared = Shared::new(&addresses);
        let tunn = Tunn::new(
            StaticSecret::from(config.private_key.0),
            PublicKey::from(config.peer_public_key.0),
            config.preshared_key.map(|key| key.0),
            Some(config.persistent_keepalive).filter(|seconds| *seconds > 0),
            0,
            None,
        );
        let stop = CancellationToken::new();
        let roam = Arc::new(Notify::new());
        let answered = Arc::new(AtomicBool::new(false));
        tokio::spawn(
            Driver {
                shared: Arc::clone(&shared),
                tunn,
                udp,
                server,
                endpoint: config.endpoint.clone(),
                retry: None,
                recent: VecDeque::new(),
                answered: Arc::clone(&answered),
            }
            .run(stop.clone(), Arc::clone(&roam)),
        );
        Ok(Self {
            shared,
            endpoint: config.endpoint,
            stop,
            roam,
            answered,
        })
    }

    /// A TCP connection through the tunnel to `remote`, which the server routes.
    pub async fn connect(&self, remote: SocketAddr) -> io::Result<TcpStream> {
        tokio::time::timeout(CONNECT_TIMEOUT, self.shared.connect(remote))
            .await
            .unwrap_or_else(|_| {
                let (endpoint, secs) = (&self.endpoint, CONNECT_TIMEOUT.as_secs());
                let message = if self.answered.load(Ordering::Relaxed) {
                    format!(
                        "no answer from {remote} through the WireGuard server {endpoint} in {secs}s"
                    )
                } else {
                    format!(
                        "the WireGuard server {endpoint} did not answer the handshake in {secs}s: \
                         check the VPN on the router, and that this device's config is still on it"
                    )
                };
                Err(io::Error::new(io::ErrorKind::TimedOut, message))
            })
    }

    /// The device's network changed, or may have (the app came back to the foreground): the
    /// tunnel sends from a fresh socket, on whatever path the system now routes, handshakes
    /// at once and sends again the data of the last 2 s, which the old path may have
    /// lost. The server takes the new address from the handshake, as WireGuard roams, so the
    /// connections through the tunnel carry on.
    pub fn roam(&self) {
        self.roam.notify_one();
    }

    /// How many connections through the tunnel are open.
    pub fn connections(&self) -> usize {
        self.shared.lock().connections()
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A UDP socket to `server`, on the path the system routes it now.
async fn socket(server: SocketAddr) -> io::Result<UdpSocket> {
    let local: SocketAddr = if server.is_ipv4() {
        ([0, 0, 0, 0], 0).into()
    } else {
        ([0u16; 8], 0).into()
    };
    let udp = UdpSocket::bind(local).await?;
    udp.connect(server).await?;
    Ok(udp)
}

/// Whether `packet` is a TCP segment with data: what a move to a new path sends again. A
/// segment without is not worth it, and a SYN sent again would open a connection again at a
/// listener such as an [`crate::Endpoint`]'s.
fn carries_data(packet: &[u8]) -> bool {
    let segment = match packet.first().map(|byte| byte >> 4) {
        Some(4) => Ipv4Packet::new_checked(packet)
            .ok()
            .filter(|ip| ip.next_header() == IpProtocol::Tcp)
            .map(|ip| ip.payload()),
        Some(6) => Ipv6Packet::new_checked(packet)
            .ok()
            .filter(|ip| ip.next_header() == IpProtocol::Tcp)
            .map(|ip| ip.payload()),
        _ => None,
    };
    segment
        .and_then(|segment| TcpPacket::new_checked(segment).ok())
        .is_some_and(|tcp| !tcp.syn() && !tcp.payload().is_empty())
}

/// A handshake initiation waiting for its answer.
struct Retry {
    sent: Instant,
    wait: Duration,
}

/// The tunnel's task: packets between the stack and the server, and WireGuard's timers.
struct Driver {
    shared: Arc<Shared>,
    tunn: Tunn,
    udp: UdpSocket,
    server: SocketAddr,
    endpoint: String,
    /// The handshake initiation last sent, until it is answered.
    retry: Option<Retry>,
    /// The packets sent in the last [`REPLAY`], for a move to a new path.
    recent: VecDeque<(Instant, Vec<u8>)>,
    /// Set once the server answers a handshake.
    answered: Arc<AtomicBool>,
}

impl Driver {
    async fn run(mut self, stop: CancellationToken, roam: Arc<Notify>) {
        let mut out = vec![0u8; MTU + 148];
        let mut datagram = vec![0u8; MTU + 148];
        let mut timers = tokio::time::interval(TIMER_TICK);
        timers.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let (packets, delay) = self.shared.lock().poll();
            let now = Instant::now();
            for packet in packets {
                if let TunnResult::WriteToNetwork(sent) = self.tunn.encapsulate(&packet, &mut out) {
                    self.send(sent).await;
                }
                if carries_data(&packet) {
                    if self.recent.len() == REPLAY_MAX {
                        self.recent.pop_front();
                    }
                    self.recent.push_back((now, packet));
                }
            }
            while self
                .recent
                .front()
                .is_some_and(|(sent, _)| now.duration_since(*sent) > REPLAY)
            {
                self.recent.pop_front();
            }
            let wake = Instant::now() + delay.unwrap_or(TIMER_TICK).min(TIMER_TICK);
            tokio::select! {
                () = stop.cancelled() => break,
                () = self.shared.poke.notified() => {}
                () = roam.notified() => self.roam(&mut out).await,
                () = tokio::time::sleep_until(wake) => {}
                _ = timers.tick() => self.timers(&mut out).await,
                received = self.udp.recv(&mut datagram) => {
                    let Ok(len) = received else { continue };
                    self.take(&datagram[..len], &mut out).await;
                    // Everything waiting is taken before the stack is polled, so a burst
                    // does not overflow the socket's buffer.
                    while let Ok(len) = self.udp.try_recv(&mut datagram) {
                        self.take(&datagram[..len], &mut out).await;
                    }
                }
            }
        }
    }

    /// Sends a datagram to the server, and notes a handshake initiation's time.
    async fn send(&mut self, datagram: &[u8]) {
        if datagram.first() == Some(&HANDSHAKE_INITIATION) {
            let wait = self
                .retry
                .as_ref()
                .map_or(HANDSHAKE_RETRY, |retry| retry.wait);
            self.retry = Some(Retry {
                sent: Instant::now(),
                wait,
            });
        }
        // A datagram lost here is one lost on the way: TCP sends it again.
        let _ = self.udp.send(datagram).await;
    }

    /// WireGuard's timers: handshake retries, rekeys, keepalives, expiry.
    async fn timers(&mut self, out: &mut [u8]) {
        if let Some(retry) = &mut self.retry
            && retry.sent.elapsed() >= retry.wait
        {
            retry.wait = (retry.wait * 2).min(HANDSHAKE_RETRY_MAX);
            debug!(endpoint = %self.endpoint, "no answer to the WireGuard handshake yet: sending it again");
            if let TunnResult::WriteToNetwork(sent) =
                self.tunn.format_handshake_initiation(out, true)
            {
                self.send(sent).await;
            }
            return;
        }
        match self.tunn.update_timers(out) {
            TunnResult::WriteToNetwork(sent) => self.send(sent).await,
            TunnResult::Err(WireGuardError::ConnectionExpired) => {
                // boringtun gave up; the next packet from the stack starts a handshake again.
                self.retry = None;
                debug!(endpoint = %self.endpoint, "no WireGuard handshake answered");
            }
            _ => {}
        }
    }

    /// Moves to a fresh socket, handshakes at once and sends again what the old path may
    /// have lost. Keeps the socket it has when the system gives no other.
    async fn roam(&mut self, out: &mut [u8]) {
        match socket(self.server).await {
            Ok(udp) => self.udp = udp,
            Err(err) => debug!(endpoint = %self.endpoint, "no fresh socket for the tunnel: {err}"),
        }
        self.retry = None;
        if let TunnResult::WriteToNetwork(sent) = self.tunn.format_handshake_initiation(out, true) {
            self.send(sent).await;
        }
        let recent = std::mem::take(&mut self.recent);
        for (_, packet) in &recent {
            if let TunnResult::WriteToNetwork(sent) = self.tunn.encapsulate(packet, out) {
                self.send(sent).await;
            }
        }
        self.recent = recent;
    }

    /// Takes in a datagram from the server.
    async fn take(&mut self, datagram: &[u8], out: &mut [u8]) {
        let response = datagram.first() == Some(&HANDSHAKE_RESPONSE);
        let mut input = datagram;
        loop {
            let result = self.tunn.decapsulate(None, input, out);
            // An answer to an initiation sent before the last one is refused and changes
            // nothing.
            if response && input == datagram && !matches!(result, TunnResult::Err(_)) {
                self.retry = None;
                self.answered.store(true, Ordering::Relaxed);
            }
            match result {
                TunnResult::WriteToNetwork(sent) => {
                    // What the handshake held back goes out now.
                    let _ = self.udp.send(sent).await;
                    input = &[];
                }
                TunnResult::WriteToTunnelV4(packet, _) | TunnResult::WriteToTunnelV6(packet, _) => {
                    self.shared.lock().receive(packet.to_vec());
                    break;
                }
                TunnResult::Done | TunnResult::Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_socket_says_what_blocks_it_and_stays_permission_denied() {
        let eperm = io::Error::from_raw_os_error(1);
        assert_eq!(eperm.kind(), io::ErrorKind::PermissionDenied);
        let said = refused(eperm, "88.135.27.77:51820");
        assert_eq!(said.kind(), io::ErrorKind::PermissionDenied);
        let text = said.to_string();
        assert!(
            text.starts_with("this device refused UDP to 88.135.27.77:51820 (")
                && text.contains("Cloudflare WARP")
                && text.contains("exclude 88.135.27.77:51820 there, or use another route"),
            "{text}"
        );
        // Anything else is left as it is.
        let unreachable = io::Error::from(io::ErrorKind::NetworkUnreachable);
        assert_eq!(
            refused(unreachable, "x:1").kind(),
            io::ErrorKind::NetworkUnreachable
        );
    }
}
