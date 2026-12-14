//! How the fleet is reached from outside home, route by route, as the Mac's Remote access
//! page reads it: the machines' addresses and connections, the hub's public address and
//! whether it was seen working, this device's own network interfaces, and the options herder
//! sets up itself (an imported WireGuard config, herder's WireGuard on the hub, Cloudflare).
//! Each route is one the owner set up, or did not, which is a choice, never a problem.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use herder_client_core::{
    ConnectionState, GatewayState, Machine, RouteChoice, RouteKind, WireGuardKind, WireGuardTunnel,
    route_kind,
};
use herder_protocol::{
    CloudflareSettings, HostId, RemoteAccess, RemoteAccessSettings, RouteState, RouteStatus,
    SecretRef, Timestamp, WireGuardSettings,
};

use crate::hub::is_hub;

/// How a route stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// It answered from outside: now, or before.
    Working,
    /// It is set up, and has not been seen working from outside yet.
    Unseen,
    NotSetUp,
    /// Set up, and unused by design: an imported WireGuard config no connection needs now.
    Idle,
    /// It is set up so it cannot work: a public name that resolves only to the LAN, or to
    /// nothing.
    WontWork,
}

impl State {
    /// The state's CSS class, for its mark and tile.
    pub fn class(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Unseen => "unseen",
            Self::NotSetUp => "not-set-up",
            Self::Idle => "idle",
            Self::WontWork => "wont-work",
        }
    }
}

/// "A", "A and B", "A, B and C".
pub fn joined(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Where an address can be reached from, by what it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Loopback, a private range, or a name only a local network resolves.
    Network,
    /// A VPN's range or name: Tailscale's 100.64.0.0/10, fd7a:115c:a1e0::/48 and `*.ts.net`.
    Vpn,
    /// A public name or address.
    Anywhere,
}

/// The ends of names only a local network resolves.
const LOCAL_SUFFIXES: [&str; 5] = [".local", ".lan", ".home", ".internal", ".home.arpa"];

/// The host of `address` without its scheme, port and path, lowercased: `host:port`,
/// `[v6]:port`, or a `wss://host[:port][/path]` URL.
pub fn host_of(address: &str) -> String {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let rest = rest.split('/').next().unwrap_or(rest);
    let host = if let Some(v6) = rest.strip_prefix('[') {
        v6.split(']').next().unwrap_or(v6)
    } else {
        rest.split(':').next().unwrap_or(rest)
    };
    host.to_lowercase()
}

impl Scope {
    pub fn of(address: &str) -> Self {
        let host = host_of(address);
        let octets: Vec<Option<u8>> = host.split('.').map(|part| part.parse().ok()).collect();
        if octets.len() == 4 && octets.iter().all(Option::is_some) {
            let (first, second) = (octets[0].unwrap_or(0), octets[1].unwrap_or(0));
            return match (first, second) {
                (10 | 127, _) | (192, 168) | (169, 254) | (172, 16..=31) => Self::Network,
                (100, 64..=127) => Self::Vpn,
                _ => Self::Anywhere,
            };
        }
        if host.contains(':') {
            // An IPv6 address: Tailscale's range, then loopback, unique local and link local.
            return if host.starts_with("fd7a:115c:a1e0:") {
                Self::Vpn
            } else if host == "::1"
                || host.starts_with("fc")
                || host.starts_with("fd")
                || host.starts_with("fe80:")
            {
                Self::Network
            } else {
                Self::Anywhere
            };
        }
        if host.ends_with(".ts.net") {
            Self::Vpn
        } else if !host.contains('.') || LOCAL_SUFFIXES.iter().any(|end| host.ends_with(end)) {
            Self::Network
        } else {
            Self::Anywhere
        }
    }
}

/// Whether `address` is a tunnel's URL, whose upgrade can carry headers.
pub fn takes_headers(address: &str) -> bool {
    address.starts_with("wss://") || address.starts_with("ws://")
}

/// "Sends cf-access-client-id, cf-access-client-secret", or nothing.
pub fn headers_summary(names: &[String]) -> Option<String> {
    let mut names = names.to_vec();
    names.sort();
    (!names.is_empty()).then(|| format!("Sends {}", names.join(", ")))
}

/// `text` as headers: each nonblank line `Name: value`; else what is wrong with a line.
pub fn parse_headers(text: &str) -> Result<HashMap<String, String>, String> {
    let mut headers = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(format!("“{line}” is not Name: value"));
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(format!("“{line}” names no header"));
        }
        headers.insert(name.to_owned(), value.trim().to_owned());
    }
    Ok(headers)
}

/// What the connection in use to a machine goes over, as the Mac's `MachineRoute` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Local,
    Tailscale,
    Tunnel,
    Internet,
    Hub(String),
    OwnVpn,
    HubWireGuard,
    Relay,
}

impl Route {
    pub fn of(address: &str, machines: &[Machine]) -> Self {
        match route_kind(address.to_owned()) {
            RouteKind::OwnVpn { .. } => return Self::OwnVpn,
            RouteKind::HubWireGuard => return Self::HubWireGuard,
            RouteKind::CloudflareRelay => return Self::Relay,
            RouteKind::Hub { hub } => {
                return Self::Hub(
                    machines
                        .iter()
                        .find(|m| m.host_id == hub)
                        .map_or(hub.to_string(), |m| m.name.clone()),
                );
            }
            _ => {}
        }
        if address.starts_with("wss://") {
            return Self::Tunnel;
        }
        match Scope::of(address) {
            Scope::Network => Self::Local,
            Scope::Vpn => Self::Tailscale,
            Scope::Anywhere => Self::Internet,
        }
    }

    /// The route of `machine`'s connection; `None` while it is not connected.
    pub fn of_machine(machine: &Machine, machines: &[Machine]) -> Option<Self> {
        match (&machine.connection, &machine.address) {
            (ConnectionState::Connected, Some(address)) => Some(Self::of(address, machines)),
            _ => None,
        }
    }

    /// "Tailscale", "Through herder-hub".
    pub fn name(&self) -> String {
        match self {
            Self::Local => "Local network".to_owned(),
            Self::Tailscale => "Tailscale".to_owned(),
            Self::Tunnel => "Tunnel".to_owned(),
            Self::Internet => "Internet".to_owned(),
            Self::Hub(hub) => format!("Through {hub}"),
            Self::OwnVpn => "Your WireGuard".to_owned(),
            Self::HubWireGuard => "herder’s VPN".to_owned(),
            Self::Relay => "Cloudflare relay".to_owned(),
        }
    }
}

/// What is known of whether a hub's public address reaches it from outside its network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicCheck {
    /// Not seen to work from outside yet.
    Unchecked,
    /// This device is connected to the hub through it now.
    Connected,
    /// Its name resolves only to these local-network addresses.
    LocalOnly(Vec<String>),
    /// Its name resolves to nothing.
    Unresolved,
}

/// Whether `host` is a name, not an IP address.
pub fn needs_lookup(host: &str) -> bool {
    if host.contains(':') {
        return false;
    }
    let parts: Vec<&str> = host.split('.').collect();
    !(parts.len() == 4 && parts.iter().all(|part| part.parse::<u8>().is_ok()))
}

impl PublicCheck {
    fn new(address: &str, hub: &Machine, resolved: &HashMap<String, Vec<String>>) -> Self {
        if hub.connection == ConnectionState::Connected && hub.address.as_deref() == Some(address) {
            return Self::Connected;
        }
        let host = host_of(address);
        let Some(found) = resolved.get(&host).filter(|_| needs_lookup(&host)) else {
            return Self::Unchecked;
        };
        if found.is_empty() {
            Self::Unresolved
        } else if found.iter().all(|ip| {
            let with_port = if ip.contains(':') {
                format!("[{ip}]:0")
            } else {
                format!("{ip}:0")
            };
            Scope::of(&with_port) == Scope::Network
        }) {
            Self::LocalOnly(found.clone())
        } else {
            Self::Unchecked
        }
    }
}

/// IPv4 addresses as numbers, in host byte order.
pub mod ipv4 {
    pub fn parse(text: &str) -> Option<u32> {
        let parts: Vec<&str> = text.split('.').collect();
        if parts.len() != 4 {
            return None;
        }
        parts.iter().try_fold(0u32, |value, part| {
            Some(value << 8 | u32::from(part.parse::<u8>().ok()?))
        })
    }

