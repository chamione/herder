//! A new machine joins every device of yours (`docs/remote-access.md`).
//!
//! Two halves, both on this device:
//!
//! - **Claiming**: a claim made from this device ([`SignIn::ClaimOwnership`]) carries the
//!   claimer's other devices, as the person's hub lists them ([`claim_devices`]), so the new
//!   machine trusts each by the key it holds for the hub; and once the machine says hello, it
//!   is linked to that hub ([`Hub::link`]), so it backs up there and the hub relays to it.
//! - **Joining**: every hub this device is connected to lists its hosts with their certificate
//!   fingerprint and addresses ([`FleetHost::fingerprint`]). A host this device does not have
//!   is tried with this device's key for that hub ([`discover`]): one that trusts the key, as
//!   a claim above or `trust_device` made it, says hello and is saved; one that does not is
//!   tried again after [`RETRY`], or at a wake. A machine this device has whose key it no
//!   longer takes (signed out there, then trusted again) is tried the same way, and keeps the
//!   hub's key once it answers. A machine forgotten here ([`crate::Client::forget`]) is never
//!   added back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use herder_protocol::{
    ClientHello, CommandBody, CommandResult, DeviceCard, FleetHost, HostId, MAX_DEVICE_CARDS,
    PROTOCOL_VERSION, PersonId, PersonPasskey, Role, SignIn,
};
use tracing::{debug, info, warn};

use crate::auth::DeviceKey;
use crate::relay::Via;
use crate::rt::time::Instant;
use crate::supervisor::{self, Opened, Supervisor};
use crate::{Client, ConnectionState, Error, Inner, RouteKind, address, profile, unsaved};

/// How long a host that did not take this device's key waits before it is tried again; a
/// wake tries every host again at once.
const RETRY: Duration = Duration::from_secs(300);

/// Time the hub gets to list the claimer's devices.
const LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest host name a hub takes as the name of a host's user.
const MAX_HOST_NAME: usize = 64;

/// The hub a claim is made under: one this device is connected to as an owner, of the
/// claimer's person.
pub(crate) struct Hub {
    host_id: HostId,
    fingerprint: String,
    /// Where a host reaches it: its addresses but this device's own routes to it.
    addresses: Vec<String>,
    /// This device's key's fingerprint on it, which is no other device of the claimer's.
    key: String,
}

/// The person `sign_in` claims a machine as, when it is a claim by a person who has a
/// passkey already, as only such a person can have a hub.
pub(crate) fn claimer(sign_in: &SignIn) -> Option<PersonId> {
    match sign_in {
        SignIn::ClaimOwnership { person, .. } => match &person.passkey {
            PersonPasskey::Existing { person_id, .. } => Some(person_id.clone()),
            PersonPasskey::Register { .. } => None,
        },
        _ => None,
    }
}

/// The first hub this device is connected to as an owner of `person`'s.
pub(crate) fn own_hub(client: &Client, person: &PersonId) -> Option<Hub> {
    let machines = client.lock().clone();
    machines.iter().find_map(|machine| {
        let view = machine.view();
        let hub = view.hub.is_some() || !view.hosts.is_empty();
        let mine = view.role == Some(Role::Owner) && view.person_id.as_ref() == Some(person);
        if !hub || !mine || view.connection != ConnectionState::Connected {
            return None;
        }
        let key = DeviceKey::from_pem(&machine.saved.device_key).ok()?;
        let reached = |address: &String| {
            matches!(
                address::kind(address),
                RouteKind::HomeNetwork
                    | RouteKind::Direct
                    | RouteKind::SystemVpn
                    | RouteKind::Tunnel
            )
        };
        Some(Hub {
            host_id: view.host_id,
            fingerprint: view.fingerprint,
            addresses: view.addresses.into_iter().filter(reached).collect(),
            key: key.fingerprint().to_ascii_lowercase(),
        })
    })
}

/// `person`'s devices as `hub` lists them, but this one and the hosts, for a claim to trust;
/// none when the hub does not answer within [`LIST_TIMEOUT`], as the claim's passkey
/// assertion is signed already and expires.
pub(crate) async fn claim_devices(
    client: &Client,
    hub: &Hub,
    person: &PersonId,
) -> Vec<DeviceCard> {
    let listing = client.send(hub.host_id.clone(), CommandBody::ListPeople);
    let people = match crate::rt::time::timeout(LIST_TIMEOUT, listing).await {
        Ok(Ok(CommandResult::People { people })) => people,
        Ok(Ok(other)) => {
            warn!(hub = %hub.host_id, "the hub answered list_people with {other:?}");
            return Vec::new();
        }
        Ok(Err(err)) => {
            warn!(hub = %hub.host_id, "cannot list your devices on the hub: {err}");
            return Vec::new();
        }
        Err(_) => {
            warn!(hub = %hub.host_id, "the hub did not list your devices in {LIST_TIMEOUT:?}");
            return Vec::new();
        }
    };
    people
        .into_iter()
        .filter(|info| &info.person_id == person)
        .flat_map(|info| info.devices)
        .filter(|device| {
            !device.host_only
                && !device.fingerprint.is_empty()
                && !device.fingerprint.eq_ignore_ascii_case(&hub.key)
        })
        .map(|device| DeviceCard {
            fingerprint: device.fingerprint.to_ascii_lowercase(),
            client: device.client,
        })
        .take(MAX_DEVICE_CARDS)
        .collect()
}

