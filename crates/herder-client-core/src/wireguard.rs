//! WireGuard tunnels herder's own connections run through (`docs/remote-access.md`): a
//! config imported from the user's own WireGuard server, such as a router's, for the "own
//! VPN" route.
//!
//! A config is the standard `wg-quick` text a router exports as a file or a QR code: one
//! `[Interface]` with this device's `PrivateKey` and `Address`, and one `[Peer]` with the
//! server's `PublicKey`, `Endpoint` and `AllowedIPs`, and optionally a `PresharedKey` and a
//! `PersistentKeepalive`, which the tunnel keeps while it is up (25 s when unset or 0: a
//! mobile carrier's NAT forgets a quiet device sooner than herder's idle pings come). `DNS`,
//! `MTU` and `ListenPort` are read and ignored: herder resolves nothing through the tunnel.
//!
//! Configs are kept in `<config_dir>/wireguard.json`, private to the user as the device keys
//! are (`crate::profile`). The private key never leaves this device. A herder daemon on the
//! device reads them from the same profile, and its clients' connections and its own go
//! through them there (`docs/remote-access.md`, The daemon is the brain).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::{IpAddr, SocketAddr};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::{Context as _, anyhow};
#[cfg(not(target_arch = "wasm32"))]
use herder_wireguard::{KEEPALIVE, Key, TcpStream, Tunnel, TunnelConfig};

#[cfg(not(target_arch = "wasm32"))]
use base64::Engine as _;
#[cfg(not(target_arch = "wasm32"))]
use base64::engine::general_purpose::STANDARD;
use herder_protocol::HostId;
use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use crate::Error;
#[cfg(not(target_arch = "wasm32"))]
use crate::profile;
#[cfg(not(target_arch = "wasm32"))]
use crate::rt::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
const LOCK: &str = "wireguard.lock";

/// The tunnel id reserved for a hub's own WireGuard, as in `wg://hub/<address>` among the
/// hub's addresses.
pub(crate) const HUB: &str = "hub";

/// A WireGuard tunnel herder's connections may run through.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGuardTunnel {
    /// What names the tunnel in a machine's `wg://<id>/<address>` addresses: lowercase
    /// letters, digits and hyphens, from the name it was imported under.
    pub id: String,
    /// The name it was imported under, or the hub's.
    pub name: String,
    /// The server's `host:port`.
    pub endpoint: String,
    /// This device's addresses inside the tunnel, as CIDR.
    pub addresses: Vec<String>,
    /// What the server routes through the tunnel, as CIDR.
    pub allowed_ips: Vec<String>,
    /// Where the tunnel comes from.
    pub kind: WireGuardKind,
    /// Whether it is up now: a connection or a race is using it.
    pub up: bool,
}

/// Where a [`WireGuardTunnel`] comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireGuardKind {
    /// Imported from a config of the user's own WireGuard server.
    Imported,
    /// herder's own WireGuard on a hub, which this device enrolls with on its own.
    Hub {
        /// The hub.
        host_id: HostId,
    },
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use herder_wireguard::imported::{FILE, Imported, covers};