    pub fn format(ip: u32) -> String {
        format!(
            "{}.{}.{}.{}",
            ip >> 24,
            ip >> 16 & 0xFF,
            ip >> 8 & 0xFF,
            ip & 0xFF
        )
    }

    /// The /24 `ip` is in: "172.20.40.0/24".
    pub fn subnet(ip: u32) -> String {
        format!("{}/24", format(ip & 0xFFFF_FF00))
    }

    /// Whether `ip` is in a range a home network uses: 10/8, 172.16/12, 192.168/16.
    pub fn is_home(ip: u32) -> bool {
        ip >> 24 == 10 || ip >> 20 == 0xAC1 || ip >> 16 == 0xC0A8
    }

    /// Whether `ip` is in Tailscale's 100.64.0.0/10.
    pub fn is_tailscale(ip: u32) -> bool {
        ip >> 22 == 401
    }
}

/// What the address typed for home, in herder's VPN's setup, says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeAddress {
    Empty,
    /// A public name or IP, as devices send to it: "home.example.net:51900".
    Reachable(String),
    /// An address in 100.64.0.0/10, which a provider shares among its customers behind
    /// CGNAT: nothing from outside reaches the router at it.
    SharedByProvider,
    /// An address inside a home network, not the one the router has on the internet.
    InsideHome,
}

impl HomeAddress {
    /// What `typed` ("home.example.net", "203.0.113.7", either with a port) says, the hub's
    /// WireGuard on `port`.
    pub fn new(typed: &str, port: u16) -> Self {
        let host = host_of(typed.trim());
        if host.is_empty() {
            return Self::Empty;
        }
        match ipv4::parse(&host) {
            Some(ip) if ipv4::is_tailscale(ip) => Self::SharedByProvider,
            Some(ip) if ipv4::is_home(ip) || ip >> 24 == 127 => Self::InsideHome,
            _ => Self::Reachable(format!("{host}:{port}")),
        }
    }

    /// Why it can't be used, a callout's title and message; `None` when it can.
    pub fn problem(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Empty | Self::Reachable(_) => None,
            Self::SharedByProvider => Some((
                "Your internet provider shares this address",
                "It’s behind CGNAT, so nothing from outside reaches your router. Use Cloudflare \
                 instead: Hub › Remote access › Cloudflare.",
            )),
            Self::InsideHome => Some((
                "That address is inside your home",
                "Use the one your router has on the internet: its status page shows it.",
            )),
        }
    }

    /// The home address of `hub` its router forwards to: "172.20.40.200"; `None` when it
    /// lists none.
    pub fn lan(hub: &Machine) -> Option<String> {
        hub.addresses
            .iter()
            .map(|address| host_of(address))
            .find(|host| ipv4::parse(host).is_some_and(ipv4::is_home))
    }
}

/// The port forward, with the hub's values: "On your router, forward UDP port 51900 to
/// 172.20.40.200, herder-hub's home address."
pub fn forward(port: u16, lan: Option<&str>, hub_name: &str) -> String {
    let target = lan.map_or_else(
        || hub_name.to_owned(),
        |lan| format!("{lan}, {hub_name}’s home address"),
    );
    format!(
        "On your router, forward UDP port {port} to {target}. A hub in Kubernetes takes it on its \
         Service."
    )
}

/// An IPv4 network interface of this device that is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// "wlan0", "wg0".
    pub name: String,
    pub address: u32,
    pub netmask: u32,
}

impl Interface {
    /// Whether it is a tunnel's, a VPN's, rather than a network this device is on.
    pub fn is_tunnel(&self) -> bool {
        ["utun", "ipsec", "ppp", "tun", "tap", "wg", "tailscale"]
            .iter()
            .any(|prefix| self.name.starts_with(prefix))
    }

    /// Whether `ip` is on its network.
    pub fn contains(&self, ip: u32) -> bool {
        self.address & self.netmask == ip & self.netmask
    }

    /// This device's IPv4 interfaces that are up, loopback aside.
    pub fn current() -> Vec<Self> {
        let Ok(addresses) = nix::ifaddrs::getifaddrs() else {
            return Vec::new();
        };
        addresses
            .filter(|entry| {
                entry.flags.contains(nix::net::if_::InterfaceFlags::IFF_UP)
                    && !entry
                        .flags
                        .contains(nix::net::if_::InterfaceFlags::IFF_LOOPBACK)
            })
            .filter_map(|entry| {
                let address = entry.address?.as_sockaddr_in()?.ip();
                let netmask = entry.netmask?.as_sockaddr_in()?.ip();
                Some(Self {
                    name: entry.interface_name,
                    address: u32::from(address),
                    netmask: u32::from(netmask),
                })
            })
            .collect()
    }
}

/// When each route last worked from outside, on this device, so at home the page still says
/// the router's VPN worked yesterday: seconds since 1970 by route, "hub:<address>",
/// "tailscale:<host id>", "vpn:<subnet>", "wg:<imported config id>". Kept in a file of the
/// app's when it has one.
#[derive(Clone, Debug, Default)]
pub struct Sightings {
    pub seen: BTreeMap<String, i64>,
    path: Option<PathBuf>,
}

impl Sightings {
    /// The sightings kept at `path`.
    pub fn at(path: PathBuf) -> Self {
        let seen = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            seen,
            path: Some(path),
        }
    }

    /// Each of `keys` seen at `now`; whether any changed.
    pub fn record(&mut self, keys: &[String], now: Timestamp) -> bool {
        let mut changed = false;
        for key in keys {
            // A minute apart at most, so the file is not written on every redraw.
            let last = self.seen.get(key).copied().unwrap_or(0);
            if now.as_second() - last >= 60 {
                self.seen.insert(key.clone(), now.as_second());
                changed = true;
            }
        }
        if changed
            && let Some(path) = &self.path
            && let Ok(json) = serde_json::to_vec(&self.seen)
        {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, json);
        }
        changed
    }

    fn get(&self, key: &str) -> Option<Timestamp> {
        self.seen
            .get(key)
            .and_then(|seconds| Timestamp::from_second(*seconds).ok())
    }
}

/// How a route the hub runs in Cloudflare stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub url: String,
    pub state: State,
    pub error: Option<String>,
}

impl Status {
    fn of(status: &RouteStatus) -> Self {
        Self {
            url: status.url.clone(),
            state: match status.state {
                RouteState::Up => State::Working,
                RouteState::SettingUp => State::Unseen,
                RouteState::Failed => State::WontWork,
            },
            error: status.error.clone(),
        }
    }

    pub fn host(&self) -> String {
        host_of(&self.url)
    }

    /// What it says beside its name: its host, "Failed: …", "Setting up host…".
    pub fn said(&self) -> String {
        match self.state {
            State::Working => self.host(),
            State::WontWork => {
                let message = self.error.as_deref().unwrap_or("Cloudflare refused it");
                let mut chars = message.chars();
                let first: String = chars
                    .next()
                    .into_iter()
                    .flat_map(char::to_uppercase)
                    .collect();
                format!("Failed: {first}{}", chars.as_str())
            }
            _ => format!("Setting up {}…", self.host()),
        }
    }
}

/// A WireGuard config herder carries its own connections through, imported or the hub's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    pub up: bool,
    /// The hub it enrolls with; `None` for an imported config.
    pub hub: Option<HostId>,
}

impl Tunnel {
    pub fn of(tunnel: &WireGuardTunnel) -> Self {
        Self {
            id: tunnel.id.clone(),
            name: tunnel.name.clone(),
            endpoint: tunnel.endpoint.clone(),
            allowed_ips: tunnel.allowed_ips.clone(),
            up: tunnel.up,
            hub: match &tunnel.kind {
                WireGuardKind::Hub { host_id } => Some(host_id.clone()),
                WireGuardKind::Imported => None,
            },
        }
    }
}

/// The hub's WireGuard port unless set otherwise.
pub const DEFAULT_PORT: u16 = herder_protocol::DEFAULT_WIREGUARD_PORT;

/// What a route set up but not yet seen working says.
pub const SHOWS_ONCE_USED: &str = "Shows as working once this device uses it away from home";

/// The hub secret the Cloudflare API token is kept in, where `herder hub tunnel` puts it
/// too, so either finds the other's.
pub const TOKEN_SET: &str = "cloudflare";
pub const TOKEN_NAME: &str = "CLOUDFLARE_API_TOKEN";