impl Hub {
    /// A code from the hub that pairs the host named `host_name` with it, for [`Hub::link`].
    pub(crate) async fn pairing_code(
        &self,
        client: &Client,
        host_name: &str,
    ) -> Result<String, Error> {
        let host_name: String = host_name.trim().chars().take(MAX_HOST_NAME).collect();
        let body = CommandBody::PairHubHost { host_name };
        match client.send(self.host_id.clone(), body).await? {
            CommandResult::HostPairing { code, .. } => Ok(code),
            other => Err(Error::Local {
                message: format!("the hub answered pair_hub_host with {other:?}"),
            }),
        }
    }

    /// What links a host to the hub with `code`, backing it up there and fetching secrets
    /// from it, as the apps link a machine.
    pub(crate) fn link(&self, code: String) -> CommandBody {
        CommandBody::LinkHub {
            addresses: self.addresses.clone(),
            fingerprint: self.fingerprint.clone(),
            pairing_code: code,
            backup: true,
            secrets: true,
        }
    }

    /// The hub's host id, for logs.
    pub(crate) fn host_id(&self) -> &HostId {
        &self.host_id
    }
}

/// When each host was last tried with a hub's key ([`discover`]).
#[derive(Default)]
pub(crate) struct Tried(Mutex<HashMap<HostId, Instant>>);

impl Tried {
    /// Tries every host again at the next round.
    pub(crate) fn clear(&self) {
        self.lock().clear();
    }

    /// Whether `host` is due to be tried now; if so, it is not again for [`RETRY`].
    fn take(&self, host: &HostId, now: Instant) -> bool {
        let mut tried = self.lock();
        let due = tried
            .get(host)
            .is_none_or(|at| now.duration_since(*at) >= RETRY);
        if due {
            tried.insert(host.clone(), now);
        }
        due
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<HostId, Instant>> {
        // Every update is one insert or a clear, so a poisoned map is consistent.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A host a hub lists that this device may be trusted on: the hub, this device's key for it,
/// and the host.
struct Candidate {
    hub: HostId,
    key: String,
    host: FleetHost,
}

/// Tries each host a connected hub lists, with this device's key for that hub, that this
/// device does not have, or has under a key it no longer takes; once a host answers, it is
/// saved, or keeps the hub's key.
pub(crate) fn discover(inner: &Arc<Inner>, machines: &[Arc<Supervisor>]) {
    if inner.demo {
        return;
    }
    let mut candidates = Vec::new();
    for hub in machines {
        let Some(hosts) = hub.listed_hosts() else {
            continue;
        };
        for host in hosts {
            if host.fingerprint.is_none() || host.host_id == hub.saved.host_id {
                continue;
            }
            let held = machines.iter().find(|m| m.saved.host_id == host.host_id);
            let wanted = match held {
                None => true,
                Some(held) => held.refused() && held.saved.device_key != hub.saved.device_key,
            };
            if wanted {
                candidates.push(Candidate {
                    hub: hub.saved.host_id.clone(),
                    key: hub.saved.device_key.clone(),
                    host,
                });
            }
        }
    }
    let now = Instant::now();
    candidates.retain(|candidate| inner.tried.take(&candidate.host.host_id, now));
    if candidates.is_empty() {
        return;
    }
    let forgotten = profile::forgotten(&inner.config_dir);
    for candidate in candidates {
        if !forgotten.contains(&candidate.host.host_id) {
            crate::rt::spawn(join(Arc::downgrade(inner), candidate));
        }
    }
}

/// Connects to `candidate`'s host with the hub's key, through its addresses and the hub;
/// saves it, or gives the saved one the hub's key, once it says hello.
async fn join(inner: Weak<Inner>, candidate: Candidate) {
    let Candidate { hub, key, host } = candidate;
    let Some(fingerprint) = host.fingerprint.clone() else {
        return;
    };
    let mut hosts: Vec<String> = host
        .addresses
        .iter()
        .filter(|address| address::normalize(address).is_ok())
        .cloned()
        .collect();
    hosts.push(address::through_hub(&hub));
    let Ok((mut saved, _)) = unsaved(&hosts, &fingerprint) else {
        return;
    };
    let Ok(device) = DeviceKey::from_pem(&key) else {
        return;
    };
    saved.device_key = key;
    let (hello, via) = {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: inner.client.clone(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        };
        let via = Via::signing_in(
            Some(host.host_id.clone()),
            Arc::downgrade(&inner.machines),
            Arc::clone(&inner.tunnels),
            None,
        );
        (hello, via)
    };
    let opened = supervisor::open(&saved.addresses, &saved.fingerprint, &device, hello, &via).await;
    let hello = match opened {
        Ok((_, Opened::Hello(hello), _)) => hello,
        Ok(_) => return debug!(host = %host.host_id, "the host asked this device to sign in"),
        Err(err) => {
            return debug!(host = %host.host_id, "the host does not take this device: {err}");
        }
    };
    if hello.host_id != host.host_id {
        return warn!(host = %host.host_id, other = %hello.host_id, "the hub listed another host");
    }
    saved.host_id = hello.host_id;
    saved.name = hello.host_name;
    let Some(inner) = inner.upgrade() else {
        return;
    };
    let name = saved.name.clone();
    match (Client { inner }).join(saved) {
        Ok(()) => info!(host = %host.host_id, %name, "a machine of yours joined this device"),
        Err(err) => warn!(host = %host.host_id, "cannot save a machine of yours: {err}"),
    }
}
