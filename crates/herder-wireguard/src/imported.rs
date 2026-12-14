//! WireGuard configs imported from the user's own WireGuard server, such as a router's
//! (`docs/remote-access.md`, "Own VPN"), as kept in `<config_dir>/wireguard.json`: the
//! clients import and read them, and the daemon on the same machine reaches its hub through
//! them.

use std::io;
use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{KEEPALIVE, Key, TunnelConfig};

/// The file the configs are kept in, in the config dir.
pub const FILE: &str = "wireguard.json";

/// An imported config, as saved: secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
    /// What names the tunnel in a machine's `wg://<id>/<address>` addresses.
    pub id: String,
    /// The name it was imported under.
    pub name: String,
    /// This device's private key, base64; secret.
    pub private_key: String,
    /// This device's addresses inside the tunnel, as CIDR.
    pub addresses: Vec<String>,
    /// The server's public key, base64.
    pub peer_public_key: String,
    /// Secret, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preshared_key: Option<String>,
    /// The server's `host:port`.
    pub endpoint: String,
    /// What the server routes through the tunnel, as CIDR.
    pub allowed_ips: Vec<String>,
    /// Seconds between keepalives, as the config sets them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_keepalive: Option<u16>,
}

impl Imported {
    /// Whether the server routes `ip` through the tunnel.
    pub fn covers(&self, ip: IpAddr) -> bool {
        self.allowed_ips.iter().any(|cidr| covers(cidr, ip))
    }

    /// What a [`crate::Tunnel`] opens with: the config's keepalive, or [`KEEPALIVE`] when it
    /// sets none.
    pub fn tunnel_config(&self) -> Result<TunnelConfig, String> {
        let key = |text: &str| text.parse::<Key>();
        let addresses = self
            .addresses
            .iter()
            .map(|cidr| parse_cidr(cidr).ok_or_else(|| format!("{cidr} is not CIDR")))
            .collect::<Result<_, _>>()?;
        Ok(TunnelConfig {
            private_key: key(&self.private_key)?,
            peer_public_key: key(&self.peer_public_key)?,
            preshared_key: self.preshared_key.as_deref().map(key).transpose()?,
            endpoint: self.endpoint.clone(),
            addresses,
            persistent_keepalive: self
                .persistent_keepalive
                .filter(|seconds| *seconds > 0)
                .unwrap_or(KEEPALIVE),
        })
    }
}

/// What [`FILE`] holds.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Saved {
    /// The configs, in the order they were imported.
    pub tunnels: Vec<Imported>,
}

/// The configs imported in `dir`; none when the file does not exist yet.
pub fn load(dir: &Path) -> Result<Vec<Imported>, String> {
    let path = dir.join(FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Saved>(&bytes)
            .map(|saved| saved.tunnels)
            .map_err(|err| format!("{} is not valid: {err}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(format!("reading {}: {err}", path.display())),
    }
}

/// `cidr`, as saved: `ip/prefix`.
pub fn parse_cidr(cidr: &str) -> Option<(IpAddr, u8)> {
    let (ip, prefix) = cidr.split_once('/')?;
    Some((ip.parse().ok()?, prefix.parse().ok()?))
}

/// Whether `ip` is inside `cidr`, as saved.
pub fn covers(cidr: &str, ip: IpAddr) -> bool {
    let Some((net, prefix)) = parse_cidr(cidr) else {
        return false;
    };
    let (net, ip, bits) = match (net, ip) {
        (IpAddr::V4(net), IpAddr::V4(ip)) => (
            u128::from(u32::from(net)) << 96,
            u128::from(u32::from(ip)) << 96,
            32,
        ),
        (IpAddr::V6(net), IpAddr::V6(ip)) => (u128::from(net), u128::from(ip), 128),
        _ => return false,
    };
    let prefix = u32::from(prefix.min(bits));
    let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
    net & mask == ip & mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidrs_cover_their_addresses() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert!(covers("192.168.1.0/24", ip("192.168.1.5")));
        assert!(!covers("192.168.1.0/24", ip("192.168.2.5")));
        assert!(covers("0.0.0.0/0", ip("10.0.0.1")));
        assert!(!covers("0.0.0.0/0", ip("fd00::1")));
        assert!(covers("::/0", ip("fd00::1")));
        assert!(covers("10.0.0.7/32", ip("10.0.0.7")));
        assert!(!covers("10.0.0.7/32", ip("10.0.0.8")));
        assert!(covers("fd00::/8", ip("fd12::1")));
    }
}