/// The remote access options herder sets up itself, beside the routes the owner runs: the
/// WireGuard configs on this device, and what the hub offers and is set to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub hub: Option<HostId>,
    /// Whether this device owns the hub, so it may change what the hub sets up.
    pub owner: bool,
    /// Whether the hub answered `get_remote_access`.
    pub answered: bool,
    /// Why the hub could not say.
    pub problem: Option<String>,
    /// Whether this device is not connected to the hub, so it cannot be asked.
    pub offline: bool,
    /// herder's WireGuard on the hub: its endpoint while it is on.
    pub hub_wireguard: Option<String>,
    pub enrolled: bool,
    pub wireguard_port: Option<u16>,
    pub wireguard_endpoint: String,
    pub cloudflare_account: String,
    pub cloudflare_token: Option<SecretRef>,
    pub relay_on: bool,
    pub tunnel_hostname: String,
    pub relay: Option<Status>,
    pub tunnel: Option<Status>,
    pub tunnels: Vec<Tunnel>,
    /// How this device's connections leave it: through the herder that runs on it, which then
    /// holds the configs for the app and itself, or the app's own.
    pub gateway: GatewayState,
}

impl Options {
    /// The hub's answer folded in.
    pub fn read(&mut self, offer: &RemoteAccess) {
        self.answered = true;
        self.problem = None;
        self.hub_wireguard = offer.wireguard.as_ref().map(|w| w.endpoint.clone());
        self.enrolled = offer.wireguard.as_ref().is_some_and(|w| w.enrolled);
        self.relay = offer.relay.as_ref().map(Status::of);
        self.tunnel = offer.tunnel.as_ref().map(Status::of);
        let settings = offer.settings.as_ref();
        let wireguard = settings.and_then(|s| s.wireguard.as_ref());
        self.wireguard_port = wireguard.map(|w| w.port);
        self.wireguard_endpoint = wireguard.map(|w| w.endpoint.clone()).unwrap_or_default();
        let cloudflare = settings.and_then(|s| s.cloudflare.as_ref());
        self.cloudflare_account = cloudflare.map(|c| c.account_id.clone()).unwrap_or_default();
        self.cloudflare_token = cloudflare.map(|c| c.api_token.clone());
        self.relay_on = cloudflare.is_some_and(|c| c.relay);
        self.tunnel_hostname = cloudflare
            .and_then(|c| c.tunnel_hostname.clone())
            .unwrap_or_default();
    }

    /// The configs imported on this device, not the hub's.
    pub fn imported(&self) -> Vec<&Tunnel> {
        self.tunnels.iter().filter(|t| t.hub.is_none()).collect()
    }

    pub fn own_vpn_state(&self) -> State {
        let imported = self.imported();
        if imported.iter().any(|t| t.up) {
            State::Working
        } else if imported.is_empty() {
            State::NotSetUp
        } else {
            State::Idle
        }
    }

    pub fn hub_wireguard_state(&self) -> State {
        if self.hub_wireguard.is_none() {
            return State::NotSetUp;
        }
        if self
            .tunnels
            .iter()
            .any(|t| t.hub.is_some() && t.hub == self.hub && t.up)
        {
            return State::Working;
        }
        if self.enrolled {
            State::Unseen
        } else {
            State::NotSetUp
        }
    }

    pub fn relay_state(&self) -> State {
        self.relay.as_ref().map_or(State::NotSetUp, |s| s.state)
    }

    pub fn tunnel_state(&self) -> State {
        self.tunnel.as_ref().map_or(State::NotSetUp, |s| s.state)
    }

    /// Cloudflare as one row: the worse of the tunnel and the relay when one failed, else
    /// the better.
    pub fn cloudflare_state(&self) -> State {
        let states = [self.tunnel_state(), self.relay_state()];
        if states.contains(&State::WontWork) {
            State::WontWork
        } else if states.contains(&State::Working) {
            State::Working
        } else if states.contains(&State::Unseen) {
            State::Unseen
        } else {
            State::NotSetUp
        }
    }

    /// What the options the hub runs say while its answer is not in: "Checking…", "Hub
    /// offline", "Couldn’t check"; `None` once it answered, or with no hub.
    pub fn pending(&self) -> Option<&'static str> {
        if self.hub.is_none() || self.answered {
            return None;
        }
        Some(if self.problem.is_some() {
            "Couldn’t check"
        } else if self.offline {
            "Hub offline"
        } else {
            "Checking…"
        })
    }

    /// The settings with herder's WireGuard as given, keeping the rest; `None` turns it off.
    pub fn with_wireguard(&self, wireguard: Option<WireGuardSettings>) -> RemoteAccessSettings {
        RemoteAccessSettings {
            wireguard,
            cloudflare: self.cloudflare(),
        }
    }

    /// The settings with Cloudflare as given, keeping the WireGuard ones; `None` removes it.
    pub fn with_cloudflare(&self, cloudflare: Option<CloudflareSettings>) -> RemoteAccessSettings {
        RemoteAccessSettings {
            wireguard: self.wireguard_port.map(|port| WireGuardSettings {
                port,
                endpoint: self.wireguard_endpoint.clone(),
            }),
            cloudflare,
        }
    }

    /// The Cloudflare settings as they stand; `None` with none.
    pub fn cloudflare(&self) -> Option<CloudflareSettings> {
        let token = self.cloudflare_token.clone()?;
        if self.cloudflare_account.is_empty() {
            return None;
        }
        Some(CloudflareSettings {
            account_id: self.cloudflare_account.clone(),
            api_token: token,
            relay: self.relay_on,
            tunnel_hostname: (!self.tunnel_hostname.is_empty())
                .then(|| self.tunnel_hostname.clone()),
        })
    }
}

/// Why the hub could not say what it offers, in a line.
pub fn explain(error: &str) -> String {
    if error.contains("unsupported") || error.contains("unknown variant") {
        "The hub’s herder is too old for this. Update it from Hub › Updates.".to_owned()
    } else {
        error.to_owned()
    }
}

/// Through the hub, at its public address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HubReach {
    pub name: Option<String>,
    pub host_id: Option<HostId>,
    /// Its furthest-reaching public address; `None` with none.
    pub address: Option<String>,
    /// The headers this device sends a proxy in front of that address.
    pub front_door: Vec<String>,
    /// "Sign in…" or "Sign in again…" while a login proxy in front of that address wants a
    /// browser sign-in.
    pub sign_in: Option<String>,
    pub signed_in: bool,
    pub check: Option<PublicCheck>,
    pub last_seen: Option<Timestamp>,
    pub relays: Vec<String>,
    pub state: Option<State>,
}

impl HubReach {
    pub fn host(&self) -> Option<String> {
        self.address.as_deref().map(host_of)
    }

    /// The host to look up, when it is a name.
    pub fn lookup(&self) -> Option<String> {
        self.host().filter(|host| needs_lookup(host))
    }

    pub fn state(&self) -> State {
        self.state.unwrap_or(State::NotSetUp)
    }
}

/// A machine with a Tailscale address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscaleMachine {
    pub name: String,
    pub answering: bool,
    pub last_seen: Option<Timestamp>,
}

/// A machine with an address through an imported WireGuard config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelUse {
    pub host_id: HostId,
    pub name: String,
    pub address: String,
    /// Whether its connection runs through the config now.
    pub carried: bool,
    /// The route it is connected over instead; `None` while not connected.
    pub instead: Option<String>,
}

/// What `RemoteSightings` keys a router's VPN subnet by, and an imported config by.
const VPN_KEY: &str = "vpn:";
const TUNNEL_KEY: &str = "wg:";

/// How this fleet is reached from outside home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub hub: HubReach,
    pub tailscale: Vec<TailscaleMachine>,
    pub tailscale_state: State,
    /// The home subnets that answered through a router's VPN, when it last worked (`None`
    /// while it works now), and its state.
    pub router_subnets: Vec<String>,
    pub router_last_seen: Option<Timestamp>,
    pub router_state: State,
    pub home_subnets: Vec<String>,
    /// What this device saw working from outside just now, to remember.
    pub sightings: Vec<String>,
    pub tunnels_seen: HashMap<String, Timestamp>,
    pub tunnel_uses: HashMap<String, Vec<TunnelUse>>,
    pub options: Options,
    pub now: Timestamp,
}