/// `tunnel`, as the API shows it, without its keys.
pub(crate) fn view(tunnel: &Imported, up: bool) -> WireGuardTunnel {
    WireGuardTunnel {
        id: tunnel.id.clone(),
        name: tunnel.name.clone(),
        endpoint: tunnel.endpoint.clone(),
        addresses: tunnel.addresses.clone(),
        allowed_ips: tunnel.allowed_ips.clone(),
        kind: WireGuardKind::Imported,
        up,
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The id a tunnel imported as `name` gets: its letters and digits, lowercase, with a hyphen
/// for each run of anything else.
pub(crate) fn id(name: &str) -> Result<String, String> {
    let mut id = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_end_matches('-').to_owned();
    if id.is_empty() {
        return Err(format!(
            "{name:?} names no tunnel: use letters or digits, such as \"home\""
        ));
    }
    if id == HUB {
        return Err(format!(
            "\"{HUB}\" is herder's own WireGuard on a hub; name the tunnel otherwise"
        ));
    }
    Ok(id)
}

#[cfg(not(target_arch = "wasm32"))]
/// `text`, a `wg-quick` config, as a tunnel named `name`.
pub(crate) fn parse(name: &str, text: &str) -> Result<Imported, String> {
    let id = id(name)?;
    #[derive(PartialEq)]
    enum Section {
        None,
        Interface,
        Peer,
    }
    let mut section = Section::None;
    let mut peers = 0;
    let (mut private_key, mut addresses) = (None, Vec::new());
    let (mut peer_public_key, mut preshared_key, mut endpoint, mut allowed_ips) =
        (None, None, None, Vec::new());
    let mut persistent_keepalive = None;
    for (number, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let at = |why: String| format!("line {}: {why}", number + 1);
        if line.starts_with('[') {
            section = match line.to_ascii_lowercase().as_str() {
                "[interface]" => Section::Interface,
                "[peer]" => {
                    peers += 1;
                    Section::Peer
                }
                _ => return Err(at(format!("{line} is not [Interface] or [Peer]"))),
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(at(format!("{line:?} is not `Key = value`")));
        };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        // Commas, as `wg-quick` writes lists, or spaces, as some exports do.
        let list = || {
            value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|v| !v.is_empty())
        };
        match (&section, key.as_str()) {
            (Section::Interface, "privatekey") => private_key = Some(self::key(value).map_err(at)?),
            (Section::Interface, "address") => {
                for cidr in list() {
                    addresses.push(self::cidr(cidr).map_err(at)?);
                }
            }
            (Section::Interface, "dns" | "mtu" | "listenport" | "fwmark" | "table") => {}
            (Section::Peer, "persistentkeepalive") => {
                persistent_keepalive = match value {
                    "off" => None,
                    seconds => Some(seconds.parse::<u16>().map_err(|_| {
                        at(format!(
                            "PersistentKeepalive {seconds} is not seconds or `off`"
                        ))
                    })?),
                };
            }
            (Section::Interface, "preup" | "postup" | "predown" | "postdown" | "saveconfig") => {}
            (Section::Peer, "publickey") => peer_public_key = Some(self::key(value).map_err(at)?),
            (Section::Peer, "presharedkey") => {
                preshared_key = Some(self::key(value).map_err(at)?);
            }
            (Section::Peer, "endpoint") => endpoint = Some(self::endpoint(value).map_err(at)?),
            (Section::Peer, "allowedips") => {
                for cidr in list() {
                    allowed_ips.push(self::cidr(cidr).map_err(at)?);
                }
            }
            (Section::None, _) => return Err(at(format!("{key} comes before [Interface]"))),
            _ => return Err(at(format!("{key} is not a WireGuard setting herder reads"))),
        }
    }
    if peers != 1 {
        return Err(format!(
            "the config has {peers} [Peer] sections: herder takes one, the server"
        ));
    }
    let missing = |what: &str| format!("the config has no {what}");
    if addresses.is_empty() {
        return Err(missing("Address under [Interface]"));
    }
    if allowed_ips.is_empty() {
        return Err(missing("AllowedIPs under [Peer]"));
    }
    Ok(Imported {
        id,
        name: name.trim().to_owned(),
        private_key: private_key.ok_or_else(|| missing("PrivateKey under [Interface]"))?,
        addresses,
        peer_public_key: peer_public_key.ok_or_else(|| missing("PublicKey under [Peer]"))?,
        preshared_key,
        endpoint: endpoint.ok_or_else(|| {
            missing("Endpoint under [Peer]: herder dials the server, so it needs its address")
        })?,
        allowed_ips,
        persistent_keepalive,
    })
}

#[cfg(not(target_arch = "wasm32"))]
/// `value`, a WireGuard key: 32 bytes in base64.
fn key(value: &str) -> Result<String, String> {
    match STANDARD.decode(value) {
        Ok(bytes) if bytes.len() == 32 => Ok(value.to_owned()),
        _ => Err("a key is 32 bytes in base64, as `wg genkey` prints one".to_owned()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `value`, an address with an optional prefix length, as CIDR with one.
fn cidr(value: &str) -> Result<String, String> {
    let (ip, prefix) = match value.split_once('/') {
        Some((ip, prefix)) => (ip, Some(prefix)),
        None => (value, None),
    };
    let ip: IpAddr = ip
        .parse()
        .map_err(|_| format!("{value} is not an IP address or CIDR"))?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix {
        None => max,
        Some(prefix) => match prefix.parse::<u8>() {
            Ok(prefix) if prefix <= max => prefix,
            _ => return Err(format!("{value} has no valid prefix length")),
        },
    };
    Ok(format!("{ip}/{prefix}"))
}

#[cfg(not(target_arch = "wasm32"))]
/// `value`, a server's `host:port`.
fn endpoint(value: &str) -> Result<String, String> {
    match value.rsplit_once(':') {
        Some((host, port))
            if !host.is_empty() && port.parse::<u16>().is_ok_and(|port| port > 0) =>
        {
            Ok(value.to_owned())
        }
        _ => Err(format!("{value} is not host:port")),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The tunnels imported in `dir`; none when the file does not exist yet.
pub(crate) fn load(dir: &Path) -> Result<Vec<Imported>, Error> {
    herder_wireguard::imported::load(dir).map_err(|message| Error::Local { message })
}

#[cfg(not(target_arch = "wasm32"))]
/// Applies `change` to the tunnels imported in `dir` and saves them, under an exclusive lock
/// every client sharing `dir` takes. Nothing is saved when `change` fails.
pub(crate) fn update<T>(
    dir: &Path,
    change: impl FnOnce(&mut Vec<Imported>) -> Result<T, Error>,
) -> Result<T, Error> {
    let local = |message: String| Error::Local {
        message: format!("saving the WireGuard tunnels: {message}"),
    };
    let lock = profile::lock(dir, LOCK).map_err(local)?;
    let mut tunnels = load(dir)?;
    let changed = change(&mut tunnels)?;
    let json = serde_json::to_vec_pretty(&herder_wireguard::imported::Saved { tunnels })
        .map_err(|err| local(err.to_string()))?;
    profile::write_private(dir, FILE, &json).map_err(local)?;
    drop(lock);
    Ok(changed)
}

#[cfg(not(target_arch = "wasm32"))]
/// A new WireGuard key pair, base64: the private key, and the public one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn generate_key() -> Result<(String, String), String> {
    let key = Key::generate()?;
    Ok((key.to_base64(), key.public().to_base64()))
}

#[cfg(not(target_arch = "wasm32"))]
/// How long a tunnel no connection uses stays up: long enough for a reconnect to find it.
const IDLE: Duration = Duration::from_secs(30);

#[cfg(not(target_arch = "wasm32"))]
/// The tunnels up now, opened by the first connection through each and closed once none has
/// used it for 30 s: nothing of a tunnel runs while no route through it is in use.
///
/// A client's also hold the daemon on its device that its connections go out through instead
/// ([`crate::GatewayState`]); a daemon holds its machine's, for the connections it opens for
/// its clients and its own to its hub (`docs/remote-access.md`, The daemon is the brain).
pub struct Tunnels {
    config_dir: PathBuf,
    up: Mutex<HashMap<String, Up>>,
    /// The daemon on this device, for a client's.
    pub(crate) gateway: crate::gateway::Gateway,
    /// The digest of the key a daemon's clients show to go through it, once it announced it.
    admitted: Mutex<Option<[u8; 32]>>,
}

#[cfg(not(target_arch = "wasm32"))]
/// The SHA-256 of `key`.
fn digest(key: &str) -> [u8; 32] {
    <sha2::Sha256 as sha2::Digest>::digest(key.as_bytes()).into()
}

#[cfg(not(target_arch = "wasm32"))]
struct Up {
    tunnel: Arc<Tunnel>,
    /// What it was opened with, keys included: one imported or enrolled again since opens it
    /// afresh.
    opened_with: String,
    /// Since when no connection used it.
    idle_since: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Tunnels {
    /// The tunnels of the configs imported in `config_dir`, and of the hubs enrolled with in
    /// its profile.
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            up: Mutex::new(HashMap::new()),
            gateway: crate::gateway::Gateway::new(&config_dir),
            admitted: Mutex::new(None),
            config_dir,
        }
    }

    /// Tells the clients sharing the profile that the daemon of `host_id` runs on this device,
    /// listening on `port` at loopback with the certificate of `fingerprint`, so that they
    /// connect through it, with a new key that [`Tunnels::admits`] then takes.
    pub fn announce(
        &self,
        host_id: &herder_protocol::HostId,
        port: u16,
        fingerprint: &str,
    ) -> anyhow::Result<()> {
        let mut key = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key)
            .map_err(|_| anyhow!("no randomness for the gateway's key"))?;
        let key = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, key);
        let note = crate::gateway::Announced {
            host_id: host_id.clone(),
            port,
            fingerprint: fingerprint.to_owned(),
            key: key.clone(),
        };
        *self.admitted.lock().unwrap_or_else(PoisonError::into_inner) = Some(digest(&key));
        crate::profile::write_private(
            &self.config_dir,
            crate::gateway::ANNOUNCED,
            &serde_json::to_vec(&note)?,
        )
        .map_err(|err| anyhow!("cannot write {}: {err}", crate::gateway::ANNOUNCED))
    }

    /// Whether `authorization`, a client's `Authorization` header, holds the key the last
    /// [`Tunnels::announce`] gave the clients sharing the profile.
    pub fn admits(&self, authorization: Option<&str>) -> bool {
        let Some(key) = authorization.and_then(|value| value.strip_prefix("Bearer ")) else {
            return false;
        };
        // Digests compared, so the comparison's time tells nothing of the key.
        self.admitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|admitted| admitted == digest(key))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Up>> {
        // Every change leaves the map whole.
        self.up.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A connection to `address`, `host:port`, through the imported tunnel `id`, which is
    /// opened if it is not up.
    pub async fn connect(&self, id: &str, address: &str) -> anyhow::Result<TcpStream> {
        let config = load(&self.config_dir)
            .map_err(|err| anyhow!("{err}"))?
            .into_iter()
            .find(|tunnel| tunnel.id == id)
            .with_context(|| format!("no WireGuard tunnel {id} is imported on this device"))?;
        let opened_with = serde_json::to_string(&config)?;
        self.reach(id.to_owned(), opened_with, tunnel_config(&config)?, address)
            .await
    }

    /// A connection to `address`, `ip:port`, through the first imported tunnel whose
    /// `AllowedIPs` cover its IP, and that tunnel's id and name; `None` when none does.
    pub async fn connect_covering(
        &self,
        address: &str,
    ) -> anyhow::Result<Option<(String, String, TcpStream)>> {
        let Ok(remote) = address.parse::<SocketAddr>() else {
            return Ok(None);
        };
        let covering = load(&self.config_dir)
            .map_err(|err| anyhow!("{err}"))?
            .into_iter()
            .find(|tunnel| tunnel.covers(remote.ip()));
        let Some(tunnel) = covering else {
            return Ok(None);
        };
        let stream = self.connect(&tunnel.id, address).await?;
        Ok(Some((tunnel.id, tunnel.name, stream)))
    }

    /// A connection to `address`, `ip:port`, through the WireGuard of the hub `hub`, which
    /// this device enrolled with.
    pub(crate) async fn connect_hub(
        &self,
        hub: &HostId,
        address: &str,
    ) -> anyhow::Result<TcpStream> {
        let enrollment = crate::profile::load(&self.config_dir)
            .map_err(|err| anyhow!("{err}"))?
            .into_iter()
            .find(|machine| machine.host_id == *hub)
            .and_then(|machine| machine.wireguard)
            .with_context(|| format!("this device uses no WireGuard of the hub {hub}"))?;
        let opened_with = serde_json::to_string(&enrollment)?;
        let key = |text: &str| text.parse::<Key>().map_err(|err| anyhow!(err));
        let config = TunnelConfig {
            private_key: key(&enrollment.private_key)?,
            peer_public_key: key(&enrollment.hub_public_key)?,
            preshared_key: None,
            endpoint: enrollment.endpoint.clone(),
            addresses: vec![(
                enrollment
                    .address
                    .parse()
                    .with_context(|| format!("{} is not an IP address", enrollment.address))?,
                32,
            )],
            persistent_keepalive: KEEPALIVE,
        };
        self.reach(hub_key(hub), opened_with, config, address).await
    }

    /// A connection to `address`, `ip:port`, through `pass`'s temporary peer of a hub's
    /// WireGuard, for signing in to the hub. The tunnel is never saved: it closes once idle.
    pub(crate) async fn connect_pass(
        &self,
        pass: &herder_protocol::WireGuardPass,
        address: &str,
    ) -> anyhow::Result<TcpStream> {
        let enrollment = &pass.enrollment;
        let key = |text: &str| text.parse::<Key>().map_err(|err| anyhow!(err));
        let config = TunnelConfig {
            private_key: key(&pass.private_key)?,
            peer_public_key: key(&enrollment.hub_public_key)?,
            preshared_key: None,
            endpoint: enrollment.endpoint.clone(),
            addresses: vec![(
                enrollment
                    .address
                    .parse()
                    .with_context(|| format!("{} is not an IP address", enrollment.address))?,
                32,
            )],
            persistent_keepalive: KEEPALIVE,
        };
        let opened_with = serde_json::to_string(pass)?;
        // No imported id has a `/`, nor a hub's key a `:`.
        let id = format!("pass:{}/{}", enrollment.endpoint, enrollment.address);
        self.reach(id, opened_with, config, address).await
    }

    /// A connection to `address` through the tunnel `key`, opened with `config` unless it is
    /// up with the same `opened_with`.
    async fn reach(
        &self,
        key: String,
        opened_with: String,
        config: TunnelConfig,
        address: &str,
    ) -> anyhow::Result<TcpStream> {
        let remote: SocketAddr = address
            .parse()
            .with_context(|| format!("{address} is not an IP address and port"))?;
        let held = {
            let up = self.lock();
            up.get(&key)
                .filter(|held| held.opened_with == opened_with)
                .map(|held| Arc::clone(&held.tunnel))
        };
        let tunnel = match held {
            Some(tunnel) => tunnel,
            None => {
                let endpoint = config.endpoint.clone();
                let tunnel = Arc::new(
                    Tunnel::open(config)
                        .await
                        .with_context(|| format!("opening the WireGuard tunnel to {endpoint}"))?,
                );
                let mut up = self.lock();
                // Another connection may have opened it meanwhile: the first one stays.
                let held = up
                    .entry(key.clone())
                    .and_modify(|held| {
                        if held.opened_with != opened_with {
                            held.tunnel = Arc::clone(&tunnel);
                            held.opened_with.clone_from(&opened_with);
                        }
                    })
                    .or_insert_with(|| Up {
                        tunnel: Arc::clone(&tunnel),
                        opened_with: opened_with.clone(),
                        idle_since: None,
                    });
                Arc::clone(&held.tunnel)
            }
        };
        let stream = tunnel.connect(remote).await;
        if let Some(held) = self.lock().get_mut(&key) {
            held.idle_since = None;
        }
        Ok(stream?)
    }

    /// Whether `target`, an address a client on this machine asks its daemon to open, is one
    /// the daemon opens: an address of a machine saved in this profile, its routes included,
    /// or the `host:port` under one of its tunnel or relay URLs, and any address through a
    /// WireGuard config imported in this profile, as a machine being signed in to (the hub at
    /// setup) is reached. Nothing else, so the daemon is no proxy to anywhere its clients name.
    ///
    /// A route through an imported config is the daemon's to open whatever it leads to: the
    /// owner asking holds the config anyway, and a client that opened its own tunnel with it
    /// would have the server's one peer under that key taken from the daemon's tunnel and back,
    /// cutting the connections of both.
    pub fn allows(&self, target: &str) -> bool {
        if let Some((tunnel, _)) = crate::address::wireguard(target)
            && tunnel != HUB
        {
            return load(&self.config_dir)
                .is_ok_and(|imported| imported.iter().any(|t| t.id == tunnel));
        }
        let Ok(machines) = profile::load(&self.config_dir) else {
            return false;
        };
        machines
            .iter()
            .flat_map(|machine| machine.addresses.iter())
            .any(|address| address == target || socket_under(address).as_deref() == Some(target))
    }

    /// Closes each tunnel no connection has used for 30 s.
    pub fn close_idle(&self) {
        let now = Instant::now();
        self.lock().retain(|_, held| {
            if held.tunnel.connections() > 0 {
                held.idle_since = None;
                return true;
            }
            let since = *held.idle_since.get_or_insert(now);
            now.duration_since(since) < IDLE
        });
    }

    /// Moves every tunnel that is up to the network the system routes now: the device's
    /// network changed, or may have.
    pub(crate) fn roam(&self) {
        for held in self.lock().values() {
            held.tunnel.roam();
        }
    }

    /// Whether the imported tunnel `id` is up.
    pub fn is_up(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// Whether the tunnel to the hub `hub`'s WireGuard is up.
    pub(crate) fn is_hub_up(&self, hub: &HostId) -> bool {
        self.lock().contains_key(&hub_key(hub))
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The `host:port` a tunnel URL (`wss://`, `ws://`) or a relay's (`relay+wss://`) opens its
/// socket to; `None` for any other address.
fn socket_under(address: &str) -> Option<String> {
    let url = address.strip_prefix("relay+").unwrap_or(address);
    if !url.starts_with("wss://") && !url.starts_with("ws://") {
        return None;
    }
    let parsed = url::Url::parse(url).ok()?;
    Some(format!(
        "{}:{}",
        parsed.host_str()?,
        parsed.port_or_known_default()?
    ))
}

#[cfg(not(target_arch = "wasm32"))]
/// What names the tunnel to the hub `hub`'s WireGuard among the tunnels up: no imported id
/// has a `/`.
fn hub_key(hub: &HostId) -> String {
    format!("{HUB}/{hub}")
}

#[cfg(not(target_arch = "wasm32"))]
/// What `herder-wireguard` opens a tunnel with, from an imported config.
fn tunnel_config(config: &Imported) -> anyhow::Result<TunnelConfig> {
    config.tunnel_config().map_err(|err| anyhow!(err))
}

/// A browser runs no WireGuard: it reaches machines only by WebSocket, so it imports no
/// tunnel and keeps none up. The client's calls find none.
#[cfg(target_arch = "wasm32")]
mod web {
    use std::path::{Path, PathBuf};

    use herder_protocol::HostId;

    use crate::Error;
    use crate::tunnel::Io;

    /// Why nothing of WireGuard works here.
    const NONE: &str = "a browser runs no WireGuard; use the apps for it";

    /// An imported tunnel, of which a browser has none.
    pub(crate) struct Imported {
        pub(crate) id: String,
        pub(crate) name: String,
        pub(crate) endpoint: String,
        pub(crate) addresses: Vec<String>,
        pub(crate) allowed_ips: Vec<String>,
    }

    /// No tunnel covers anything in a browser.
    pub(crate) fn covers(_: &str, _: std::net::IpAddr) -> bool {
        false
    }

    pub(crate) fn generate_key() -> Result<(String, String), String> {
        Err(NONE.to_owned())
    }

    pub(crate) fn parse(_: &str, _: &str) -> Result<Imported, String> {
        Err(NONE.to_owned())
    }

    pub(crate) fn load(_: &Path) -> Result<Vec<Imported>, Error> {
        Ok(Vec::new())
    }

    pub(crate) fn update<T>(
        _: &Path,
        _: impl FnOnce(&mut Vec<Imported>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        Err(Error::Local {
            message: NONE.to_owned(),
        })
    }

    /// The tunnels up now: none, and the daemon on the device: none either.
    pub(crate) struct Tunnels {
        pub(crate) gateway: crate::gateway::Gateway,
    }

    impl Tunnels {
        pub(crate) fn new(_: PathBuf) -> Self {
            Self {
                gateway: crate::gateway::Gateway,
            }
        }

        pub(crate) async fn connect(&self, _: &str, _: &str) -> anyhow::Result<Box<dyn Io>> {
            anyhow::bail!(NONE)
        }

        pub(crate) async fn connect_hub(&self, _: &HostId, _: &str) -> anyhow::Result<Box<dyn Io>> {
            anyhow::bail!(NONE)
        }

        pub(crate) async fn connect_pass(
            &self,
            _: &herder_protocol::WireGuardPass,
            _: &str,
        ) -> anyhow::Result<Box<dyn Io>> {
            anyhow::bail!(NONE)
        }

        pub(crate) fn close_idle(&self) {}

        pub(crate) fn roam(&self) {}

        pub(crate) fn is_up(&self, _: &str) -> bool {
            false
        }

        pub(crate) fn is_hub_up(&self, _: &HostId) -> bool {
            false
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{Imported, Tunnels, covers, generate_key, load, parse, update};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// As a UniFi gateway exports a WireGuard VPN server's client.
    const UNIFI: &str = "[Interface]
PrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=
Address = 192.168.3.2/32
DNS = 192.168.3.1

[Peer]
PublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=
AllowedIPs = 0.0.0.0/0, ::/0
Endpoint = home.example.net:51820
PersistentKeepalive = 25
";

    #[test]
    fn a_routers_config_is_read() {
        let tunnel = parse("Home", UNIFI).unwrap();
        assert_eq!(tunnel.id, "home");
        assert_eq!(tunnel.name, "Home");
        assert_eq!(tunnel.addresses, ["192.168.3.2/32"]);
        assert_eq!(tunnel.allowed_ips, ["0.0.0.0/0", "::/0"]);
        assert_eq!(tunnel.endpoint, "home.example.net:51820");
        assert_eq!(tunnel.preshared_key, None);
        assert_eq!(tunnel.persistent_keepalive, Some(25));
        assert_eq!(
            view(&tunnel, false).kind,
            WireGuardKind::Imported,
            "the view carries no key"
        );
    }

    /// A UniFi router's export as some gateways write it: lists by spaces, the full tunnel and
    /// the home networks on lines of their own, an IPv6 address beside the IPv4 one, and a DNS
    /// line. Every home address of the machines it is shared with goes through it.
    #[test]
    fn a_unifi_config_with_lists_by_spaces_routes_every_home_address() {
        let text = "[Interface]
PrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=
Address = 192.168.3.2/32 fd00:3::2/128
DNS = 192.168.3.1, fd00:3::1

[Peer]
PublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=
AllowedIPs = 0.0.0.0/0 ::/0
AllowedIPs = 192.168.1.0/24 172.20.40.0/24,172.20.10.0/24
Endpoint = 88.135.27.77:51820
";
        let tunnel = parse("WireGuard", text).unwrap();
        assert_eq!(tunnel.addresses, ["192.168.3.2/32", "fd00:3::2/128"]);
        assert_eq!(
            tunnel.allowed_ips,
            [
                "0.0.0.0/0",
                "::/0",
                "192.168.1.0/24",
                "172.20.40.0/24",
                "172.20.10.0/24"
            ]
        );
        tunnel_config(&tunnel).unwrap();
        let mut addresses: Vec<String> = ["192.168.1.147:7447", "[fd00::5]:7447", "hub://h"]
            .map(str::to_owned)
            .to_vec();
        let tunnels = [(tunnel.id, tunnel.allowed_ips)];
        assert!(crate::address::vpn_routes(&mut addresses, &tunnels));
        assert_eq!(
            addresses,
            [
                "192.168.1.147:7447",
                "[fd00::5]:7447",
                "wg://wireguard/192.168.1.147:7447",
                "wg://wireguard/[fd00::5]:7447",
                "hub://h"
            ]
        );
    }

    #[test]
    fn the_tunnel_keeps_the_configs_keepalive_or_25_s() {
        let keepalive = |line: &str| {
            let text = UNIFI.replace("PersistentKeepalive = 25\n", line);
            tunnel_config(&parse("Home", &text).unwrap())
                .unwrap()
                .persistent_keepalive
        };
        assert_eq!(keepalive("PersistentKeepalive = 15\n"), 15);
        // Unset or off, a device behind a carrier's NAT still needs one.
        assert_eq!(keepalive(""), KEEPALIVE);
        assert_eq!(keepalive("PersistentKeepalive = 0\n"), KEEPALIVE);
        assert_eq!(keepalive("PersistentKeepalive = off\n"), KEEPALIVE);
        assert!(
            parse(
                "Home",
                &UNIFI.replace("PersistentKeepalive = 25", "PersistentKeepalive = soon")
            )
            .unwrap_err()
            .contains("PersistentKeepalive soon is not seconds")
        );
    }

    #[test]
    fn a_config_herder_cannot_use_is_refused_with_why() {
        let refused = |name: &str, text: &str| parse(name, text).unwrap_err();
        assert!(refused("hub", UNIFI).contains("herder's own"));
        assert!(refused("  ", UNIFI).contains("names no tunnel"));
        assert!(
            refused(
                "home",
                &UNIFI.replace("Endpoint = home.example.net:51820\n", "")
            )
            .contains("Endpoint")
        );
        assert!(refused("home", &UNIFI.replace("yAnz5TF+", "short")).contains("line 2"));
        assert!(
            refused(
                "home",
                &format!(
                    "{UNIFI}[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\n"
                )
            )
            .contains("2 [Peer]")
        );
        assert!(
            refused("home", &UNIFI.replace("192.168.3.2/32", "192.168.3.2/33")).contains("prefix")
        );
        assert!(refused("home", "PrivateKey = x").contains("before [Interface]"));
    }

    #[test]
    fn names_make_ids() {
        assert_eq!(id("Home router").unwrap(), "home-router");
        assert_eq!(id(" UniFi: home! ").unwrap(), "unifi-home");
    }

    #[test]
    fn tunnels_are_saved_privately_and_replaced_by_id() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("herder");
        assert_eq!(load(&dir).unwrap(), Vec::new());
        for _ in 0..2 {
            update(&dir, |tunnels| {
                let tunnel = parse("home", UNIFI).unwrap();
                tunnels.retain(|held| held.id != tunnel.id);
                tunnels.push(tunnel);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(load(&dir).unwrap().len(), 1);
        let mode = fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