/// The hub with a public address, else the first; `None` with none.
pub fn hub_among(machines: &[Machine]) -> Option<&Machine> {
    let hubs: Vec<&Machine> = machines.iter().filter(|m| is_hub(m)).collect();
    hubs.iter()
        .find(|hub| {
            hub.addresses
                .iter()
                .any(|a| Scope::of(a) == Scope::Anywhere)
        })
        .or(hubs.first())
        .copied()
}

impl Reach {
    /// The fleet's reach through `hub_id`, or through [`hub_among`] with none given.
    pub fn new(
        machines: &[Machine],
        hub_id: Option<&HostId>,
        resolved: &HashMap<String, Vec<String>>,
        interfaces: &[Interface],
        seen: &Sightings,
        options: Options,
        now: Timestamp,
    ) -> Self {
        let mut sightings = Vec::new();
        let chosen = match hub_id {
            Some(id) => machines.iter().find(|m| &m.host_id == id && is_hub(m)),
            None => hub_among(machines),
        };
        let hub = match chosen {
            Some(pick) => {
                let address = pick
                    .addresses
                    .iter()
                    .find(|a| Scope::of(a) == Scope::Anywhere)
                    .cloned();
                let check = address.as_deref().map_or(PublicCheck::Unchecked, |a| {
                    PublicCheck::new(a, pick, resolved)
                });
                let key = address.as_ref().map(|a| format!("hub:{a}"));
                let last_seen = key.as_deref().and_then(|key| seen.get(key));
                if check == PublicCheck::Connected
                    && let Some(key) = &key
                {
                    sightings.push(key.clone());
                }
                let state = match (&address, &check) {
                    (None, _) => State::NotSetUp,
                    (_, PublicCheck::LocalOnly(_) | PublicCheck::Unresolved) => State::WontWork,
                    (_, PublicCheck::Connected) => State::Working,
                    _ if last_seen.is_none() => State::Unseen,
                    _ => State::Working,
                };
                let door = address
                    .as_ref()
                    .and_then(|a| pick.front_doors.iter().find(|d| &d.address == a));
                let sign_in = door.and_then(|door| {
                    door.sign_in.then(|| {
                        if door.expires_at.is_none() {
                            "Sign in…".to_owned()
                        } else {
                            "Sign in again…".to_owned()
                        }
                    })
                });
                let mut front_door = address
                    .as_ref()
                    .and_then(|a| pick.address_headers.get(a))
                    .cloned()
                    .unwrap_or_default();
                front_door.sort();
                let mut relays: Vec<String> = pick
                    .hosts
                    .iter()
                    .filter(|h| h.relay)
                    .map(|h| h.host_name.clone())
                    .collect();
                relays.sort_by_key(|name| name.to_lowercase());
                HubReach {
                    name: Some(pick.name.clone()),
                    host_id: Some(pick.host_id.clone()),
                    address,
                    front_door,
                    signed_in: door.is_some() && sign_in.is_none(),
                    sign_in,
                    check: Some(check),
                    last_seen,
                    relays,
                    state: Some(state),
                }
            }
            None => HubReach::default(),
        };

        // Tailscale: every machine with an address in its ranges, and whether it answers there.
        let mut tailscale = Vec::new();
        for machine in machines {
            let answering = Route::of_machine(machine, machines) == Some(Route::Tailscale);
            if !answering && !machine.addresses.iter().any(|a| Scope::of(a) == Scope::Vpn) {
                continue;
            }
            let key = format!("tailscale:{}", machine.host_id);
            if answering {
                sightings.push(key.clone());
            }
            tailscale.push(TailscaleMachine {
                name: machine.name.clone(),
                answering,
                last_seen: seen.get(&key),
            });
        }
        tailscale.sort_by_key(|m| m.name.to_lowercase());
        let tailscale_state = if tailscale.is_empty() {
            State::NotSetUp
        } else if tailscale
            .iter()
            .any(|m| m.answering || m.last_seen.is_some())
        {
            State::Working
        } else {
            State::Unseen
        };

        // A router's VPN: a machine connected at a home address on none of this device's own
        // networks, while this device has a tunnel up that is not Tailscale's.
        let networks: Vec<&Interface> = interfaces.iter().filter(|i| !i.is_tunnel()).collect();
        let tunnelled = interfaces
            .iter()
            .any(|i| i.is_tunnel() && !ipv4::is_tailscale(i.address));
        let mut through_router: Vec<String> = Vec::new();
        if tunnelled {
            for machine in machines {
                if machine.connection != ConnectionState::Connected {
                    continue;
                }
                let Some(ip) = machine
                    .address
                    .as_deref()
                    .and_then(|a| ipv4::parse(&host_of(a)))
                else {
                    continue;
                };
                if ipv4::is_home(ip) && !networks.iter().any(|n| n.contains(ip)) {
                    let subnet = ipv4::subnet(ip);
                    if !through_router.contains(&subnet) {
                        through_router.push(subnet);
                    }
                }
            }
        }
        through_router.sort();
        let remembered: Vec<(&String, &i64)> = seen
            .seen
            .iter()
            .filter(|(key, _)| key.starts_with(VPN_KEY))
            .collect();
        let (router_subnets, router_last_seen, router_state) = if !through_router.is_empty() {
            sightings.extend(through_router.iter().map(|s| format!("{VPN_KEY}{s}")));
            (through_router, None, State::Working)
        } else if let Some(last) = remembered.iter().map(|(_, at)| **at).max() {
            (
                remembered
                    .iter()
                    .map(|(key, _)| key[VPN_KEY.len()..].to_owned())
                    .collect(),
                Timestamp::from_second(last).ok(),
                State::Working,
            )
        } else {
            (Vec::new(), None, State::NotSetUp)
        };

        let subnets = |addresses: Vec<&String>| {
            let mut found: Vec<String> = addresses
                .into_iter()
                .filter_map(|a| ipv4::parse(&host_of(a)))
                .filter(|ip| ipv4::is_home(*ip))
                .map(ipv4::subnet)
                .collect();
            found.sort();
            found.dedup();
            found
        };
        let in_use = subnets(
            machines
                .iter()
                .filter(|m| m.connection == ConnectionState::Connected)
                .filter_map(|m| m.address.as_ref())
                .collect(),
        );
        let home_subnets = if in_use.is_empty() {
            subnets(machines.iter().flat_map(|m| &m.addresses).collect())
        } else {
            in_use
        };

        // Each imported WireGuard config up now, and when each last was.
        sightings.extend(
            options
                .imported()
                .iter()
                .filter(|t| t.up)
                .map(|t| format!("{TUNNEL_KEY}{}", t.id)),
        );
        let tunnels_seen = seen
            .seen
            .keys()
            .filter_map(|key| key.strip_prefix(TUNNEL_KEY))
            .filter_map(|id| Some((id.to_owned(), seen.get(&format!("{TUNNEL_KEY}{id}"))?)))
            .collect();
        let mut tunnel_uses = HashMap::new();
        for tunnel in options.imported() {
            let prefix = format!("wg://{}/", tunnel.id);
            let uses = machines
                .iter()
                .filter_map(|machine| {
                    let address = machine.addresses.iter().find(|a| a.starts_with(&prefix))?;
                    let connected = machine.connection == ConnectionState::Connected;
                    let carried = connected && machine.address.as_ref() == Some(address);
                    Some(TunnelUse {
                        host_id: machine.host_id.clone(),
                        name: machine.name.clone(),
                        address: address.clone(),
                        carried,
                        instead: (connected && !carried)
                            .then(|| Route::of_machine(machine, machines).map(|r| r.name()))
                            .flatten(),
                    })
                })
                .collect();
            tunnel_uses.insert(tunnel.id.clone(), uses);
        }

        Self {
            hub,
            tailscale,
            tailscale_state,
            router_subnets,
            router_last_seen,
            router_state,
            home_subnets,
            sightings,
            tunnels_seen,
            tunnel_uses,
            options,
            now,
        }
    }

    /// "just now", "2h ago".
    pub fn ago(&self, at: Timestamp) -> String {
        match crate::lists::age(at, self.now).as_str() {
            "now" => "just now".to_owned(),
            age => format!("{age} ago"),
        }
    }

    /// An imported config's status, saying why when no connection uses it.
    pub fn status(&self, tunnel: &Tunnel) -> String {
        let uses = self
            .tunnel_uses
            .get(&tunnel.id)
            .cloned()
            .unwrap_or_default();
        let carried: Vec<String> = uses
            .iter()
            .filter(|u| u.carried)
            .map(|u| u.name.clone())
            .collect();
        if !carried.is_empty() {
            // Working: the row's mark and the way's value say so; the line says where it goes.
            return format!("Carries {}", joined(&carried));
        }
        if tunnel.up {
            return tunnel.endpoint.clone();
        }
        if let Some(used) = self.tryable(tunnel)
            && let Some(instead) = &used.instead
        {
            return format!("Not used: {} is connected through {instead}", used.name);
        }
        if uses.is_empty() {
            return "Not used: no machine has a home address inside it".to_owned();
        }
        self.tunnels_seen
            .get(&tunnel.id)
            .map_or("Idle · comes up when herder needs it".to_owned(), |at| {
                format!("Idle · last used {}", self.ago(*at))
            })
    }

    /// A machine connected over another route that has an address through `tunnel`: the
    /// one **Try It Now** reconnects through it.
    pub fn tryable(&self, tunnel: &Tunnel) -> Option<TunnelUse> {
        if tunnel.up {
            return None;
        }
        self.tunnel_uses
            .get(&tunnel.id)?
            .iter()
            .find(|u| u.instead.is_some())
            .cloned()
    }

    /// What carries the fleet from outside now, for the summary: "herder’s VPN", "Tailscale".
    fn carriers(&self) -> Vec<String> {
        [
            (self.hub.state(), "the hub’s public address"),
            (self.options.hub_wireguard_state(), "herder’s VPN"),
            (self.options.own_vpn_state(), "your router’s VPN"),
            (self.tailscale_state, "Tailscale"),
            (self.router_state, "a VPN app on this device"),
            (self.options.relay_state(), "the Cloudflare relay"),
        ]
        .into_iter()
        .filter(|(state, _)| *state == State::Working)
        .map(|(_, name)| name.to_owned())
        .collect()
    }

    /// Where the fleet is reached from, in one plain sentence: the Hub tab row's title.
    /// "Works only at home", "Works from anywhere through herder’s VPN".
    pub fn headline(&self) -> String {
        if self.overall() == State::Working {
            return format!("Works from anywhere through {}", joined(&self.carriers()));
        }
        let set = |through: &str| format!("Set to work from anywhere through {through}");
        if self.hub.state() == State::WontWork {
            "Works only at home".to_owned()
        } else if self.options.hub_wireguard.is_some() {
            set("herder’s VPN")
        } else if self.options.cloudflare_state() == State::Unseen {
            set("Cloudflare")
        } else if self.hub.state() == State::Unseen {
            set("the hub’s public address")
        } else if self.options.own_vpn_state() == State::Idle {
            set("your router’s VPN")
        } else {
            "Works only at home".to_owned()
        }
    }

    /// The Hub tab row's second line: what is wrong or what is left; empty when the
    /// headline says it all.
    pub fn detail(&self) -> String {
        if self.overall() == State::Working {
            String::new()
        } else if self.hub.state() == State::WontWork {
            format!(
                "The hub’s public address {} doesn’t reach it from outside",
                self.hub.host().unwrap_or_default()
            )
        } else if self.options.hub_wireguard.is_some() {
            if self.options.enrolled {
                SHOWS_ONCE_USED.to_owned()
            } else {
                "This device joins it on its next connection".to_owned()
            }
        } else if self.options.cloudflare_state() == State::Unseen {
            "Cloudflare is still setting it up".to_owned()
        } else if self.hub.state() == State::Unseen || self.options.own_vpn_state() == State::Idle {
            SHOWS_ONCE_USED.to_owned()
        } else if self.tailscale_state == State::Unseen {
            "Your machines have Tailscale addresses: with Tailscale on this device, they work \
             from anywhere"
                .to_owned()
        } else {
            String::new()
        }
    }

    /// The fleet's reach in a sentence or two, the Remote access page's status.
    pub fn summary(&self) -> String {
        let detail = self.detail();
        if detail.is_empty() {
            self.headline()
        } else {
            format!("{}. {detail}.", self.headline())
        }
    }

    /// Whether the owner's hub runs no way in from outside (herder's VPN, a tunnel, the
    /// relay, a public address) and nothing else reaches the fleet away from home: Hub's
    /// Needs you offers the router's VPN.
    pub fn only_at_home(&self) -> bool {
        let options = &self.options;
        options.owner
            && options.answered
            && options.hub_wireguard.is_none()
            && options.relay.is_none()
            && options.tunnel.is_none()
            && options.imported().is_empty()
            && self.hub.address.is_none()
            && self.overall() != State::Working
    }

    /// The fleet's state as one mark: working when any route works, else won't work when
    /// the hub's address does not, else set up and unseen, else idle, else not set up.
    pub fn overall(&self) -> State {
        let states = [
            self.hub.state(),
            self.tailscale_state,
            self.router_state,
            self.options.own_vpn_state(),
            self.options.hub_wireguard_state(),
            self.options.relay_state(),
        ];
        if states.contains(&State::Working) {
            State::Working
        } else if self.hub.state() == State::WontWork {
            State::WontWork
        } else if states.contains(&State::Unseen) {
            State::Unseen
        } else if states.contains(&State::Idle) {
            State::Idle
        } else {
            State::NotSetUp
        }
    }

    pub fn front_door_state(&self) -> State {
        if self.hub.signed_in {
            State::Working
        } else if self.hub.sign_in.is_some() {
            State::Unseen
        } else {
            State::NotSetUp
        }
    }

    /// What is known of the hub's public address.
    pub fn checked(&self) -> String {
        match &self.hub.check {
            Some(PublicCheck::Connected) => "Connected through it now".to_owned(),
            Some(PublicCheck::LocalOnly(found)) => {
                format!("Resolves only to your local network ({})", found.join(", "))
            }
            Some(PublicCheck::Unresolved) => "Doesn’t resolve".to_owned(),
            _ => self
                .hub
                .last_seen
                .map_or("Not seen working from outside yet".to_owned(), |at| {
                    format!("Worked from outside {}", self.ago(at))
                }),
        }
    }

    /// What a machine's row under Tailscale says.
    pub fn tailscale_label(&self, machine: &TailscaleMachine) -> String {
        if machine.answering {
            return "Answers on it now".to_owned();
        }
        machine
            .last_seen
            .map_or("Has a Tailscale address".to_owned(), |at| {
                format!("Answered {}", self.ago(at))
            })
    }
}

/// A machine's address as a route, with the user's choice for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub address: String,
    /// "Local network", "Tailscale", "Through herder-hub".
    pub name: String,
    pub choice: RouteChoice,
    pub in_use: bool,
}

/// A machine's addresses as routes, in the order they are tried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRoutes {
    pub host_id: HostId,
    pub name: String,
    pub entries: Vec<Entry>,
    /// The route in use; `None` while not connected.
    pub route: Option<String>,
    pub round_trip_ms: Option<u32>,
    /// "Slow", "Connecting…", "Offline"; `None` while good.
    pub signal: Option<&'static str>,
}

/// The average round trip from which a link reads slow.
const SLOW_MS: u32 = 300;

impl MachineRoutes {
    pub fn new(machine: &Machine, machines: &[Machine]) -> Self {
        let connected = (machine.connection == ConnectionState::Connected)
            .then(|| machine.address.clone())
            .flatten();
        let entries = machine
            .addresses
            .iter()
            .map(|address| Entry {
                address: address.clone(),
                name: Route::of(address, machines).name(),
                choice: if machine.pinned_address.as_ref() == Some(address) {
                    RouteChoice::Pinned
                } else if machine.disabled_addresses.contains(address) {
                    RouteChoice::Disabled
                } else {
                    RouteChoice::Auto
                },
                in_use: connected.as_ref() == Some(address),
            })
            .collect();
        let signal = match &machine.connection {
            ConnectionState::Connected
                if machine.quality.average_rtt_ms.unwrap_or(0) >= SLOW_MS =>
            {
                Some("Slow")
            }
            ConnectionState::Connected => None,
            ConnectionState::Connecting => Some("Connecting…"),
            ConnectionState::Disconnected { .. } => Some("Offline"),
        };
        Self {
            host_id: machine.host_id.clone(),
            name: machine.name.clone(),
            entries,
            route: Route::of_machine(machine, machines).map(|r| r.name()),
            round_trip_ms: connected.and(machine.quality.last_rtt_ms),
            signal,
        }
    }

    /// The row's line: "Tailscale · 38 ms", "Offline", "Pinned to Home network".
    pub fn line(&self) -> String {
        let mut said = vec![
            self.route
                .clone()
                .or(self.signal.map(str::to_owned))
                .unwrap_or_else(|| "Offline".to_owned()),
        ];
        if let Some(ms) = self.round_trip_ms {
            said.push(format!("{ms} ms"));
        }
        let said = said.join(" · ");
        match self
            .entries
            .iter()
            .find(|e| e.choice == RouteChoice::Pinned)
        {
            None => said,
            // Pinned and in use, the route already reads; opened, its menu says "Only this".
            Some(pinned) if pinned.in_use => said,
            Some(pinned) => format!("{said} · pinned to {}", pinned.name),
        }
    }

    /// What a route's choice says beside it.
    pub fn choice_label(choice: RouteChoice) -> &'static str {
        match choice {
            RouteChoice::Auto => "Automatic",
            RouteChoice::Pinned => "Only this",
            RouteChoice::Disabled => "Don’t use",
        }
    }
}

/// `addresses` with the one at `index` moved `by` places, kept in bounds.
pub fn moving(addresses: &[String], index: usize, by: isize) -> Vec<String> {
    let mut addresses = addresses.to_vec();
    let to = (index as isize + by).clamp(0, addresses.len() as isize - 1) as usize;
    addresses.swap(index, to);
    addresses
}

/// A way in from outside home: a row on the Remote access page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Way {
    /// The hub's public address: a port forward, a TCP proxy or a tunnel of the owner's.
    PublicAddress,
    Tailscale,
    /// A VPN app on this device that reaches home by itself.
    VpnApp,
    /// The owner's own WireGuard server, its configs imported into herder.
    OwnVpn,
    /// herder's WireGuard endpoint on the hub.
    HubWireGuard,
    /// The tunnel and the relay the hub runs in the owner's Cloudflare account.
    Cloudflare,
    /// A browser sign-in to a login in front of the hub's tunnel.
    FrontDoor,
}

impl Way {
    pub const ALL: [Self; 7] = [
        Self::PublicAddress,
        Self::Tailscale,
        Self::VpnApp,
        Self::OwnVpn,
        Self::HubWireGuard,
        Self::Cloudflare,
        Self::FrontDoor,
    ];

    /// Its row's widget name, and the key of its last error.
    pub fn key(self) -> &'static str {
        match self {
            Self::PublicAddress => "public-address",
            Self::Tailscale => "tailscale",
            Self::VpnApp => "vpn-app",
            Self::OwnVpn => "own-vpn",
            Self::HubWireGuard => "hub-wireguard",
            Self::Cloudflare => "cloudflare",
            Self::FrontDoor => "front-door",
        }
    }

    /// Its one name, everywhere it is named.
    pub fn name(self) -> &'static str {
        match self {
            Self::PublicAddress => "Public address",
            Self::Tailscale => "Tailscale",
            Self::VpnApp => "VPN app",
            Self::OwnVpn => "Your WireGuard",
            Self::HubWireGuard => "herder’s VPN",
            Self::Cloudflare => "Cloudflare",
            Self::FrontDoor => "Browser sign-in",
        }
    }

    pub fn state(self, reach: &Reach) -> State {
        let options = &reach.options;
        match self {
            Self::PublicAddress => reach.hub.state(),
            Self::Tailscale => reach.tailscale_state,
            Self::VpnApp => reach.router_state,
            Self::OwnVpn => options.own_vpn_state(),
            Self::HubWireGuard => options.hub_wireguard_state(),
            Self::Cloudflare => options.cloudflare_state(),
            Self::FrontDoor => reach.front_door_state(),
        }
    }

    /// The state its row's mark shows. Hub WireGuard that is on and used here reads as on, a
    /// green dot like the other ways in; the dashed ring stays for a check still running.
    pub fn mark(self, reach: &Reach) -> State {
        let state = self.state(reach);
        if self == Self::HubWireGuard && state == State::Unseen && reach.options.pending().is_none()
        {
            return State::Working;
        }
        state
    }

    /// Whether it is set up anywhere: its state says so, or the hub runs its WireGuard and
    /// only this device has yet to use it.
    pub fn set_up(self, reach: &Reach) -> bool {
        self.state(reach) != State::NotSetUp
            || (self == Self::HubWireGuard && reach.options.hub_wireguard.is_some())
    }

    /// Whether the hub runs it, so it needs one.
    pub fn needs_hub(self) -> bool {
        matches!(
            self,
            Self::PublicAddress | Self::HubWireGuard | Self::Cloudflare | Self::FrontDoor
        )
    }

    /// How it stands, in a few words: "Working", "Not set up", "On 2 machines".
    pub fn value(self, reach: &Reach) -> String {
        let options = &reach.options;
        if self.needs_hub() && reach.hub.name.is_none() {
            return "Needs a hub".to_owned();
        }
        if matches!(self, Self::HubWireGuard | Self::Cloudflare)
            && let Some(pending) = options.pending()
        {
            return pending.to_owned();
        }
        let state = self.state(reach);
        match self {
            Self::PublicAddress => match reach.hub.host() {
                None => "Not set up".to_owned(),
                Some(host) if state == State::WontWork => format!("{host} · doesn’t reach it"),
                Some(host) => host,
            },
            Self::Tailscale => {
                let count = reach.tailscale.len();
                if count == 0 {
                    return "Not set up".to_owned();
                }
                let on = if count == 1 {
                    "1 machine".to_owned()
                } else {
                    format!("{count} machines")
                };
                match reach.tailscale.iter().filter(|m| m.answering).count() {
                    0 => on,
                    answering => format!("{on} · {answering} answering"),
                }
            }
            Self::VpnApp if state != State::Working => "None seen".to_owned(),
            Self::VpnApp => reach.router_last_seen.map_or("Working".to_owned(), |at| {
                format!("Worked {}", reach.ago(at))
            }),
            Self::OwnVpn => {
                let count = options.imported().len();
                if count == 0 {
                    return "Not set up".to_owned();
                }
                let configs = if count == 1 {
                    "1 config".to_owned()
                } else {
                    format!("{count} configs")
                };
                let now = if state == State::Working {
                    "up now"
                } else {
                    "idle"
                };
                format!("{configs} · {now}")
            }
            Self::HubWireGuard => match (&options.hub_wireguard, state, options.enrolled) {
                (None, _, _) => "Off".to_owned(),
                (_, State::Working, _) => "Working".to_owned(),
                (_, _, true) => "On".to_owned(),
                (_, _, false) => "On · not joined yet".to_owned(),
            },
            Self::Cloudflare if options.tunnel.is_none() && options.relay.is_none() => {
                "Not set up".to_owned()
            }
            Self::Cloudflare => match state {
                State::Working => "Working",
                State::WontWork if options.tunnel_state() == State::Working => "Relay failed",
                State::WontWork if options.relay_state() == State::Working => "Tunnel failed",
                State::WontWork => "Failed",
                _ => "Setting up…",
            }
            .to_owned(),
            Self::FrontDoor if reach.hub.signed_in => "Signed in".to_owned(),
            Self::FrontDoor if reach.hub.sign_in.is_some() => "Sign-in needed".to_owned(),
            Self::FrontDoor => "Not set up".to_owned(),
        }
    }

    /// What it is, in a sentence, said while it is not set up.
    pub fn about(self) -> &'static str {
        match self {
            Self::PublicAddress => {
                "A port forward, a TCP proxy or a tunnel of yours to the hub, its address saved on \
                 the hub’s page."
            }
            Self::Tailscale => {
                "Machines and this device on one tailnet reach each other over it, with nothing to \
                 set up here."
            }
            Self::VpnApp => {
                "A VPN app on this device that reaches home is used by itself, with nothing to set \
                 up here."
            }
            Self::OwnVpn => {
                "herder reaches home through your WireGuard server, such as a UniFi gateway, beside \
                 any other VPN."
            }
            Self::HubWireGuard => {
                "The hub answers WireGuard on one UDP port your router forwards; only devices you \
                 paired get an answer."
            }
            Self::Cloudflare => {
                "With a Cloudflare API token, the hub runs a tunnel on a hostname of yours, or a \
                 relay for no public IP and no domain."
            }
            Self::FrontDoor => {
                "A login such as Cloudflare Access in front of the hub’s tunnel, signed in to here \
                 with a browser."
            }
        }
    }

    /// The ways in as the page lists them: the one that won't work first, as it needs you,
    /// then those working, set up, and not set up, each in the order of [`Way::ALL`].
    pub fn sorted(reach: &Reach) -> Vec<Self> {
        let rank = |way: &Self| match way.state(reach) {
            State::WontWork => 0,
            State::Working => 1,
            State::Unseen => 2,
            State::Idle => 3,
            State::NotSetUp => 4,
        };
        let mut ways = Self::ALL.to_vec();
        ways.sort_by_key(rank);
        ways
    }
}

#[cfg(test)]
mod tests {
    use herder_client_core::FrontDoor;
    use serde_json::json;

    use super::*;
    use crate::lists::tests::machine;

    fn now() -> Timestamp {
        "2026-12-01T12:00:00Z".parse().expect("a time")
    }

    fn hub_fleet() -> Vec<Machine> {
        let mut hub = machine("hub", "herder-hub-0", Vec::new());
        hub.hosts = vec![
            serde_json::from_value(json!({ "host_id": "work", "host_name": "work-mbp", "online": true, "last_seen": "2026-11-01T00:00:00Z", "relay": true }))
                .expect("a host"),
        ];
        hub.addresses = vec![
            "192.168.1.4:7448".to_owned(),
            "wss://hub.example.com".to_owned(),
        ];
        hub.address = Some("wss://hub.example.com".to_owned());
        hub.address_headers.insert(
            "wss://hub.example.com".to_owned(),
            vec![
                "cf-access-client-secret".to_owned(),
                "cf-access-client-id".to_owned(),
            ],
        );
        let mut work = machine("work", "work-mbp", Vec::new());
        work.addresses = vec!["work.tail1.ts.net:7447".to_owned(), "hub://hub".to_owned()];
        work.address = Some("hub://hub".to_owned());
        work.pinned_address = Some("hub://hub".to_owned());
        work.quality.last_rtt_ms = Some(12);
        let mut can = machine("can", "trash-can-01", Vec::new());
        can.addresses = vec!["can.tail1.ts.net:7447".to_owned()];
        can.address = Some("can.tail1.ts.net:7447".to_owned());
        can.quality.last_rtt_ms = Some(38);
        vec![hub, work, can]
    }

    #[test]
    fn a_hub_connected_through_its_public_address_reaches_from_anywhere() {
        let fleet = hub_fleet();
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(
            reach.summary(),
            "Works from anywhere through the hub’s public address and Tailscale"
        );
        assert_eq!(reach.detail(), "");
        assert_eq!(reach.overall(), State::Working);
        assert_eq!(reach.checked(), "Connected through it now");
        assert_eq!(
            headers_summary(&reach.hub.front_door).as_deref(),
            Some("Sends cf-access-client-id, cf-access-client-secret")
        );
        assert_eq!(reach.hub.relays, ["work-mbp"]);
        assert_eq!(Way::Tailscale.value(&reach), "2 machines · 1 answering");
        assert_eq!(Way::PublicAddress.value(&reach), "hub.example.com");
        assert!(
            reach
                .sightings
                .contains(&"hub:wss://hub.example.com".to_owned())
        );
        let routes: Vec<MachineRoutes> = fleet
            .iter()
            .map(|m| MachineRoutes::new(m, &fleet))
            .collect();
        assert_eq!(routes[1].line(), "Through herder-hub-0 · 12 ms");
        assert_eq!(routes[2].line(), "Tailscale · 38 ms");
    }

    #[test]
    fn a_public_name_resolving_only_home_wont_work() {
        let mut fleet = hub_fleet();
        fleet[0].address = Some("192.168.1.4:7448".to_owned());
        let resolved =
            HashMap::from([("hub.example.com".to_owned(), vec!["192.168.1.4".to_owned()])]);
        let reach = Reach::new(
            &fleet,
            None,
            &resolved,
            &[],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(reach.hub.state(), State::WontWork);
        // Tailscale still carries the fleet; the address's row says it doesn't reach, first.
        assert_eq!(reach.overall(), State::Working);
        assert_eq!(
            Way::PublicAddress.value(&reach),
            "hub.example.com · doesn’t reach it"
        );
        assert_eq!(Way::sorted(&reach)[0], Way::PublicAddress);
        let alone = Reach::new(
            &fleet[..1],
            None,
            &resolved,
            &[],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(alone.overall(), State::WontWork);
        assert_eq!(alone.headline(), "Works only at home");
        assert_eq!(
            alone.summary(),
            "Works only at home. The hub’s public address hub.example.com doesn’t reach it from outside."
        );
        assert_eq!(
            reach.checked(),
            "Resolves only to your local network (192.168.1.4)"
        );
        // Seen before, it worked then.
        let mut seen = Sightings::default();
        seen.record(
            &["hub:wss://hub.example.com".to_owned()],
            "2026-12-01T10:00:00Z".parse().expect("a time"),
        );
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[],
            &seen,
            Options::default(),
            now(),
        );
        assert_eq!(reach.hub.state(), State::Working);
        assert_eq!(reach.checked(), "Worked from outside 2h ago");
    }

    #[test]
    fn a_router_vpn_shows_when_a_home_address_answers_through_a_tunnel() {
        let mut home = machine("box", "box", Vec::new());
        home.address = Some("172.20.40.200:7447".to_owned());
        let wifi = Interface {
            name: "wlan0".to_owned(),
            address: ipv4::parse("10.0.0.5").expect("an ip"),
            netmask: ipv4::parse("255.255.255.0").expect("a mask"),
        };
        let tunnel = Interface {
            name: "wg0".to_owned(),
            address: ipv4::parse("10.8.0.2").expect("an ip"),
            netmask: u32::MAX,
        };
        let fleet = [home];
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[wifi, tunnel],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(reach.router_state, State::Working);
        assert_eq!(Way::VpnApp.value(&reach), "Working");
        assert_eq!(
            reach.summary(),
            "Works from anywhere through a VPN app on this device"
        );
    }

    #[test]
    fn an_imported_config_says_why_it_is_idle() {
        let mut work = machine("work", "work-mbp", Vec::new());
        work.addresses = vec![
            "work.tail1.ts.net:7447".to_owned(),
            "wg://home/192.168.1.5:7447".to_owned(),
        ];
        work.address = Some("work.tail1.ts.net:7447".to_owned());
        let options = Options {
            tunnels: vec![Tunnel {
                id: "home".to_owned(),
                name: "Home router".to_owned(),
                endpoint: "home.example.net:51821".to_owned(),
                allowed_ips: vec!["0.0.0.0/0".to_owned()],
                up: false,
                hub: None,
            }],
            ..Options::default()
        };
        let fleet = [work];
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            options,
            now(),
        );
        let tunnel = &reach.options.tunnels[0];
        assert_eq!(reach.options.own_vpn_state(), State::Idle);
        assert_eq!(Way::OwnVpn.value(&reach), "1 config · idle");

        assert_eq!(
            reach.status(tunnel),
            "Not used: work-mbp is connected through Tailscale"
        );
        assert_eq!(
            reach.tryable(tunnel).map(|u| u.address),
            Some("wg://home/192.168.1.5:7447".to_owned())
        );
        // Up, its line says where it goes: the mark and the way's value say it works.
        let mut up = reach.clone();
        up.options.tunnels[0].up = true;
        assert_eq!(up.status(&up.options.tunnels[0]), "home.example.net:51821");
    }

    #[test]
    fn a_front_door_asks_for_a_sign_in_until_signed_in() {
        let mut fleet = hub_fleet();
        fleet[0].front_doors = vec![FrontDoor {
            address: "wss://hub.example.com".to_owned(),
            expires_at: None,
            sign_in: true,
        }];
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(reach.hub.sign_in.as_deref(), Some("Sign in…"));
        assert_eq!(reach.front_door_state(), State::Unseen);
        assert_eq!(Way::FrontDoor.value(&reach), "Sign-in needed");
    }

    #[test]
    fn nothing_set_up_says_so_in_a_word_and_lists_the_ways_in_as_they_come() {
        let mut home = machine("box", "box", Vec::new());
        home.address = Some("192.168.1.5:7447".to_owned());
        let fleet = [home];
        let reach = Reach::new(
            &fleet,
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            Options::default(),
            now(),
        );
        assert_eq!(reach.overall(), State::NotSetUp);
        assert_eq!(reach.summary(), "Works only at home");
        assert_eq!(reach.detail(), "");
        assert_eq!(Way::sorted(&reach), Way::ALL);
        assert!(!Way::ALL.iter().any(|way| way.set_up(&reach)));
        assert_eq!(Way::Tailscale.value(&reach), "Not set up");
        assert_eq!(Way::VpnApp.value(&reach), "None seen");
        assert_eq!(Way::HubWireGuard.value(&reach), "Needs a hub");
    }

    /// The hub at home only, owned, its machine at home, and what the hub said: nothing set
    /// up for outside unless `offer` says otherwise.
    fn home_only(offer: serde_json::Value, tailscale: bool) -> Reach {
        let mut hub = machine("hub", "herder-hub-0", Vec::new());
        hub.hosts = vec![
            serde_json::from_value(json!({ "host_id": "work", "host_name": "work-mbp", "online": true, "last_seen": "2026-11-01T00:00:00Z" }))
                .expect("a host"),
        ];
        hub.addresses = vec!["172.20.40.200:7448".to_owned()];
        hub.address = Some("172.20.40.200:7448".to_owned());
        let mut work = machine("work", "work-mbp", Vec::new());
        work.addresses = vec!["hub://hub".to_owned()];
        if tailscale {
            work.addresses.push("100.101.4.2:7447".to_owned());
        }
        let mut options = Options {
            hub: Some(HostId::new("hub")),
            owner: true,
            ..Options::default()
        };
        options.read(&serde_json::from_value(offer).expect("remote access"));
        Reach::new(
            &[hub, work],
            Some(&HostId::new("hub")),
            &HashMap::new(),
            &[],
            &Sightings::default(),
            options,
            now(),
        )
    }

    #[test]
    fn an_owner_whose_machines_work_only_at_home_is_told_in_a_sentence() {
        let home = home_only(json!({}), true);
        assert!(home.only_at_home());
        assert_eq!(home.headline(), "Works only at home");
        assert_eq!(
            home.detail(),
            "Your machines have Tailscale addresses: with Tailscale on this device, they work \
             from anywhere"
        );
        let problem = crate::needs_you::only_at_home(&home).expect("a problem");
        assert_eq!(problem.title, "Your machines work only at home");
        assert_eq!(problem.action, "File or text…");
        assert_eq!(
            problem.fix,
            crate::needs_you::Fix::ImportRouterVpn {
                hub: HostId::new("hub")
            }
        );
        // Once this device has the router's VPN, the card goes, and it is what carries them.
        let mut router = home.clone();
        router.options.tunnels.push(Tunnel {
            id: "home-udm".to_owned(),
            name: "Home".to_owned(),
            endpoint: "home.example.net:51820".to_owned(),
            allowed_ips: vec!["172.20.40.0/24".to_owned()],
            up: true,
            hub: None,
        });
        assert!(!router.only_at_home() && crate::needs_you::only_at_home(&router).is_none());
        assert_eq!(
            router.headline(),
            "Works from anywhere through your router’s VPN"
        );
        // A member is not asked, nor an owner once herder's VPN is on.
        let mut member = home.clone();
        member.options.owner = false;
        assert!(!member.only_at_home());
        let on = home_only(
            json!({ "wireguard": { "endpoint": "home.example.net:51900", "enrolled": true } }),
            false,
        );
        assert!(!on.only_at_home() && crate::needs_you::only_at_home(&on).is_none());
        assert_eq!(
            on.headline(),
            "Set to work from anywhere through herder’s VPN"
        );
        assert_eq!(
            on.summary(),
            format!("{}. {SHOWS_ONCE_USED}.", on.headline())
        );
        let mut here = on.clone();
        here.options.enrolled = false;
        assert_eq!(here.detail(), "This device joins it on its next connection");
    }

    #[test]
    fn the_home_address_is_checked_as_typed() {
        assert_eq!(HomeAddress::new(" ", DEFAULT_PORT), HomeAddress::Empty);
        assert_eq!(
            HomeAddress::new(" home.example.net ", 51900),
            HomeAddress::Reachable("home.example.net:51900".to_owned())
        );
        assert_eq!(
            HomeAddress::new("203.0.113.7:1234", 51900),
            HomeAddress::Reachable("203.0.113.7:51900".to_owned())
        );
        let shared = HomeAddress::new("100.72.1.9", 51900);
        assert_eq!(shared, HomeAddress::SharedByProvider);
        assert!(
            shared
                .problem()
                .is_some_and(|(_, why)| why.contains("Cloudflare"))
        );
        assert_eq!(
            HomeAddress::new("192.168.1.1", 51900),
            HomeAddress::InsideHome
        );
        let mut hub = machine("hub", "herder-hub-0", Vec::new());
        hub.addresses = vec![
            "hub.tail1.ts.net:7448".to_owned(),
            "172.20.40.200:7448".to_owned(),
        ];
        let lan = HomeAddress::lan(&hub);
        assert_eq!(lan.as_deref(), Some("172.20.40.200"));
        assert_eq!(
            forward(51900, lan.as_deref(), "herder-hub-0"),
            "On your router, forward UDP port 51900 to 172.20.40.200, herder-hub-0’s home \
             address. A hub in Kubernetes takes it on its Service."
        );
    }

    #[test]
    fn what_the_hub_runs_says_whether_it_was_asked() {
        let mut options = Options {
            hub: Some(HostId::new("herder-hub-0")),
            ..Options::default()
        };
        assert_eq!(options.pending(), Some("Checking…"));
        options.offline = true;
        assert_eq!(options.pending(), Some("Hub offline"));
        options.problem = Some("owners only".to_owned());
        assert_eq!(options.pending(), Some("Couldn’t check"));
        let reach = Reach::new(
            &hub_fleet(),
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            options.clone(),
            now(),
        );
        assert_eq!(Way::Cloudflare.value(&reach), "Couldn’t check");
        options.answered = true;
        options.problem = None;
        assert_eq!(options.pending(), None);
        let reach = Reach::new(
            &hub_fleet(),
            None,
            &HashMap::new(),
            &[],
            &Sightings::default(),
            options,
            now(),
        );
        assert_eq!(Way::HubWireGuard.value(&reach), "Off");
        assert!(!Way::HubWireGuard.set_up(&reach));
        // On at the hub and unused here, it is set up: the page offers its switch, not an
        // import.
        let mut on = reach.clone();
        on.options.hub_wireguard = Some("home.example.net:51820".to_owned());
        assert_eq!(Way::HubWireGuard.state(&on), State::NotSetUp);
        assert!(Way::HubWireGuard.set_up(&on));
        // On and used here, its mark is the green dot of a way that works, though no tunnel
        // has been seen up yet; the dashed ring is left for the hub's answer still coming.
        on.options.enrolled = true;
        assert_eq!(Way::HubWireGuard.state(&on), State::Unseen);
        assert_eq!(Way::HubWireGuard.mark(&on), State::Working);
        on.options.answered = false;
        assert_eq!(Way::HubWireGuard.mark(&on), State::Unseen);
        assert_eq!(Way::Cloudflare.value(&reach), "Not set up");
        // The tunnel up and the relay failed: the value names the one that failed, and the
        // relay's reason reads as a sentence.
        let mut half = reach.clone();
        half.options.tunnel = Some(Status {
            url: "wss://hub.example.com".to_owned(),
            state: State::Working,
            error: None,
        });
        half.options.relay = Some(Status {
            url: String::new(),
            state: State::WontWork,
            error: Some("the token lacks Workers Scripts edit".to_owned()),
        });
        assert_eq!(Way::Cloudflare.value(&half), "Relay failed");
        assert_eq!(
            half.options.relay.as_ref().map(Status::said).as_deref(),
            Some("Failed: The token lacks Workers Scripts edit")
        );
    }

    #[test]
    fn headers_are_name_value_lines() {
        let headers =
            parse_headers("CF-Access-Client-Id: abc\n\n  X-Two :  b:c ").expect("headers");
        assert_eq!(
            headers.get("CF-Access-Client-Id").map(String::as_str),
            Some("abc")
        );
        assert_eq!(headers.get("X-Two").map(String::as_str), Some("b:c"));
        assert_eq!(
            parse_headers("nope"),
            Err("“nope” is not Name: value".to_owned())
        );
        assert_eq!(
            parse_headers(": x"),
            Err("“: x” names no header".to_owned())
        );
        assert_eq!(moving(&["a".to_owned(), "b".to_owned()], 0, -1), ["a", "b"]);
        assert_eq!(moving(&["a".to_owned(), "b".to_owned()], 0, 1), ["b", "a"]);
    }
}
