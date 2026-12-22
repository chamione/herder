//! Who may connect, and as whom: people with owner or member roles, their devices, and the
//! one-time codes that pair a host with a hub.
//!
//! A device is a key pair the client generates once (`herder_client_core::DeviceKey`). It
//! presents a self-signed certificate for that key as its TLS client certificate, and TLS 1.3
//! makes it sign the handshake transcript, which includes the daemon's fresh random: every
//! connection proves the client holds the key. The daemon knows a device by the SHA-256 fingerprint of that
//! certificate.
//!
//! A host pairs with a hub by sending the code `herder pair --host` minted there as the
//! `pairing_code` of its hello. A code names the host, works once and expires after
//! [`PAIRING_TTL`]; codes live in memory only, so a restart voids them.
//!
//! A device is a client or a host ([`DeviceRole`]). A client connects as a client and reads
//! everything, and may replicate to a hub too. A host may only replicate: every client
//! connection it opens is refused, so its key, if stolen, reads nothing, and no host reads
//! another's sessions.
//!
//! A person ([`Person`]) is one identity across every daemon that knows them, named by their
//! passkeys ([`passkeys`]). A device the daemon does not know signs in as a person with a fresh
//! assertion, claims a daemon with no owner with the code `herder install` printed (the window
//! closes after [`CLAIM_ATTEMPTS`] wrong codes), accepts an invite, or waits for an app of the person to approve its login. A person's devices are
//! listed under them, and every connection from one acts as the person: its user id is the
//! person's id. The per-daemon users of an install from before people stay, readable, until
//! its owner claims them; nothing creates new ones.
//!
//! A claim ([`Auth::claim`]) moves an owner's user to a person, keeping a record of the ids they
//! had, so history attributed to those ids reads as the person's.
//!
//! Users, people and devices persist in `<data_dir>/auth.json`, written atomically on every
//! change.

#[cfg(any(test, feature = "test-authenticator"))]
pub mod authenticator;
pub mod browser;
pub mod claim;
pub mod control;
pub mod passkeys;

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use herder_protocol::{
    CODE_ALPHABET, CommandBody, ConnectionScope, DeviceCard, DeviceId, ErrorCode, ErrorInfo,
    MAX_DEVICE_CARDS, NewPerson, PasskeyAssertion, PasskeyChallenge, PasskeyCreation, PersonCard,
    PersonId, PersonInfo, PersonPasskey, RefusedPasskey, Role, SignIn, SignInRefusal, Timestamp,
    UserDevice, UserId, UserInfo,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use webauthn_rs::prelude::AuthenticationResult;

pub use passkeys::Binding;
use passkeys::{Key, Passkeys, Reason, Refused};

use crate::data_dir::write_private;
use crate::ws::Identity;

/// How long a pairing code stays valid.
pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);

/// Characters in a code: 50 bits, against at most ten minutes of online guessing.
const CODE_LEN: usize = 10;

/// How long an invite stays valid: long enough to reach a teammate.
pub const INVITE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Characters in an invite: 100 bits, as it lives a day.
const INVITE_LEN: usize = 20;

/// Characters in a claim or login code. A person compares it by eye, and it only names a
/// window a passkey must still sign into.
const SHORT_CODE_LEN: usize = 6;

/// Characters of a login's seed: 110 bits.
const LOGIN_SEED_LEN: usize = 22;

/// Wrong codes a claim window takes before it closes. A claim code has 30 bits, and the right
/// one makes whoever sends it an owner; a daemon reachable from the internet must not let a
/// stranger guess for ten minutes. The owner runs `herder claim` again for a new code.
const CLAIM_ATTEMPTS: u32 = 5;

const FILE: &str = "auth.json";

/// Version of `auth.json`: 1 gave devices roles ([`Auth::migrate_device_roles`]).
const VERSION: u32 = 1;

/// What a paired device may connect as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// A client, reading everything its user may; it may replicate to a hub as a host too.
    #[default]
    Client,
    /// A host replicating its own sessions to the hub, and nothing else.
    Host,
}

impl DeviceRole {
    /// Whether a device with this role may open a connection as `peer`.
    fn allows(self, peer: DeviceRole) -> bool {
        self == DeviceRole::Client || peer == DeviceRole::Host
    }
}

/// A named user of this daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    /// The user.
    pub user_id: UserId,
    /// Name given to `herder pair --user`, unique on this daemon.
    pub name: String,
    /// What the user may do.
    pub role: Role,
    /// When the user's first device paired.
    pub created_at: Timestamp,
    /// A machine paired as a user before hosts were their own, made a host by a claim: it is
    /// listed with the hub's hosts, not its users.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host: bool,
}

/// A paired client device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// The device.
    pub device_id: DeviceId,
    /// The user it acts as.
    pub user_id: UserId,
    /// The client it paired with, from its hello, e.g. `herder-tui/0.1.0`.
    pub client: String,
    /// SHA-256 of its certificate's DER encoding, as lowercase hex.
    pub fingerprint: String,
    /// When it paired.
    pub paired_at: Timestamp,
    /// What it may connect as; devices paired before roles are clients until migrated.
    #[serde(default)]
    pub role: DeviceRole,
    /// When it last connected; devices that have not since this was kept have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
    /// Its key for the hub's WireGuard endpoint, when it enrolled one
    /// (`docs/remote-access.md`): it goes with the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireguard: Option<WireGuardPeer>,
    /// Where the hub pushes its notifications, when it registered for them
    /// (`register_push`): it goes with the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<herder_protocol::PushRegistration>,
}

/// A device's key for the hub's WireGuard endpoint, and its address inside the tunnel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGuardPeer {
    /// The device's WireGuard public key, base64.
    pub public_key: String,
    /// Its address inside the tunnel, in [`WIREGUARD_NETWORK`].
    pub address: std::net::Ipv4Addr,
}

/// The network inside the hub's WireGuard tunnel: the hub is its first address, each enrolled
/// device gets one of the rest.
pub const WIREGUARD_NETWORK: (std::net::Ipv4Addr, u8) =
    (std::net::Ipv4Addr::new(10, 247, 0, 0), 16);

/// A freshly minted pairing code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    /// The code, as shown to people: two groups of five characters.
    pub code: String,
    /// User the device will act as; created when the device pairs, if new.
    pub user: String,
    /// The user's role.
    pub role: Role,
    /// What the device will connect as.
    pub device_role: DeviceRole,
    /// When the code stops working.
    pub expires_at: Timestamp,
}

/// A person on this daemon, known by their passkeys.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    /// The person, across every daemon that knows them.
    pub person_id: PersonId,
    /// How others see them.
    pub name: String,
    /// What they may do here.
    pub role: Role,
    /// Their passkeys' public keys and signature counters.
    pub passkeys: Vec<Key>,
    /// When they joined this daemon.
    pub created_at: Timestamp,
}

impl Person {
    /// The user id their connections act as: their own id.
    pub fn user_id(&self) -> UserId {
        UserId::new(self.person_id.as_str())
    }
}

/// A sign-in this daemon refused, with why when the passkey is the reason.
#[derive(Debug)]
pub struct SignInRefused {
    /// The error to answer with.
    pub error: ErrorInfo,
    /// Why the passkey was refused, for the device to say.
    pub refusal: Option<SignInRefusal>,
}

impl From<ErrorInfo> for SignInRefused {
    fn from(error: ErrorInfo) -> Self {
        Self {
            error,
            refusal: None,
        }
    }
}

/// A person a passkey proved, not yet on this daemon: [`Auth::verify_new_person`].
pub struct ProvenPerson {
    /// Who they are.
    pub person_id: PersonId,
    /// The name they gave.
    pub name: String,
    /// The passkey they hold.
    pub passkey: Key,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Users {
    /// [`VERSION`] once migrated; files from before versions have none.
    #[serde(default)]
    version: u32,
    users: Vec<User>,
    /// Devices of users and people alike; a person's are under their [`Person::user_id`].
    devices: Vec<Device>,
    #[serde(default)]
    people: Vec<Person>,
    /// User ids claims moved to people, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moved: Vec<claim::Moved>,
}

impl Users {
    fn user(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|user| user.name == name)
    }

    fn person(&self, person_id: &PersonId) -> Option<&Person> {
        self.people
            .iter()
            .find(|person| &person.person_id == person_id)
    }

    fn person_mut(&mut self, person_id: &PersonId) -> Option<&mut Person> {
        self.people
            .iter_mut()
            .find(|person| &person.person_id == person_id)
    }

    /// The person whose passkey `credential_id` is, if anyone's here.
    fn passkey_owner(&self, credential_id: &str) -> Option<&PersonId> {
        self.people
            .iter()
            .find(|person| {
                person
                    .passkeys
                    .iter()
                    .any(|key| key.credential_id == credential_id)
            })
            .map(|person| &person.person_id)
    }

    /// The user `user_id` is now: the person a claim moved it to, or itself.
    fn resolve<'a>(&'a self, user_id: &'a UserId) -> &'a UserId {
        self.moved
            .iter()
            .find(|moved| &moved.user_id == user_id)
            .map_or(user_id, |moved| &moved.person)
    }

    /// The role of `user_id`, a user's or a person's, and the person it is; an id a claim
    /// moved is its person's.
    fn member(&self, user_id: &UserId) -> Option<(Role, Option<PersonId>)> {
        let user_id = self.resolve(user_id);
        if let Some(user) = self.users.iter().find(|user| &user.user_id == user_id) {
            return Some((user.role, None));
        }
        self.people
            .iter()
            .find(|person| person.person_id.as_str() == user_id.as_str())
            .map(|person| (person.role, Some(person.person_id.clone())))
    }

    /// The name of `user_id`, a user's or a person's; an id a claim moved is its person's.
    fn name(&self, user_id: &UserId) -> Option<&str> {
        let user_id = self.resolve(user_id);
        self.users
            .iter()
            .find(|user| &user.user_id == user_id)
            .map(|user| user.name.as_str())
            .or_else(|| {
                self.people
                    .iter()
                    .find(|person| person.person_id.as_str() == user_id.as_str())
                    .map(|person| person.name.as_str())
            })
    }

    /// What a device refused for `reason` is told, from who is on this daemon.
    fn refusal(&self, reason: Reason) -> SignInRefusal {
        match reason {
            Reason::UnknownPerson => {
                let users = self
                    .users
                    .iter()
                    .filter(|user| user.role == Role::Owner)
                    .map(|user| (user.created_at, user.name.clone()));
                let people = self
                    .people
                    .iter()
                    .filter(|person| person.role == Role::Owner)
                    .map(|person| (person.created_at, person.name.clone()));
                let mut owners: Vec<_> = users.chain(people).collect();
                owners.sort_by_key(|(created_at, _)| *created_at);
                SignInRefusal::UnknownPerson {
                    owners: owners.into_iter().map(|(_, name)| name).collect(),
                }
            }
            Reason::OtherPasskey(person_id) => SignInRefusal::OtherPasskey {
                passkeys: self
                    .person(&person_id)
                    .map(|person| {
                        person
                            .passkeys
                            .iter()
                            .map(|key| RefusedPasskey {
                                label: person.name.clone(),
                                aaguid: key.aaguid.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            Reason::UserNotVerified => SignInRefusal::UserNotVerified,
        }
    }

    fn has_owner(&self) -> bool {
        self.users.iter().any(|user| user.role == Role::Owner)
            || self.people.iter().any(|person| person.role == Role::Owner)
    }

    /// The passkeys of `person_id`; none for a person not on this daemon.
    fn keys(&self, person_id: &PersonId) -> Vec<Key> {
        self.person(person_id)
            .map(|person| person.passkeys.clone())
            .unwrap_or_default()
    }

    fn device(&self, fingerprint: &str) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.fingerprint == fingerprint)
    }

    /// The devices acting as `user_id`.
    fn devices_of(&self, user_id: &UserId) -> Vec<DeviceId> {
        self.devices
            .iter()
            .filter(|device| &device.user_id == user_id)
            .map(|device| device.device_id.clone())
            .collect()
    }
}

/// A window that ends at `expires`, opened by a code.
struct Window {
    code: String,
    expires: Instant,
    /// Opened by `herder claim` on the machine: it takes an owner though the daemon has one.
    recovery: bool,
    /// Wrong codes sent so far; the window closes at [`CLAIM_ATTEMPTS`].
    wrong: u32,
}

impl Window {
    /// Whether the window still takes an owner, on a daemon that has one or not.
    fn takes_owner(&self, now: Instant, has_owner: bool) -> bool {
        self.expires > now && (self.recovery || !has_owner)
    }
}

/// A device waiting for an app of a person to approve its login.
struct PendingLogin {
    fingerprint: String,
    client: String,
    expires: Instant,
    approved: oneshot::Sender<()>,
}

/// A login request, answering `start_login`.
pub struct LoginRequest {
    /// Resolves once an app approves it; the device is then paired.
    pub approved: oneshot::Receiver<()>,
}

struct Pending {
    user: String,
    role: Role,
    device_role: DeviceRole,
    expires: Instant,
}

struct State {
    users: Users,
    /// Unexpired codes by their normalized form.
    codes: HashMap<String, Pending>,
    /// Cancels the open connections of each device, with what each was opened as, so revoking
    /// one disconnects it.
    connections: HashMap<DeviceId, Vec<(DeviceRole, CancellationToken)>>,
    /// The window in which a daemon with no owner takes its first, from `herder install`.
    claim: Option<Window>,
    /// Unexpired invites by their normalized token, with the role each gives.
    invites: HashMap<String, (Role, Instant)>,
    /// Devices waiting for a login approval, by their normalized code.
    logins: HashMap<String, PendingLogin>,
}

/// The daemon's users, people, devices and pending codes.
pub struct Auth {
    dir: PathBuf,
    state: Mutex<State>,
    passkeys: Passkeys,
}

impl Auth {
    /// Loads the users and devices from `<dir>/auth.json`; a missing file means none yet.
    pub fn open(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let users = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not a valid users file", path.display()))?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Users {
                version: VERSION,
                ..Users::default()
            },
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self {
            dir: dir.to_owned(),
            state: Mutex::new(State {
                users,
                codes: HashMap::new(),
                connections: HashMap::new(),
                claim: None,
                invites: HashMap::new(),
                logins: HashMap::new(),
            }),
            passkeys: Passkeys::new()?,
        })
    }

    /// Mints a one-time code that pairs the hub host named `host` as a host-only device,
    /// valid for `ttl`. The device acts as the user `host`, a member when new.
    pub fn mint_host(&self, host: &str, ttl: Duration) -> Result<Pairing> {
        let host = user_name(host)?;
        let mut state = self.lock();
        let role = state
            .users
            .user(host)
            .map_or(Role::Member, |user| user.role);
        Self::insert_code(&mut state, host, role, DeviceRole::Host, ttl)
    }

    /// Seeds the per-daemon user `name` with the client device of `fingerprint`, as the users
    /// file of an install from before people has them: what tests of unclaimed installs and
    /// their claim start from. Nothing else creates a client user.
    #[cfg(any(test, feature = "test-authenticator"))]
    pub fn legacy_user(&self, name: &str, role: Role, fingerprint: &str) -> Identity {
        let mut state = self.lock();
        let pairing = Self::insert_code(&mut state, name, role, DeviceRole::Client, PAIRING_TTL)
            .expect("a test user's code");
        self.pair(
            &mut state,
            fingerprint,
            &pairing.code,
            "test",
            DeviceRole::Client,
        )
        .expect("a test user's device pairs")
    }

    fn insert_code(
        state: &mut State,
        user: &str,
        role: Role,
        device_role: DeviceRole,
        ttl: Duration,
    ) -> Result<Pairing> {
        let code = new_code()?;
        let now = Instant::now();
        state.codes.retain(|_, pending| pending.expires > now);
        state.codes.insert(
            normalize(&code),
            Pending {
                user: user.to_owned(),
                role,
                device_role,
                expires: now + ttl,
            },
        );
        let expires_at = Timestamp::now()
            .checked_add(ttl)
            .context("the pairing code would expire too far in the future")?;
        Ok(Pairing {
            code,
            user: user.to_owned(),
            role,
            device_role,
            expires_at,
        })
    }

    /// Decides who a connection from the device with certificate `fingerprint`, opened as
    /// `peer`, acts as.
    ///
    /// A paired device is its user. An unpaired one pairs with `code`, which is used up; without
    /// a valid code it is refused. A host device is refused as a client. `connection` is
    /// cancelled if the device is revoked.
    pub fn authenticate(
        &self,
        fingerprint: &str,
        code: Option<&str>,
        client: &str,
        peer: DeviceRole,
        connection: &CancellationToken,
    ) -> Result<Identity, ErrorInfo> {
        let mut state = self.lock();
        let identity = match identity(&state.users, fingerprint) {
            Some((identity, role)) if role.allows(peer) => {
                self.seen(&mut state, &identity.device_id, client);
                identity
            }
            Some((identity, _)) => {
                let host = state
                    .users
                    .users
                    .iter()
                    .find(|user| user.user_id == identity.user_id)
                    .map_or("this host", |user| user.name.as_str());
                return Err(host_only(host));
            }
            None => {
                let Some(code) = code else {
                    return Err(forbidden(
                        "this device is not signed in to this daemon; sign in from the herder \
                         app, or with `herder login` in a terminal",
                    ));
                };
                self.pair(&mut state, fingerprint, code, client, peer)?
            }
        };
        connected(&mut state, &identity.device_id, peer, connection);
        Ok(identity)
    }

    /// Who the device with certificate `fingerprint`, paired here as a client, acts as, as
    /// [`Auth::authenticate`] decides it, without pairing it or noting it as seen: for a
    /// stream the daemon opens for a client, which is no client connection of its own.
    /// `connection` is cancelled if the device is revoked.
    pub fn paired(
        &self,
        fingerprint: &str,
        connection: &CancellationToken,
    ) -> Result<Identity, ErrorInfo> {
        let mut state = self.lock();
        match identity(&state.users, fingerprint) {
            Some((identity, role)) if role.allows(DeviceRole::Client) => {
                connected(
                    &mut state,
                    &identity.device_id,
                    DeviceRole::Client,
                    connection,
                );
                Ok(identity)
            }
            _ => Err(forbidden("this device is not signed in to this daemon")),
        }
    }

    fn pair(
        &self,
        state: &mut State,
        fingerprint: &str,
        code: &str,
        client: &str,
        peer: DeviceRole,
    ) -> Result<Identity, ErrorInfo> {
        let key = normalize(code);
        let refused = || forbidden("the pairing code is invalid, expired or already used");
        let pending = state.codes.get(&key).ok_or_else(refused)?;
        if pending.expires <= Instant::now() {
            state.codes.remove(&key);
            return Err(refused());
        }
        // The code stays, for the host's config.
        if !pending.device_role.allows(peer) {
            return Err(forbidden(
                "this code pairs a host, which may only back its sessions up to the hub; \
                 sign in to the hub from the herder app instead",
            ));
        }
        let now = Timestamp::now();
        let mut users = state.users.clone();
        let user = match users.user(&pending.user) {
            Some(user) if user.role != pending.role => {
                let message = format!("{} is already {}", user.name, describe(user.role));
                return Err(forbidden(&message));
            }
            Some(user) => user.clone(),
            None => {
                let user = User {
                    user_id: UserId::new(ulid::Ulid::generate().to_string()),
                    name: pending.user.clone(),
                    role: pending.role,
                    created_at: now,
                    host: false,
                };
                users.users.push(user.clone());
                user
            }
        };
        let device = Device {
            device_id: DeviceId::new(ulid::Ulid::generate().to_string()),
            user_id: user.user_id.clone(),
            client: client.to_owned(),
            fingerprint: fingerprint.to_owned(),
            paired_at: now,
            role: pending.device_role,
            last_seen: Some(now),
            wireguard: None,
            push: None,
        };
        users.devices.push(device.clone());
        self.save(&users).map_err(|err| {
            tracing::error!("cannot save a paired device: {err:#}");
            ErrorInfo {
                code: ErrorCode::Internal,
                message: "cannot save the paired device".to_owned(),
            }
        })?;
        state.users = users;
        state.codes.remove(&key);
        info!(
            user = %user.name,
            device_id = %device.device_id,
            role = ?device.role,
            "device paired"
        );
        Ok(Identity {
            user_id: user.user_id,
            device_id: device.device_id,
            fingerprint: device.fingerprint,
            role: user.role,
            person_id: None,
        })
    }

    /// Notes that `device_id` connected now. Failing to save only loses that note.
    /// Notes that `device_id` connected now, as `client`: the client a device connects with
    /// names it as it is now (its version, and the name an app gives its device), not only as
    /// it paired.
    fn seen(&self, state: &mut State, device_id: &DeviceId, client: &str) {
        let mut users = state.users.clone();
        let Some(device) = users
            .devices
            .iter_mut()
            .find(|device| &device.device_id == device_id)
        else {
            return;
        };
        device.last_seen = Some(Timestamp::now());
        client.clone_into(&mut device.client);
        match self.save(&users) {
            Ok(()) => state.users = users,
            Err(err) => warn!(%device_id, "cannot note when a device connected: {err:#}"),
        }
    }

    /// The daemon's first owner, which the local control socket acts as: only the system user
    /// running the daemon reaches it. `None` until an owner pairs.
    pub fn owner(&self) -> Option<UserId> {
        let state = self.lock();
        let users = state
            .users
            .users
            .iter()
            .filter(|user| user.role == Role::Owner)
            .map(|user| (user.created_at, user.user_id.clone()));
        let people = state
            .users
            .people
            .iter()
            .filter(|person| person.role == Role::Owner)
            .map(|person| (person.created_at, person.user_id()));
        users
            .chain(people)
            .min_by_key(|(created_at, _)| *created_at)
            .map(|(_, user_id)| user_id)
    }

    /// The role of `user_id`, a user or a person; `None` once no such user or person is here.
    pub fn role(&self, user_id: &UserId) -> Option<Role> {
        self.lock().users.member(user_id).map(|(role, _)| role)
    }

    /// The name of `user_id`, a user or a person; `None` once no such user or person is here.
    pub fn name(&self, user_id: &UserId) -> Option<String> {
        self.lock().users.name(user_id).map(str::to_owned)
    }

    /// The person `user_id` is, or a claim moved it to; `None` for a per-daemon user.
    pub fn person_of(&self, user_id: &UserId) -> Option<PersonId> {
        self.lock()
            .users
            .member(user_id)
            .and_then(|(_, person)| person)
    }

    /// The user `user_id` is now: the person a claim moved it to, or itself.
    pub fn resolve(&self, user_id: &UserId) -> UserId {
        self.lock().users.resolve(user_id).clone()
    }

    /// Every paired device with its user, oldest first.
    pub fn devices(&self) -> Vec<(Device, User)> {
        let state = self.lock();
        state
            .users
            .devices
            .iter()
            .filter_map(|device| {
                let user = state
                    .users
                    .users
                    .iter()
                    .find(|user| user.user_id == device.user_id)?;
                Some((device.clone(), user.clone()))
            })
            .collect()
    }

    /// Every user but hosts, oldest first, each with their devices, oldest first: what
    /// `herder pair --list` shows.
    pub fn users(&self) -> Vec<UserInfo> {
        let mut state = self.lock();
        state
            .connections
            .retain(|_, open| open.iter().any(|(_, token)| !token.is_cancelled()));
        let mut users: Vec<&User> = state.users.users.iter().filter(|u| !u.host).collect();
        users.sort_by_key(|user| user.created_at);
        users
            .into_iter()
            .map(|user| UserInfo {
                user_id: user.user_id.clone(),
                name: user.name.clone(),
                role: user.role,
                devices: devices_of(&state, &user.user_id),
            })
            .collect()
    }

    /// Makes the devices in `hosts`, which replicated to this hub as hosts, host-only, once:
    /// devices paired before roles could connect as hosts and clients alike, and one that
    /// replicated is taken to be a host's. Returns the devices demoted.
    ///
    /// Run on the hub before it accepts connections. Later runs change nothing, so a client
    /// paired since that also replicates stays a client.
    pub fn migrate_device_roles(&self, hosts: &[DeviceId]) -> Result<Vec<DeviceId>> {
        let mut state = self.lock();
        if state.users.version >= VERSION {
            return Ok(Vec::new());
        }
        let mut users = state.users.clone();
        let mut demoted = Vec::new();
        for device in &mut users.devices {
            if hosts.contains(&device.device_id) && device.role != DeviceRole::Host {
                device.role = DeviceRole::Host;
                demoted.push(device.device_id.clone());
            }
        }
        users.version = VERSION;
        self.save(&users)?;
        state.users = users;
        for device_id in &demoted {
            info!(%device_id, "device made host-only: it replicated as a host");
        }
        Ok(demoted)
    }

    /// What the paired device `device_id` may connect as; `None` if it is not paired.
    pub fn device_role(&self, device_id: &DeviceId) -> Option<DeviceRole> {
        self.lock()
            .users
            .devices
            .iter()
            .find(|device| &device.device_id == device_id)
            .map(|device| device.role)
    }

    /// Unpairs a device and closes its open connections; `false` if it was not paired.
    pub fn revoke(&self, device_id: &DeviceId) -> Result<bool> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        let before = users.devices.len();
        users
            .devices
            .retain(|device| &device.device_id != device_id);
        if users.devices.len() == before {
            return Ok(false);
        }
        self.save(&users)?;
        state.users = users;
        for (_, token) in state.connections.remove(device_id).unwrap_or_default() {
            token.cancel();
        }
        info!(%device_id, "device revoked");
        Ok(true)
    }

    /// Enrolls `public_key` as device `device_id`'s key for the hub's WireGuard endpoint,
    /// replacing one it enrolled before and taking it from any other device that had it: its
    /// address inside the tunnel, which it keeps across re-enrollments. A client device enrolls
    /// with `enroll_wireguard`, a host's device on its replication hello; either reaches only
    /// the hub's herder port through it, and authenticates there with its device key as on the
    /// hub's address.
    pub fn enroll_wireguard(
        &self,
        device_id: &DeviceId,
        public_key: &str,
    ) -> Result<std::net::Ipv4Addr, ErrorInfo> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        let device = users
            .devices
            .iter()
            .find(|device| &device.device_id == device_id)
            .ok_or_else(|| forbidden("this device is not paired with the hub"))?;
        let kept = device.wireguard.as_ref().map(|peer| peer.address);
        let taken: Vec<std::net::Ipv4Addr> = users
            .devices
            .iter()
            .filter(|other| &other.device_id != device_id)
            .filter_map(|other| other.wireguard.as_ref().map(|peer| peer.address))
            .collect();
        let address = match kept {
            Some(address) => address,
            None => {
                let base = u32::from(WIREGUARD_NETWORK.0);
                let size = 1u32 << (32 - WIREGUARD_NETWORK.1);
                // .0 is the network, .1 the hub, the last the broadcast address.
                (2..size - 1)
                    .map(|n| std::net::Ipv4Addr::from(base + n))
                    .find(|address| !taken.contains(address))
                    .ok_or_else(|| ErrorInfo {
                        code: ErrorCode::Conflict,
                        message: "every address in the hub's WireGuard network is taken".into(),
                    })?
            }
        };
        for device in &mut users.devices {
            if &device.device_id == device_id {
                device.wireguard = Some(WireGuardPeer {
                    public_key: public_key.to_owned(),
                    address,
                });
            } else if device
                .wireguard
                .as_ref()
                .is_some_and(|peer| peer.public_key == public_key)
            {
                device.wireguard = None;
            }
        }
        self.save(&users).map_err(|err| ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("{err:#}"),
        })?;
        state.users = users;
        Ok(address)
    }

    /// Drops the WireGuard key `device_id` enrolled, if any.
    pub fn unenroll_wireguard(&self, device_id: &DeviceId) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        let Some(device) = users
            .devices
            .iter_mut()
            .find(|device| &device.device_id == device_id && device.wireguard.is_some())
        else {
            return Ok(());
        };
        device.wireguard = None;
        self.save(&users).map_err(|err| ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("{err:#}"),
        })?;
        state.users = users;
        Ok(())
    }

    /// Keeps `registration` as where the hub pushes device `device_id`'s notifications, or
    /// drops what it registered with `None`, and takes the token from any other device that
    /// registered it.
    pub fn set_push(
        &self,
        device_id: &DeviceId,
        registration: Option<herder_protocol::PushRegistration>,
    ) -> Result<(), ErrorInfo> {
        if let Some(registration) = &registration {
            let hex = !registration.token.is_empty()
                && registration.token.len() <= 400
                && registration.token.bytes().all(|b| b.is_ascii_hexdigit());
            if !hex {
                return Err(ErrorInfo {
                    code: ErrorCode::BadRequest,
                    message: "a push token is APNs' device token as hex".into(),
                });
            }
            let topic = &registration.topic;
            if topic.is_empty() || topic.len() > 200 || topic.contains(char::is_whitespace) {
                return Err(ErrorInfo {
                    code: ErrorCode::BadRequest,
                    message: "a push topic is the app's bundle id".into(),
                });
            }
        }
        let registration = registration.map(|mut registration| {
            registration.token.make_ascii_lowercase();
            registration
        });
        let mut state = self.lock();
        let mut users = state.users.clone();
        if !users
            .devices
            .iter()
            .any(|device| &device.device_id == device_id)
        {
            return Err(forbidden("this device is not paired with the hub"));
        }
        for device in &mut users.devices {
            if &device.device_id == device_id {
                device.push.clone_from(&registration);
            } else if let (Some(theirs), Some(ours)) = (&device.push, &registration)
                && theirs.token == ours.token
            {
                device.push = None;
            }
        }
        if users.devices == state.users.devices {
            return Ok(());
        }
        self.save(&users).map_err(|err| ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("{err:#}"),
        })?;
        state.users = users;
        Ok(())
    }

    /// Every client device's push registration, with the device.
    pub fn push_registrations(&self) -> Vec<(DeviceId, herder_protocol::PushRegistration)> {
        let state = self.lock();
        state
            .users
            .devices
            .iter()
            .filter(|device| device.role == DeviceRole::Client)
            .filter_map(|device| Some((device.device_id.clone(), device.push.clone()?)))
            .collect()
    }

    /// Drops device `device_id`'s push registration if it still has `token`: APNs said the
    /// token is no longer valid.
    pub fn drop_push_token(&self, device_id: &DeviceId, token: &str) -> Result<()> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        let Some(device) = users.devices.iter_mut().find(|device| {
            &device.device_id == device_id
                && device.push.as_ref().is_some_and(|push| push.token == token)
        }) else {
            return Ok(());
        };
        device.push = None;
        self.save(&users)?;
        state.users = users;
        Ok(())
    }

    /// The WireGuard key `device_id` enrolled, if any.
    pub fn wireguard_of(&self, device_id: &DeviceId) -> Option<WireGuardPeer> {
        let state = self.lock();
        let device = state
            .users
            .devices
            .iter()
            .find(|d| &d.device_id == device_id)?;
        device.wireguard.clone()
    }

    /// The WireGuard key each paired device enrolled, with its address.
    pub fn wireguard_peers(&self) -> Vec<WireGuardPeer> {
        let state = self.lock();
        state
            .users
            .devices
            .iter()
            .filter_map(|device| device.wireguard.clone())
            .collect()
    }

    /// Whether the device with certificate `fingerprint` is paired.
    pub fn is_paired(&self, fingerprint: &str) -> bool {
        self.lock().users.device(fingerprint).is_some()
    }

    /// Opens the window in which this daemon takes its first owner, for [`PAIRING_TTL`], with
    /// a fresh code; what `herder install` shows. Refused once the daemon has an owner.
    pub fn open_claim(&self) -> Result<(String, Timestamp)> {
        self.open_window(false)
    }

    /// Opens the window in which this daemon takes a new owner though it has owners, for
    /// [`PAIRING_TTL`], with a fresh code: what `herder claim` shows in a shell on the machine,
    /// for someone who lost every device. Only the system user running the daemon reaches the
    /// control socket that opens it, the same trust as `herder pair`.
    pub fn open_recovery(&self) -> Result<(String, Timestamp)> {
        self.open_window(true)
    }

    fn open_window(&self, recovery: bool) -> Result<(String, Timestamp)> {
        let mut state = self.lock();
        if !recovery && state.users.has_owner() {
            bail!("this daemon has an owner already");
        }
        let code = random_code(SHORT_CODE_LEN, 3)?;
        state.claim = Some(Window {
            code: normalize(&code),
            expires: Instant::now() + PAIRING_TTL,
            recovery,
            wrong: 0,
        });
        let expires_at = Timestamp::now()
            .checked_add(PAIRING_TTL)
            .context("the claim would expire too far in the future")?;
        info!(recovery, "claim window opened");
        Ok((code, expires_at))
    }

    /// A fresh challenge for a passkey to sign, bound to `binding`'s connection: for a
    /// sign-in, or for a command that needs a fresh assertion.
    pub fn challenge(&self, binding: Binding<'_>) -> Result<PasskeyChallenge, ErrorInfo> {
        self.passkeys.challenge(binding)
    }

    /// A fresh challenge to create a passkey for a new person from.
    pub fn creation(&self) -> Result<PasskeyCreation, ErrorInfo> {
        self.passkeys.creation()
    }

    /// A fresh challenge to create another passkey of `person_id` from.
    pub fn creation_of(&self, person_id: &PersonId) -> Result<PasskeyCreation, ErrorInfo> {
        self.passkeys.creation_of(person_id)
    }

    /// What a device signing in on `binding`'s connection signs, and what a new passkey is
    /// created from while the daemon takes a claim or an invite.
    pub fn sign_in_challenge(
        &self,
        binding: Binding<'_>,
    ) -> Result<(PasskeyChallenge, Option<PasskeyCreation>), ErrorInfo> {
        let creating = {
            let mut state = self.lock();
            let now = Instant::now();
            state.invites.retain(|_, (_, expires)| *expires > now);
            let claiming = state
                .claim
                .as_ref()
                .is_some_and(|claim| claim.takes_owner(now, state.users.has_owner()));
            claiming || !state.invites.is_empty()
        };
        let creation = match creating {
            true => Some(self.passkeys.creation()?),
            false => None,
        };
        Ok((self.passkeys.challenge(binding)?, creation))
    }

    /// Verifies the passkey `person` holds, by its registration or by an assertion over a
    /// fresh challenge bound to `binding`'s connection, without adding them to this daemon.
    pub fn verify_new_person(
        &self,
        person: &NewPerson,
        binding: Binding<'_>,
    ) -> Result<ProvenPerson, ErrorInfo> {
        Ok(self.prove(person, binding, false)?)
    }

    /// [`Auth::verify_new_person`] for a claim, whose assertion may sign a batch of daemons'
    /// challenges, this daemon's among them: one Face ID claims every machine.
    pub fn verify_claimer(
        &self,
        person: &NewPerson,
        binding: Binding<'_>,
    ) -> Result<ProvenPerson, ErrorInfo> {
        Ok(self.prove(person, binding, true)?)
    }

    fn prove(
        &self,
        person: &NewPerson,
        binding: Binding<'_>,
        batch: bool,
    ) -> Result<ProvenPerson, Refused> {
        let name = user_name(&person.name)
            .map_err(|err| bad_request(&err.to_string()))?
            .to_owned();
        let (person_id, passkey) = match &person.passkey {
            PersonPasskey::Register { registration } => self.passkeys.register(registration)?,
            PersonPasskey::Existing {
                person_id,
                key,
                assertion,
            } => {
                let mut passkey = Key::from_wire(key)?;
                let keys = |id: &PersonId| {
                    if id == person_id {
                        vec![passkey.clone()]
                    } else {
                        Vec::new()
                    }
                };
                let asserted = match batch {
                    true => self.passkeys.verify_batch(assertion, binding, keys)?,
                    false => self.passkeys.verify(assertion, binding, keys)?,
                };
                passkey.note(&asserted.result);
                (asserted.person_id, passkey)
            }
        };
        Ok(ProvenPerson {
            person_id,
            name,
            passkey,
        })
    }

    /// Verifies that `assertion`, over a fresh challenge bound to `binding`'s connection, is by
    /// a passkey of `person_id`.
    pub fn verify_assertion(
        &self,
        person_id: &PersonId,
        assertion: &PasskeyAssertion,
        binding: Binding<'_>,
    ) -> Result<(), ErrorInfo> {
        self.verify_person(person_id, assertion, binding, false)
    }

    /// [`Auth::verify_assertion`] for an assertion that may sign a batch of bound challenges,
    /// one of this daemon's among them: what lets one Face ID trust every device of yours on
    /// every machine of yours (`trust_device`). Each use takes one of this daemon's challenges
    /// in the batch, so a batch with `n` of them is good for `n` uses here.
    pub fn verify_batch_assertion(
        &self,
        person_id: &PersonId,
        assertion: &PasskeyAssertion,
        binding: Binding<'_>,
    ) -> Result<(), ErrorInfo> {
        self.verify_person(person_id, assertion, binding, true)
    }

    fn verify_person(
        &self,
        person_id: &PersonId,
        assertion: &PasskeyAssertion,
        binding: Binding<'_>,
        batch: bool,
    ) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let keys = |id: &PersonId| {
            if id == person_id {
                state.users.keys(id)
            } else {
                Vec::new()
            }
        };
        let asserted = match batch {
            true => self.passkeys.verify_batch(assertion, binding, keys)?,
            false => self.passkeys.verify(assertion, binding, keys)?,
        };
        self.note_use(&mut state, &asserted.person_id, &asserted.result);
        Ok(())
    }

    /// Signs in the device of `binding`'s connection as a person, by `method`, and lists it
    /// under them. `connection` is cancelled if the device or person is revoked.
    pub fn sign_in(
        &self,
        binding: Binding<'_>,
        client: &str,
        method: SignIn,
        connection: &CancellationToken,
    ) -> Result<Identity, SignInRefused> {
        let fingerprint = binding.device;
        let mut state = self.lock();
        if state.users.device(fingerprint).is_some() {
            return Err(bad_request("this device is paired already").into());
        }
        let mut users = state.users.clone();
        let now = Instant::now();
        // A new person is not on this daemon, nor known by another passkey, by definition;
        // only their verification can be at fault.
        let unverified = |refused: Refused| match refused.reason {
            Some(Reason::UserNotVerified) => SignInRefused {
                error: refused.error,
                refusal: Some(SignInRefusal::UserNotVerified),
            },
            _ => refused.error.into(),
        };
        let person_id = match method {
            SignIn::Passkey { assertion } => {
                // It may sign a batch of machines' bound challenges, this one's among them: a
                // new device signs in to every machine behind its hub with one Face ID.
                let asserted = self
                    .passkeys
                    .verify_batch(&assertion, binding, |id| users.keys(id))
                    .map_err(|refused| SignInRefused {
                        refusal: refused.reason.map(|reason| users.refusal(reason)),
                        error: refused.error,
                    })?;
                note(&mut users, &asserted.person_id, &asserted.result);
                asserted.person_id
            }
            SignIn::ClaimOwnership {
                code,
                person,
                devices,
            } => {
                let has_owner = users.has_owner();
                let open = match state.claim.as_mut() {
                    Some(claim) if claim.takes_owner(now, has_owner) => {
                        let right = claim.code == normalize(&code);
                        if !right {
                            claim.wrong += 1;
                            if claim.wrong >= CLAIM_ATTEMPTS {
                                state.claim = None;
                                warn!(
                                    "claim window closed after {CLAIM_ATTEMPTS} wrong codes; \
                                     run `herder claim` for a new one"
                                );
                            }
                        }
                        right
                    }
                    _ => false,
                };
                if !open {
                    return Err(forbidden(
                        "the code is wrong or expired, or this daemon has an owner already; \
                         run `herder claim` on it for a new code",
                    )
                    .into());
                }
                let trusted = trusted_cards(&devices, fingerprint)?;
                let proven = self.prove(&person, binding, false).map_err(unverified)?;
                let person_id = proven.person_id.clone();
                add_person(&mut users, proven, Role::Owner);
                // The claimer's other devices, which their passkey approves with the claim.
                if let Some(person) = users.person(&person_id).cloned() {
                    for (card_fingerprint, client) in trusted {
                        if users.device(&card_fingerprint).is_none() {
                            let device =
                                trusted_device(&person.user_id(), &card_fingerprint, &client);
                            users.devices.push(device);
                        }
                    }
                }
                person_id
            }
            SignIn::AcceptInvite { invite, person } => {
                let key = normalize(&invite);
                let role = match state.invites.get(&key) {
                    Some((role, expires)) if *expires > now => *role,
                    _ => {
                        return Err(
                            forbidden("the invite is invalid, expired or already used").into()
                        );
                    }
                };
                let proven = self.prove(&person, binding, false).map_err(unverified)?;
                if users.person(&proven.person_id).is_some() {
                    return Err(conflict(
                        "you are on this daemon already; sign in with your passkey",
                    )
                    .into());
                }
                let person_id = proven.person_id.clone();
                add_person(&mut users, proven, role);
                state.invites.remove(&key);
                person_id
            }
            SignIn::StartLogin { .. } | SignIn::RevealLogin { .. } => {
                return Err(bad_request("a login waits for an approval instead").into());
            }
        };
        let Some(person) = users.person(&person_id).cloned() else {
            return Err(forbidden("this passkey's person is not on this daemon").into());
        };
        let device = new_device(&person.user_id(), fingerprint, client);
        users.devices.push(device.clone());
        self.save(&users).map_err(saving)?;
        if person.role == Role::Owner {
            state.claim = None;
        }
        state.users = users;
        info!(
            person_id = %person.person_id,
            device_id = %device.device_id,
            "device signed in"
        );
        connected(
            &mut state,
            &device.device_id,
            DeviceRole::Client,
            connection,
        );
        Ok(Identity {
            user_id: person.user_id(),
            device_id: device.device_id,
            fingerprint: device.fingerprint,
            role: person.role,
            person_id: Some(person.person_id),
        })
    }

    /// Asks for a person's app to approve the device with certificate `fingerprint`, which
    /// shows `code` ([`herder_protocol::login_code`]), for up to [`PAIRING_TTL`]. Refused with
    /// `conflict` while another device waits with the same code: a stranger asking for
    /// logins over and over would otherwise, now and then, take a waiting device's place, and
    /// the person approving their own device would let the stranger's in.
    pub fn start_login(
        &self,
        fingerprint: &str,
        client: &str,
        code: &str,
    ) -> Result<LoginRequest, ErrorInfo> {
        let (approve, approved) = oneshot::channel();
        let mut state = self.lock();
        let now = Instant::now();
        state
            .logins
            .retain(|_, login| login.expires > now && !login.approved.is_closed());
        let key = normalize(code);
        if state.logins.contains_key(&key) {
            return Err(conflict(
                "another device is waiting with the same code; sign in again",
            ));
        }
        state.logins.insert(
            key,
            PendingLogin {
                fingerprint: fingerprint.to_owned(),
                client: client.to_owned(),
                expires: now + PAIRING_TTL,
                approved: approve,
            },
        );
        Ok(LoginRequest { approved })
    }

    /// Lists the device waiting with `code` under `identity`'s person, and lets it in.
    pub fn approve_login(
        &self,
        identity: &Identity,
        code: &str,
    ) -> Result<(DeviceId, String), ErrorInfo> {
        let Some(person_id) = &identity.person_id else {
            return Err(forbidden("only a person signs a device in"));
        };
        let mut state = self.lock();
        let key = normalize(code);
        let waiting = state
            .logins
            .get(&key)
            .is_some_and(|login| login.expires > Instant::now() && !login.approved.is_closed());
        let Some(login) = state.logins.remove(&key).filter(|_| waiting) else {
            return Err(not_found("no device is waiting to sign in with that code"));
        };
        if state.users.device(&login.fingerprint).is_some() {
            return Err(conflict("that device is paired already"));
        }
        let mut users = state.users.clone();
        if users.person(person_id).is_none() {
            return Err(forbidden("you are no longer on this daemon"));
        }
        let device = new_device(&identity.user_id, &login.fingerprint, &login.client);
        users.devices.push(device.clone());
        self.save(&users).map_err(saving)?;
        state.users = users;
        info!(%person_id, device_id = %device.device_id, "login approved");
        // The device stops waiting if it is gone; it is paired either way.
        let _ = login.approved.send(());
        Ok((device.device_id, device.client))
    }

    /// Lists `card`, a device of `identity`'s person on another machine, under that person
    /// here (`trust_device`): it connects with its key from then on.
    pub fn trust_device(
        &self,
        identity: &Identity,
        card: &DeviceCard,
    ) -> Result<DeviceId, ErrorInfo> {
        let Some(person_id) = &identity.person_id else {
            return Err(forbidden("only a person trusts a device"));
        };
        let fingerprint = card_fingerprint(&card.fingerprint)?;
        let mut state = self.lock();
        if state.users.device(&fingerprint).is_some() {
            return Err(conflict("that device is signed in here already"));
        }
        let mut users = state.users.clone();
        if users.person(person_id).is_none() {
            return Err(forbidden("you are no longer on this daemon"));
        }
        let device = trusted_device(&identity.user_id, &fingerprint, &card.client);
        users.devices.push(device.clone());
        self.save(&users).map_err(saving)?;
        state.users = users;
        info!(%person_id, device_id = %device.device_id, "device trusted");
        Ok(device.device_id)
    }

    /// Mints an invite that lets someone join as a person with `role`, valid for
    /// [`INVITE_TTL`].
    pub fn invite(&self, role: Role) -> Result<(String, Timestamp), ErrorInfo> {
        let token = random_code(INVITE_LEN, 5).map_err(|err| internal(&err))?;
        let expires_at = Timestamp::now()
            .checked_add(INVITE_TTL)
            .map_err(|err| internal(&err))?;
        let mut state = self.lock();
        let now = Instant::now();
        state.invites.retain(|_, (_, expires)| *expires > now);
        state
            .invites
            .insert(normalize(&token), (role, now + INVITE_TTL));
        info!(?role, "invite minted");
        Ok((token, expires_at))
    }

    /// Gives `person_id` `role`, adding them from `card` when they are not here yet, and
    /// closes their connections, which carry the old role. Refuses to leave the daemon with
    /// no owner.
    pub fn set_person_role(
        &self,
        person_id: &PersonId,
        role: Role,
        card: Option<PersonCard>,
    ) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        match users
            .people
            .iter_mut()
            .find(|person| &person.person_id == person_id)
        {
            Some(person) if person.role == role => return Ok(()),
            Some(person) => person.role = role,
            None => {
                let Some(card) = card else {
                    return Err(not_found(&format!("no person {person_id} on this daemon")));
                };
                let name = user_name(&card.name)
                    .map_err(|err| bad_request(&err.to_string()))?
                    .to_owned();
                let passkeys = card
                    .passkeys
                    .iter()
                    .map(Key::from_wire)
                    .collect::<Result<Vec<_>, _>>()?;
                if passkeys.is_empty() {
                    return Err(bad_request("a person needs at least one passkey"));
                }
                users.people.push(Person {
                    person_id: person_id.clone(),
                    name,
                    role,
                    passkeys,
                    created_at: Timestamp::now(),
                });
            }
        }
        if !users.has_owner() {
            return Err(last_owner());
        }
        self.save(&users).map_err(saving)?;
        state.users = users;
        disconnect(&mut state, &UserId::new(person_id.as_str()));
        info!(%person_id, ?role, "person role changed");
        Ok(())
    }

    /// Removes `person_id` with their devices, closing their connections. Refuses to leave
    /// the daemon with no owner.
    pub fn revoke_person(&self, person_id: &PersonId) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let mut users = state.users.clone();
        let before = users.people.len();
        users.people.retain(|person| &person.person_id != person_id);
        if users.people.len() == before {
            return Err(not_found(&format!("no person {person_id} on this daemon")));
        }
        if !users.has_owner() {
            return Err(last_owner());
        }
        let user_id = UserId::new(person_id.as_str());
        users.devices.retain(|device| device.user_id != user_id);
        self.save(&users).map_err(saving)?;
        // Their devices are found in what is about to be replaced.
        disconnect(&mut state, &user_id);
        state.users = users;
        info!(%person_id, "person revoked");
        Ok(())
    }

    /// Adds `passkey` to `person_id`, who authorizes it with `assertion` by one of their
    /// passkeys. A passkey created now names its challenge; one created before signs the same
    /// challenge as `assertion`.
    pub fn add_passkey(
        &self,
        person_id: &PersonId,
        passkey: &PersonPasskey,
        assertion: &PasskeyAssertion,
        binding: Binding<'_>,
    ) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let Some(person) = state.users.person(person_id).cloned() else {
            return Err(forbidden("you are no longer on this daemon"));
        };
        let theirs = |id: &PersonId| match id == person_id {
            true => person.passkeys.clone(),
            false => Vec::new(),
        };
        let (asserted, key) = match passkey {
            PersonPasskey::Register { registration } => {
                let asserted = self.passkeys.verify(assertion, binding, theirs)?;
                let (created_for, key) = self.passkeys.register(registration)?;
                if &created_for != person_id {
                    return Err(bad_request("that passkey was created for another person"));
                }
                (asserted, key)
            }
            PersonPasskey::Existing {
                person_id: named,
                key,
                assertion: by_key,
            } => {
                if named != person_id {
                    return Err(bad_request("that passkey is another person's"));
                }
                let mut key = Key::from_wire(key)?;
                if state.users.passkey_owner(&key.credential_id).is_some() {
                    return Err(conflict("this daemon has that passkey already"));
                }
                let new = |id: &PersonId| match id == person_id {
                    true => vec![key.clone()],
                    false => Vec::new(),
                };
                let (asserted, proven) =
                    self.passkeys
                        .verify_both(binding, (assertion, theirs), (by_key, new))?;
                key.note(&proven.result);
                (asserted, key)
            }
        };
        if state.users.passkey_owner(&key.credential_id).is_some() {
            return Err(conflict("this daemon has that passkey already"));
        }
        let mut users = state.users.clone();
        note(&mut users, person_id, &asserted.result);
        let credential_id = key.credential_id.clone();
        if let Some(person) = users.person_mut(person_id) {
            person.passkeys.push(key);
        }
        self.save(&users).map_err(saving)?;
        state.users = users;
        info!(%person_id, %credential_id, "passkey added");
        Ok(())
    }

    /// Removes `person_id`'s passkey `credential_id`, with `assertion` by another of theirs.
    /// Refuses to remove their last.
    pub fn remove_passkey(
        &self,
        person_id: &PersonId,
        credential_id: &str,
        assertion: &PasskeyAssertion,
        binding: Binding<'_>,
    ) -> Result<(), ErrorInfo> {
        let mut state = self.lock();
        let Some(person) = state.users.person(person_id).cloned() else {
            return Err(forbidden("you are no longer on this daemon"));
        };
        let Some(removed) = person
            .passkeys
            .iter()
            .find(|key| key.credential_id == credential_id)
        else {
            return Err(not_found("you have no such passkey on this daemon"));
        };
        if person.passkeys.len() == 1 {
            return Err(conflict(
                "that is your last passkey on this daemon; add another before you remove it",
            ));
        }
        let asserted = self
            .passkeys
            .verify(assertion, binding, |id| match id == person_id {
                true => person.passkeys.clone(),
                false => Vec::new(),
            })?;
        if removed.signed(&asserted.result) {
            return Err(forbidden(
                "sign with another of your passkeys, one that stays, to remove this one",
            ));
        }
        let mut users = state.users.clone();
        note(&mut users, person_id, &asserted.result);
        if let Some(person) = users.person_mut(person_id) {
            person
                .passkeys
                .retain(|key| key.credential_id != credential_id);
        }
        self.save(&users).map_err(saving)?;
        state.users = users;
        info!(%person_id, %credential_id, "passkey removed");
        Ok(())
    }

    /// Every person, oldest first, each with their passkeys and devices: what `list_people`
    /// shows.
    pub fn people(&self) -> Vec<PersonInfo> {
        let mut state = self.lock();
        state
            .connections
            .retain(|_, open| open.iter().any(|(_, token)| !token.is_cancelled()));
        let mut people: Vec<&Person> = state.users.people.iter().collect();
        people.sort_by_key(|person| person.created_at);
        people
            .into_iter()
            .map(|person| PersonInfo {
                person_id: person.person_id.clone(),
                name: person.name.clone(),
                role: person.role,
                passkeys: person.passkeys.iter().map(Key::wire).collect(),
                devices: devices_of(&state, &person.user_id()),
            })
            .collect()
    }

    /// Notes an assertion on `person_id`'s passkeys. Failing to save only loses the counter.
    fn note_use(&self, state: &mut State, person_id: &PersonId, result: &AuthenticationResult) {
        let mut users = state.users.clone();
        if !note(&mut users, person_id, result) {
            return;
        }
        match self.save(&users) {
            Ok(()) => state.users = users,
            Err(err) => warn!(%person_id, "cannot note a passkey's use: {err:#}"),
        }
    }

    fn save(&self, users: &Users) -> Result<()> {
        let json = serde_json::to_vec_pretty(users).context("encoding the users file")?;
        write_private(&self.dir, FILE, &json)?;
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .with_context(|| format!("syncing {}", self.dir.display()))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every update swaps in a fully built value, so a poisoned state is still consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Refuses commands `role` does not allow: terminals, and so adding accounts or
/// logging them in again, bringing down containers, browsing folders, changing projects,
/// reading or changing the daemon's settings, restarting it, backing up to a hub, forking
/// sessions onto the host, changing the skill library or which of its skills are enabled,
/// changing users' and people's roles, inviting people, revoking people and devices, claiming
/// users as a person, pairing a device as anyone but the caller, managing
/// secrets and storing an agent's are for owners only.
pub fn authorize(role: Role, command: &CommandBody) -> Result<(), ErrorInfo> {
    let terminal = matches!(
        command,
        CommandBody::OpenTerminal { .. }
            | CommandBody::AddAccount { .. }
            | CommandBody::InstallProvider { .. }
            | CommandBody::LogInAccount { .. }
            | CommandBody::AttachTerminal { .. }
            | CommandBody::DetachTerminal { .. }
            | CommandBody::CloseTerminal { .. }
            | CommandBody::ResizeTerminal { .. }
            | CommandBody::TerminalInput { .. }
    );
    if terminal && role != Role::Owner {
        return Err(forbidden("terminals are for the daemon's owners only"));
    }
    if matches!(command, CommandBody::ComposeDown { .. }) && role != Role::Owner {
        return Err(forbidden(
            "bringing down containers is for the daemon's owners only",
        ));
    }
    if matches!(
        command,
        CommandBody::SetAccountSettings { .. }
            | CommandBody::AddEndpointAccount { .. }
            | CommandBody::RemoveAccount { .. }
            | CommandBody::UseHubAccounts
    ) && role != Role::Owner
    {
        return Err(forbidden(
            "changing accounts is for the daemon's owners only",
        ));
    }
    let settings = matches!(
        command,
        CommandBody::GetSettings
            | CommandBody::SetSettings { .. }
            | CommandBody::GetHubWork
            | CommandBody::SetHubWork { .. }
            | CommandBody::SetResourceLimits { .. }
            | CommandBody::RestartDaemon
            | CommandBody::UpdateDaemon { .. }
    );
    if settings && role != Role::Owner {
        return Err(forbidden("the daemon's settings are for its owners only"));
    }
    let host = matches!(
        command,
        CommandBody::ListDirectory { .. }
            | CommandBody::AddProject { .. }
            | CommandBody::CloneProject { .. }
            | CommandBody::InstallDeveloperTools
            | CommandBody::SetProjectSettings { .. }
            | CommandBody::RemoveProject { .. }
            | CommandBody::SetProjectIcon { .. }
    );
    if host && role != Role::Owner {
        return Err(forbidden(
            "browsing folders and changing projects are for the daemon's owners only",
        ));
    }
    let backup = matches!(
        command,
        CommandBody::GetHubLink
            | CommandBody::LinkHub { .. }
            | CommandBody::SetHubLink { .. }
            | CommandBody::UnlinkHub
            | CommandBody::InstallHub
            | CommandBody::PairHubHost { .. }
            | CommandBody::RevokeHubHost { .. }
    );
    if backup && role != Role::Owner {
        return Err(forbidden(
            "backing up to a hub is for the daemon's owners only",
        ));
    }
    if matches!(
        command,
        CommandBody::ForkSession { .. } | CommandBody::UploadHistory { .. }
    ) && role != Role::Owner
    {
        return Err(forbidden(
            "forking sessions onto this host is for the daemon's owners only",
        ));
    }
    let skills = matches!(
        command,
        CommandBody::SetSkillsRepo { .. }
            | CommandBody::PutSkill { .. }
            | CommandBody::DeleteSkill { .. }
            | CommandBody::ImportSkill { .. }
            | CommandBody::PullSkills
            | CommandBody::SetSkillEnabled { .. }
    );
    if skills && role != Role::Owner {
        return Err(forbidden(
            "changing the skill library is for the daemon's owners only",
        ));
    }
    let people = matches!(
        command,
        CommandBody::RevokeDevice { .. }
            | CommandBody::Invite { .. }
            | CommandBody::SetPersonRole { .. }
            | CommandBody::RevokePerson { .. }
            | CommandBody::ClaimUsers { .. }
            | CommandBody::DecideLeftover { .. }
            | CommandBody::MergePerson { .. }
    );
    if people && role != Role::Owner {
        return Err(forbidden(
            "changing who is on the daemon is for its owners only",
        ));
    }
    let bots = matches!(
        command,
        CommandBody::ListBots
            | CommandBody::PutBot { .. }
            | CommandBody::RemoveBot { .. }
            | CommandBody::GetBotStatus
            | CommandBody::GetBotMemory { .. }
            | CommandBody::SetBotFact { .. }
            | CommandBody::DeleteBotFact { .. }
            | CommandBody::ClearBotMemory { .. }
    );
    if bots && role != Role::Owner {
        return Err(forbidden("the daemon's bots are for its owners only"));
    }
    let secrets = matches!(
        command,
        CommandBody::CreateSecretSet { .. }
            | CommandBody::DeleteSecretSet { .. }
            | CommandBody::PutSecret { .. }
            | CommandBody::DeleteSecret { .. }
            | CommandBody::GrantSecretSet { .. }
            | CommandBody::RevokeSecretSet { .. }
            | CommandBody::ListSecrets
            | CommandBody::ListSecretAudit { .. }
    );
    if secrets && role != Role::Owner {
        return Err(forbidden(
            "managing secrets is for the hub's owners only; ask one of them to do it",
        ));
    }
    // Members see the hub's jobs; only owners change them.
    let schedules = matches!(
        command,
        CommandBody::AddSchedule { .. }
            | CommandBody::EditSchedule { .. }
            | CommandBody::PauseSchedule { .. }
            | CommandBody::RunSchedule { .. }
            | CommandBody::DeleteSchedule { .. }
            | CommandBody::SetScheduledJobs { .. }
    );
    if schedules && role != Role::Owner {
        return Err(forbidden(
            "changing the hub's scheduled jobs is for its owners only",
        ));
    }
    // Members connect their own tracker accounts, see their tasks and start them; only owners
    // turn the integrations on, make the project connections and set projects' sources.
    let trackers = matches!(
        command,
        CommandBody::SetTrackerIntegration { .. }
            | CommandBody::ListTrackerProjects { .. }
            | CommandBody::SetTaskSettings { .. }
            | CommandBody::ConnectTracker {
                scope: ConnectionScope::Project,
                ..
            }
            | CommandBody::DisconnectTracker {
                scope: ConnectionScope::Project,
                ..
            }
    );
    if trackers && role != Role::Owner {
        return Err(forbidden(
            "the hub's Basecamp and Jira integrations, project connections and task sources \
             are for its owners to set",
        ));
    }
    // Everyone has their own personal agent; only owners set the hub's defaults for them, and
    // turn the integration on or off.
    if matches!(command, CommandBody::SetPersonalAgentDefaults { .. }) && role != Role::Owner {
        return Err(forbidden(
            "the personal agents' default name and agent prompt are for the hub's owners to set",
        ));
    }
    if matches!(command, CommandBody::SetPersonalAgentEnabled { .. }) && role != Role::Owner {
        return Err(forbidden(
            "turning the personal agent on or off is for the hub's owners",
        ));
    }
    let web_artifacts = matches!(
        command,
        CommandBody::GetWebArtifacts
            | CommandBody::SetWebArtifacts { .. }
            | CommandBody::CheckWebArtifacts { .. }
            | CommandBody::ListPublishedArtifacts
            | CommandBody::UnpublishArtifact { .. }
    );
    if web_artifacts && role != Role::Owner {
        return Err(forbidden(
            "the hub's web artifacts are for its owners to manage; ask one of them to do it",
        ));
    }
    if matches!(command, CommandBody::SetRemoteAccess { .. }) && role != Role::Owner {
        return Err(forbidden(
            "how the hub is reached from outside is for its owners to set",
        ));
    }
    let logins = matches!(
        command,
        CommandBody::ListProviderLogins
            | CommandBody::GetHubUsage { .. }
            | CommandBody::StartProviderLogin { .. }
            | CommandBody::CompleteProviderLogin { .. }
            | CommandBody::CancelProviderLogin { .. }
            | CommandBody::SetProviderLogin { .. }
            | CommandBody::RemoveProviderLogin { .. }
    );
    if logins && role != Role::Owner {
        return Err(forbidden(
            "the hub's provider logins are for its owners only; ask one of them to do it",
        ));
    }
    let store = matches!(
        command,
        CommandBody::GetSecretToStore { .. } | CommandBody::ConfirmSecretStored { .. }
    );
    if store && role != Role::Owner {
        return Err(forbidden(
            "storing an agent's secret is for the owners of this machine and its hub; ask \
             one of them to allow it",
        ));
    }
    Ok(())
}

/// A device's identity, with what it may connect as.
fn identity(users: &Users, fingerprint: &str) -> Option<(Identity, DeviceRole)> {
    let device = users.device(fingerprint)?;
    let (role, person_id) = users.member(&device.user_id)?;
    let identity = Identity {
        user_id: device.user_id.clone(),
        device_id: device.device_id.clone(),
        fingerprint: device.fingerprint.clone(),
        role,
        person_id,
    };
    Some((identity, device.role))
}

/// Notes that `connection`, from `device_id` as `peer`, is open, so revoking closes it.
fn connected(
    state: &mut State,
    device_id: &DeviceId,
    peer: DeviceRole,
    connection: &CancellationToken,
) {
    let open = state.connections.entry(device_id.clone()).or_default();
    open.retain(|(_, token)| !token.is_cancelled());
    open.push((peer, connection.clone()));
}

/// Closes every connection of the devices acting as `user_id`.
fn disconnect(state: &mut State, user_id: &UserId) {
    for device_id in state.users.devices_of(user_id) {
        for (_, token) in state.connections.remove(&device_id).unwrap_or_default() {
            token.cancel();
        }
    }
}

/// The devices acting as `user_id`, oldest first, as lists show them.
fn devices_of(state: &State, user_id: &UserId) -> Vec<UserDevice> {
    state
        .users
        .devices
        .iter()
        .filter(|device| &device.user_id == user_id)
        .map(|device| UserDevice {
            device_id: device.device_id.clone(),
            client: device.client.clone(),
            fingerprint: device.fingerprint.clone(),
            paired_at: device.paired_at,
            last_seen: device.last_seen,
            online: state
                .connections
                .get(&device.device_id)
                .is_some_and(|open| open.iter().any(|(_, token)| !token.is_cancelled())),
            host_only: device.role == DeviceRole::Host,
        })
        .collect()
}

/// A client device acting as `user_id`, paired now.
fn new_device(user_id: &UserId, fingerprint: &str, client: &str) -> Device {
    let now = Timestamp::now();
    Device {
        device_id: DeviceId::new(ulid::Ulid::generate().to_string()),
        user_id: user_id.clone(),
        client: client.to_owned(),
        fingerprint: fingerprint.to_owned(),
        paired_at: now,
        role: DeviceRole::Client,
        last_seen: Some(now),
        wireguard: None,
        push: None,
    }
}

/// A device of `user_id`'s person on another machine, trusted here now: it has not connected
/// yet.
fn trusted_device(user_id: &UserId, fingerprint: &str, client: &str) -> Device {
    Device {
        last_seen: None,
        ..new_device(user_id, fingerprint, client)
    }
}

/// A [`DeviceCard`]'s fingerprint as devices are known by: 64 hex digits, lowercase.
fn card_fingerprint(fingerprint: &str) -> Result<String, ErrorInfo> {
    let fingerprint = fingerprint.to_ascii_lowercase();
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad_request("a device's fingerprint is 64 hex digits"));
    }
    Ok(fingerprint)
}

/// The devices a claim trusts, as fingerprint and client, checked before anything is saved:
/// at most [`MAX_DEVICE_CARDS`], each fingerprint well formed; the claiming device itself
/// (`claimer`) is left out, as it signs in with the claim.
fn trusted_cards(cards: &[DeviceCard], claimer: &str) -> Result<Vec<(String, String)>, ErrorInfo> {
    if cards.len() > MAX_DEVICE_CARDS {
        return Err(bad_request("a claim trusts at most 64 devices"));
    }
    let mut trusted: Vec<(String, String)> = Vec::new();
    for card in cards {
        let fingerprint = card_fingerprint(&card.fingerprint)?;
        if fingerprint != claimer && !trusted.iter().any(|(known, _)| *known == fingerprint) {
            trusted.push((fingerprint, card.client.clone()));
        }
    }
    Ok(trusted)
}

/// Adds `proven` as `role`; a person already here takes `role` and their passkey too.
fn add_person(users: &mut Users, proven: ProvenPerson, role: Role) {
    if let Some(person) = users
        .people
        .iter_mut()
        .find(|person| person.person_id == proven.person_id)
    {
        person.role = role;
        if !person
            .passkeys
            .iter()
            .any(|passkey| passkey.credential_id == proven.passkey.credential_id)
        {
            person.passkeys.push(proven.passkey);
        }
        return;
    }
    users.people.push(Person {
        person_id: proven.person_id,
        name: proven.name,
        role,
        passkeys: vec![proven.passkey],
        created_at: Timestamp::now(),
    });
}

/// Notes an assertion on `person_id`'s passkeys; whether any changed.
fn note(users: &mut Users, person_id: &PersonId, result: &AuthenticationResult) -> bool {
    let Some(person) = users
        .people
        .iter_mut()
        .find(|person| &person.person_id == person_id)
    else {
        return false;
    };
    let mut changed = false;
    for passkey in &mut person.passkeys {
        changed |= passkey.note(result);
    }
    changed
}

fn saving(err: anyhow::Error) -> ErrorInfo {
    tracing::error!("cannot save the people file: {err:#}");
    internal(&"cannot save who is on this daemon")
}

fn internal(err: &dyn std::fmt::Display) -> ErrorInfo {
    tracing::error!("{err}");
    ErrorInfo {
        code: ErrorCode::Internal,
        message: err.to_string(),
    }
}

fn last_owner() -> ErrorInfo {
    conflict("the last owner cannot be removed or made a member; make someone else an owner first")
}

fn bad_request(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::BadRequest,
        message: message.to_owned(),
    }
}

fn not_found(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::NotFound,
        message: message.to_owned(),
    }
}

fn conflict(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Conflict,
        message: message.to_owned(),
    }
}

/// A user name as given, trimmed.
fn user_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        bail!("a user name is 1 to 64 printable characters");
    }
    Ok(name)
}

/// The refusal of a client connection from a device of the host-only `host`, worded for the
/// person handing a session off to it, to whom the host relays it.
fn host_only(host: &str) -> ErrorInfo {
    forbidden(&format!(
        "{host} only backs its sessions up to the hub, so it cannot read other machines' \
         sessions; turn on \"Takes handoffs\" for it on the hub's page in the app"
    ))
}

fn forbidden(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Forbidden,
        message: message.to_owned(),
    }
}

fn describe(role: Role) -> &'static str {
    match role {
        Role::Owner => "an owner",
        Role::Member => "a member",
    }
}

/// A random code, formatted `XXXXX-XXXXX`.
fn new_code() -> Result<String> {
    random_code(CODE_LEN, 5)
}

/// A random code of `len` characters, in groups of `group` joined by dashes.
fn random_code(len: usize, group: usize) -> Result<String> {
    let mut bytes = vec![0u8; len];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("the system random number generator failed"))?;
    let chars: Vec<char> = bytes
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect();
    Ok(chars
        .chunks(group)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-"))
}

/// The daemon's part of a login's code ([`herder_protocol::login_code`]): random text.
pub fn login_seed() -> Result<String, ErrorInfo> {
    random_code(LOGIN_SEED_LEN, LOGIN_SEED_LEN).map_err(|err| internal(&err))
}

/// A code as typed, without separators or case.
fn normalize(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, Auth) {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::open(tmp.path()).unwrap();
        (tmp, auth)
    }

    fn pair(auth: &Auth, fingerprint: &str, code: &str) -> Result<Identity, ErrorInfo> {
        auth.authenticate(
            fingerprint,
            Some(code),
            "test",
            DeviceRole::Client,
            &CancellationToken::new(),
        )
    }

    #[test]
    fn codes_are_two_groups_of_crockford_base32() {
        let code = new_code().unwrap();
        assert_eq!(code.len(), CODE_LEN + 1);
        assert_eq!(&code[5..6], "-");
        assert!(normalize(&code).bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert_ne!(code, new_code().unwrap());
        assert_eq!(normalize(" abcde-fghjk "), "ABCDEFGHJK");
    }

    #[test]
    fn a_second_device_joins_its_existing_user() {
        let (_tmp, auth) = open();
        let first = auth.legacy_user("alice", Role::Owner, "fp-a");
        let second = auth.legacy_user("alice", Role::Owner, "fp-b");
        assert_eq!(first.user_id, second.user_id);
        assert_ne!(first.device_id, second.device_id);
    }

    #[test]
    fn users_and_devices_survive_a_restart_but_codes_do_not() {
        let (tmp, auth) = open();
        let alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let pending = auth.mint_host("devbox", PAIRING_TTL).unwrap().code;
        drop(auth);

        let auth = Auth::open(tmp.path()).unwrap();
        let token = CancellationToken::new();
        assert_eq!(
            auth.authenticate("fp-a", None, "test", DeviceRole::Client, &token),
            Ok(alice)
        );
        let host = auth.authenticate(
            "fp-h",
            Some(&pending),
            "test",
            DeviceRole::Host,
            &CancellationToken::new(),
        );
        assert!(host.is_err());
        assert_eq!(auth.devices().len(), 1);
    }

    #[test]
    fn revoking_a_device_refuses_it_and_closes_its_connections() {
        let (_tmp, auth) = open();
        auth.legacy_user("alice", Role::Owner, "fp-a");
        let connection = CancellationToken::new();
        let alice = auth
            .authenticate("fp-a", None, "test", DeviceRole::Client, &connection)
            .unwrap();
        assert!(auth.revoke(&alice.device_id).unwrap());
        assert!(connection.is_cancelled());
        assert!(!auth.revoke(&alice.device_id).unwrap());
        let refused = auth.authenticate(
            "fp-a",
            None,
            "test",
            DeviceRole::Client,
            &CancellationToken::new(),
        );
        assert_eq!(refused.unwrap_err().code, ErrorCode::Forbidden);
    }

    #[test]
    fn a_push_registration_goes_with_its_device() {
        use herder_protocol::{PushEnvironment, PushRegistration};
        let (tmp, auth) = open();
        let a = auth.legacy_user("alice", Role::Owner, "fp-a");
        let b = auth.legacy_user("alice", Role::Owner, "fp-b");
        let registration = |token: &str| PushRegistration {
            token: token.into(),
            environment: PushEnvironment::Production,
            topic: "sh.herder.Herder".into(),
        };
        // Kept as lowercase hex; anything else is refused.
        auth.set_push(&a.device_id, Some(registration("ABCD01")))
            .unwrap();
        for bad in [registration(""), registration("not-hex")] {
            let err = auth.set_push(&b.device_id, Some(bad)).unwrap_err();
            assert_eq!(err.code, ErrorCode::BadRequest);
        }
        let no_topic = PushRegistration {
            topic: String::new(),
            ..registration("ab")
        };
        assert_eq!(
            auth.set_push(&b.device_id, Some(no_topic))
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            auth.push_registrations(),
            vec![(a.device_id.clone(), registration("abcd01"))]
        );
        // A token belongs to one device: registered by another, it leaves the first.
        auth.set_push(&b.device_id, Some(registration("abcd01")))
            .unwrap();
        assert_eq!(
            auth.push_registrations(),
            vec![(b.device_id.clone(), registration("abcd01"))]
        );
        // A stale token is dropped only while the device still has it.
        auth.set_push(&a.device_id, Some(registration("ef")))
            .unwrap();
        auth.drop_push_token(&a.device_id, "abcd01").unwrap();
        assert_eq!(auth.push_registrations().len(), 2);
        auth.drop_push_token(&a.device_id, "ef").unwrap();
        assert_eq!(auth.push_registrations().len(), 1);
        // Kept across a restart; unregistering or revoking the device drops it.
        drop(auth);
        let auth = Auth::open(tmp.path()).unwrap();
        assert_eq!(auth.push_registrations().len(), 1);
        auth.set_push(&a.device_id, Some(registration("ef")))
            .unwrap();
        auth.set_push(&a.device_id, None).unwrap();
        assert!(auth.revoke(&b.device_id).unwrap());
        assert!(auth.push_registrations().is_empty());
        let unknown = DeviceId::new("gone");
        assert_eq!(
            auth.set_push(&unknown, None).unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[test]
    fn a_wireguard_key_goes_with_its_device() {
        let (tmp, auth) = open();
        let a = auth.legacy_user("alice", Role::Owner, "fp-a");
        let b = auth.legacy_user("alice", Role::Owner, "fp-b");
        let first = auth.enroll_wireguard(&a.device_id, "key-a").unwrap();
        assert_eq!(first, std::net::Ipv4Addr::new(10, 247, 0, 2));
        let second = auth.enroll_wireguard(&b.device_id, "key-b").unwrap();
        assert_eq!(second, std::net::Ipv4Addr::new(10, 247, 0, 3));
        // A new key keeps the device's address.
        assert_eq!(
            auth.enroll_wireguard(&a.device_id, "key-a2").unwrap(),
            first
        );
        assert_eq!(
            auth.wireguard_of(&a.device_id).unwrap().public_key,
            "key-a2"
        );
        // A key belongs to one device: enrolled by another, it leaves the first.
        auth.enroll_wireguard(&b.device_id, "key-a2").unwrap();
        assert_eq!(auth.wireguard_of(&a.device_id), None);
        assert_eq!(auth.wireguard_peers().len(), 1);
        // Kept across a restart; revoking the device drops it; a freed address is reused.
        drop(auth);
        let auth = Auth::open(tmp.path()).unwrap();
        assert_eq!(auth.wireguard_of(&b.device_id).unwrap().address, second);
        assert!(auth.revoke(&b.device_id).unwrap());
        assert!(auth.wireguard_peers().is_empty());
        assert_eq!(
            auth.enroll_wireguard(&a.device_id, "key-a3").unwrap(),
            first
        );
        auth.unenroll_wireguard(&a.device_id).unwrap();
        assert!(auth.wireguard_peers().is_empty());
        // A device the hub does not have, or a host's, enrolls nothing.
        let unknown = auth.enroll_wireguard(&DeviceId::new("nope"), "k");
        assert_eq!(unknown.unwrap_err().code, ErrorCode::Forbidden);
    }

    fn connect(auth: &Auth, fingerprint: &str, peer: DeviceRole) -> Result<Identity, ErrorInfo> {
        auth.authenticate(fingerprint, None, "test", peer, &CancellationToken::new())
    }

    #[test]
    fn a_host_device_replicates_but_never_connects_as_a_client() {
        let (_tmp, auth) = open();
        auth.legacy_user("alice", Role::Owner, "fp-a");
        let pairing = auth.mint_host("devbox", PAIRING_TTL).unwrap();
        assert_eq!(
            (pairing.user.as_str(), pairing.role, pairing.device_role),
            ("devbox", Role::Member, DeviceRole::Host)
        );

        // A host code does not pair a client, and is not used up by trying.
        let refused = pair(&auth, "fp-h", &pairing.code).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        assert!(refused.message.contains("pairs a host"), "{refused:?}");
        let host = auth
            .authenticate(
                "fp-h",
                Some(&pairing.code),
                "test",
                DeviceRole::Host,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(connect(&auth, "fp-h", DeviceRole::Host), Ok(host));
        let stolen = connect(&auth, "fp-h", DeviceRole::Client).unwrap_err();
        assert_eq!(stolen.code, ErrorCode::Forbidden);
        assert!(
            stolen.message.starts_with("devbox only backs"),
            "{stolen:?}"
        );

        // A client device connects as either.
        assert!(connect(&auth, "fp-a", DeviceRole::Client).is_ok());
        assert!(connect(&auth, "fp-a", DeviceRole::Host).is_ok());
        let roles: Vec<_> = auth.devices().iter().map(|(d, _)| d.role).collect();
        assert_eq!(roles, [DeviceRole::Client, DeviceRole::Host]);
    }

    #[test]
    fn migration_makes_devices_that_replicated_host_only_once() {
        let (tmp, auth) = open();
        let laptop = auth.legacy_user("alice", Role::Owner, "fp-a");
        let devbox = auth.legacy_user("devbox", Role::Member, "fp-h");
        drop(auth);
        // A file from before roles: no version, no device roles.
        let path = tmp.path().join(FILE);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file.as_object_mut().unwrap().remove("version");
        for device in file["devices"].as_array_mut().unwrap() {
            device.as_object_mut().unwrap().remove("role");
        }
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

        let auth = Auth::open(tmp.path()).unwrap();
        assert!(connect(&auth, "fp-h", DeviceRole::Client).is_ok());
        let hosts = [devbox.device_id.clone()];
        assert_eq!(auth.migrate_device_roles(&hosts).unwrap(), hosts);
        assert!(connect(&auth, "fp-h", DeviceRole::Client).is_err());
        assert!(connect(&auth, "fp-h", DeviceRole::Host).is_ok());
        assert!(connect(&auth, "fp-a", DeviceRole::Client).is_ok());
        drop(auth);

        // Once only: a client that replicates later stays a client, across restarts.
        let auth = Auth::open(tmp.path()).unwrap();
        assert!(connect(&auth, "fp-h", DeviceRole::Client).is_err());
        let both = [laptop.device_id, devbox.device_id];
        assert!(auth.migrate_device_roles(&both).unwrap().is_empty());
        assert!(connect(&auth, "fp-a", DeviceRole::Client).is_ok());
    }

    #[test]
    fn a_new_daemon_has_nothing_to_migrate() {
        let (_tmp, auth) = open();
        let alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        assert!(
            auth.migrate_device_roles(&[alice.device_id])
                .unwrap()
                .is_empty()
        );
        assert!(connect(&auth, "fp-a", DeviceRole::Client).is_ok());
    }
    #[test]
    fn only_owners_may_configure_accounts() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let commands = [
            CommandBody::SetAccountSettings {
                account_id: herder_protocol::AccountId::new("work"),
                label: "Work".into(),
                config_dir: None,
                fallback: None,
                endpoint: None,
                key: None,
                key_secret: None,
            },
            CommandBody::AddEndpointAccount {
                account_id: herder_protocol::AccountId::new("fleet"),
                provider: herder_protocol::Provider::Claude,
                label: None,
                endpoint: "http://127.0.0.1:8317".into(),
                key: Some(herder_protocol::SecretValue::new("cpa_client_key").unwrap()),
                key_secret: None,
            },
            CommandBody::RemoveAccount {
                account_id: herder_protocol::AccountId::new("work"),
            },
            CommandBody::UseHubAccounts,
        ];
        for command in commands {
            alice.role = Role::Owner;
            assert!(authorize(alice.role, &command).is_ok());
            alice.role = Role::Member;
            assert_eq!(
                authorize(alice.role, &command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn only_owners_may_install_a_provider() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let command = CommandBody::InstallProvider {
            provider: herder_protocol::Provider::Cursor,
            cols: 80,
            rows: 24,
        };
        assert!(authorize(alice.role, &command).is_ok());
        alice.role = Role::Member;
        assert_eq!(
            authorize(alice.role, &command).unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[test]
    fn only_owners_may_close_a_terminal() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let command = CommandBody::CloseTerminal {
            terminal_id: herder_protocol::TerminalId::new("t1"),
        };
        assert!(authorize(alice.role, &command).is_ok());
        alice.role = Role::Member;
        assert_eq!(
            authorize(alice.role, &command).unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[test]
    fn only_owners_may_log_an_account_in_again() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let command = CommandBody::LogInAccount {
            account_id: herder_protocol::AccountId::new("work"),
            cols: 80,
            rows: 24,
        };
        assert!(authorize(alice.role, &command).is_ok());
        alice.role = Role::Member;
        assert_eq!(
            authorize(alice.role, &command).unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[test]
    fn only_owners_may_read_or_change_the_settings_or_restart() {
        let (tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let settings = crate::Config::load_file(&tmp.path().join("none.toml"))
            .unwrap()
            .settings();
        let commands = [
            CommandBody::GetSettings,
            CommandBody::SetSettings {
                settings: Box::new(settings),
            },
            CommandBody::SetResourceLimits { max_turns: 4 },
            CommandBody::RestartDaemon,
            CommandBody::UpdateDaemon {
                when: herder_protocol::UpdateWhen::Idle,
            },
        ];
        for command in &commands {
            assert!(authorize(alice.role, command).is_ok());
        }
        alice.role = Role::Member;
        for command in &commands {
            assert_eq!(
                authorize(alice.role, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn only_owners_may_read_or_set_hub_work() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let commands = [
            CommandBody::GetHubWork,
            CommandBody::SetHubWork {
                settings: herder_protocol::HubWorkSettings {
                    max_permission: herder_protocol::PermissionMode::Ask,
                    always_on: true,
                },
            },
        ];
        for command in &commands {
            assert!(authorize(alice.role, command).is_ok());
        }
        alice.role = Role::Member;
        for command in &commands {
            assert_eq!(
                authorize(alice.role, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn only_owners_may_list_put_remove_or_watch_bots_or_change_their_memory() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let bot_id = || herder_protocol::BotId::new("trash-can");
        let commands = [
            CommandBody::ListBots,
            CommandBody::PutBot {
                bot: Box::new(herder_protocol::Bot {
                    bot_id: bot_id(),
                    kind: herder_protocol::BotKind::Slack,
                    name: "trash-can".into(),
                    token: "BOT_TOKEN".parse().unwrap(),
                    app_token: Some("APP_TOKEN".parse().unwrap()),
                    allow: Vec::new(),
                    defaults: herder_protocol::BotDefaults::default(),
                    channel_bindings: Vec::new(),
                    instructions: None,
                }),
            },
            CommandBody::RemoveBot { bot_id: bot_id() },
            CommandBody::GetBotMemory { bot_id: bot_id() },
            CommandBody::SetBotFact {
                bot_id: bot_id(),
                fact_id: None,
                text: "Ada leads payments".into(),
            },
            CommandBody::DeleteBotFact {
                bot_id: bot_id(),
                fact_id: herder_protocol::FactId::new("01J9FACT"),
            },
            CommandBody::ClearBotMemory { bot_id: bot_id() },
            CommandBody::GetBotStatus,
        ];
        for command in &commands {
            assert!(authorize(alice.role, command).is_ok());
        }
        alice.role = Role::Member;
        for command in &commands {
            assert_eq!(
                authorize(alice.role, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn only_owners_may_manage_secrets() {
        let (_tmp, auth) = open();
        let mut alice = auth.legacy_user("alice", Role::Owner, "fp-a");
        let (set, host_id) = (|| "prod".to_owned(), || herder_protocol::HostId::new("h1"));
        let commands = [
            CommandBody::CreateSecretSet {
                set: set(),
                assertion: None,
            },
            CommandBody::DeleteSecretSet {
                set: set(),
                assertion: None,
            },
            CommandBody::PutSecret {
                set: set(),
                name: "STRIPE_KEY".into(),
                description: "Stripe".into(),
                value: herder_protocol::SecretValue::new("sk").unwrap(),
                assertion: None,
            },
            CommandBody::DeleteSecret {
                set: set(),
                name: "STRIPE_KEY".into(),
                assertion: None,
            },
            CommandBody::GrantSecretSet {
                set: set(),
                host_id: host_id(),
                host_use: false,
                assertion: None,
            },
            CommandBody::RevokeSecretSet {
                set: set(),
                host_id: host_id(),
                host_use: false,
                assertion: None,
            },
            CommandBody::ListSecrets,
            CommandBody::ListSecretAudit { before: None },
            CommandBody::ListProviderLogins,
            CommandBody::GetHubUsage {
                period: herder_protocol::UsagePeriod::Week,
            },
            CommandBody::StartProviderLogin {
                provider: herder_protocol::Provider::Claude,
                name: None,
            },
            CommandBody::CompleteProviderLogin {
                login_id: "state".into(),
                redirect_url: "http://localhost:54545/callback?code=c&state=state".into(),
            },
            CommandBody::CancelProviderLogin {
                login_id: "state".into(),
            },
            CommandBody::RemoveProviderLogin {
                name: "claude-ada.json".into(),
            },
        ];
        for command in &commands {
            assert!(authorize(alice.role, command).is_ok());
        }
        alice.role = Role::Member;
        for command in &commands {
            assert_eq!(
                authorize(alice.role, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn everyone_keeps_their_own_personal_agent_and_only_owners_set_its_defaults() {
        use herder_protocol::{FactId, LedgerEntryId};
        let own = [
            CommandBody::GetPersonalAgent,
            CommandBody::SetPersonalAgentName { name: None },
            CommandBody::ListLedger,
            CommandBody::DeleteLedgerEntry {
                entry_id: LedgerEntryId::new("01J9ENTRY"),
            },
            CommandBody::GetPersonalMemory,
            CommandBody::SetPersonalFact {
                fact_id: None,
                text: "Prefers squash merges".into(),
            },
            CommandBody::DeletePersonalFact {
                fact_id: FactId::new("01J9FACT"),
            },
        ];
        for command in &own {
            assert!(authorize(Role::Member, command).is_ok(), "{command:?}");
            assert!(authorize(Role::Owner, command).is_ok(), "{command:?}");
        }
        let defaults = CommandBody::SetPersonalAgentDefaults {
            default_name: "Rex".into(),
            prompt: String::new(),
        };
        let switch = CommandBody::SetPersonalAgentEnabled { enabled: true };
        for command in [&defaults, &switch] {
            assert!(authorize(Role::Owner, command).is_ok());
            assert_eq!(
                authorize(Role::Member, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn members_use_their_own_tracker_connection_and_only_owners_set_up_the_hubs() {
        use herder_protocol::{ProjectId, ProjectTaskSettings, Tracker, TrackerAuth};
        let tracker = Tracker::Jira;
        let owners_only = [
            CommandBody::SetTrackerIntegration {
                tracker,
                enabled: true,
            },
            CommandBody::ConnectTracker {
                tracker,
                scope: ConnectionScope::Project,
                auth: TrackerAuth::Oauth,
            },
            CommandBody::DisconnectTracker {
                tracker,
                scope: ConnectionScope::Project,
            },
            CommandBody::ListTrackerProjects { tracker },
            CommandBody::SetTaskSettings {
                settings: ProjectTaskSettings::new(ProjectId::new("herder")),
            },
        ];
        let everyone = [
            CommandBody::GetTrackerIntegration { tracker },
            CommandBody::ConnectTracker {
                tracker,
                scope: ConnectionScope::Yours,
                auth: TrackerAuth::Oauth,
            },
            CommandBody::DisconnectTracker {
                tracker,
                scope: ConnectionScope::Yours,
            },
            CommandBody::GetTaskSettings {
                project_id: ProjectId::new("herder"),
            },
            CommandBody::ListTasks,
            CommandBody::StartTask {
                tracker,
                task_id: "HERD-12".into(),
                project_id: None,
            },
        ];
        for command in owners_only.iter().chain(&everyone) {
            assert!(authorize(Role::Owner, command).is_ok());
        }
        for command in &everyone {
            assert!(authorize(Role::Member, command).is_ok(), "{command:?}");
        }
        for command in &owners_only {
            assert_eq!(
                authorize(Role::Member, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }

    #[test]
    fn members_see_scheduled_jobs_and_only_owners_change_them() {
        use herder_protocol::{ProjectId, ScheduleId, ScheduleSpec, ScheduleTime};
        let id = || ScheduleId::new("01J9NIGHTLY");
        let spec = || ScheduleSpec {
            name: "Nightly fixes".into(),
            prompt: "Fix things.".into(),
            when: ScheduleTime::Cron("0 3 * * *".into()),
            timezone: "Europe/Vilnius".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: None,
            model: None,
            needs: Vec::new(),
            deadline_secs: herder_protocol::DEFAULT_SCHEDULE_DEADLINE_SECS,
        };
        let changes = [
            CommandBody::AddSchedule { spec: spec() },
            CommandBody::EditSchedule {
                schedule_id: id(),
                spec: spec(),
            },
            CommandBody::PauseSchedule {
                schedule_id: id(),
                paused: true,
            },
            CommandBody::RunSchedule { schedule_id: id() },
            CommandBody::DeleteSchedule { schedule_id: id() },
            CommandBody::SetScheduledJobs { enabled: true },
        ];
        let reads = [
            CommandBody::ListSchedules,
            CommandBody::GetSchedule { schedule_id: id() },
            CommandBody::GetScheduledJobs,
        ];
        for command in changes.iter().chain(&reads) {
            assert!(authorize(Role::Owner, command).is_ok());
        }
        for command in &reads {
            assert!(authorize(Role::Member, command).is_ok());
        }
        for command in &changes {
            assert_eq!(
                authorize(Role::Member, command).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
    }
}

#[cfg(test)]
mod people_tests {
    use std::time::Duration;

    use herder_protocol::{
        ErrorCode, NewPerson, PersonCard, PersonPasskey, RefusedPasskey, Role, SignIn,
        SignInRefusal, UserId,
    };
    use tokio_util::sync::CancellationToken;

    use herder_protocol::CommandBody;

    use super::authenticator::{self, Authenticator, on};
    use super::passkeys::Passkeys;
    use super::{Auth, DeviceRole, Identity};

    fn open() -> (tempfile::TempDir, Auth) {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::open(tmp.path()).unwrap();
        (tmp, auth)
    }

    fn sign_in(auth: &Auth, fingerprint: &str, method: SignIn) -> Result<Identity, ErrorInfo> {
        refused(auth, fingerprint, method).map_err(|refused| refused.error)
    }

    fn refused(
        auth: &Auth,
        fingerprint: &str,
        method: SignIn,
    ) -> Result<Identity, super::SignInRefused> {
        auth.sign_in(on(fingerprint), "test", method, &CancellationToken::new())
    }

    use herder_protocol::ErrorInfo;

    /// Claims a fresh `auth` as Tomas with a passkey created now, from the Mac.
    fn claim(auth: &Auth) -> (Identity, Authenticator) {
        let (code, _) = auth.open_claim().unwrap();
        let (_, creation) = auth.sign_in_challenge(on("fp-mac")).unwrap();
        let (passkey, registration) = Authenticator::register("tomas", &creation.unwrap());
        let method = SignIn::ClaimOwnership {
            devices: Vec::new(),
            code,
            person: NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Register { registration },
            },
        };
        (sign_in(auth, "fp-mac", method).unwrap(), passkey)
    }

    /// A claim of `auth` with `code`, by a passkey created now.
    fn claim_with(auth: &Auth, code: &str) -> SignIn {
        let (_, registration) = Authenticator::register("tomas", &auth.creation().unwrap());
        SignIn::ClaimOwnership {
            devices: Vec::new(),
            code: code.to_owned(),
            person: NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Register { registration },
            },
        }
    }

    #[test]
    fn a_claim_window_closes_after_too_many_wrong_codes() {
        let (_tmp, auth) = open();
        let (code, _) = auth.open_claim().unwrap();
        for _ in 1..super::CLAIM_ATTEMPTS {
            let wrong = sign_in(&auth, "fp-guess", claim_with(&auth, "AAA-AAA")).unwrap_err();
            assert_eq!(wrong.code, ErrorCode::Forbidden);
        }
        let owner = sign_in(&auth, "fp-mac", claim_with(&auth, &code)).unwrap();
        assert_eq!(owner.role, Role::Owner);

        let (_tmp, auth) = open();
        let (code, _) = auth.open_claim().unwrap();
        for _ in 0..super::CLAIM_ATTEMPTS {
            assert!(sign_in(&auth, "fp-guess", claim_with(&auth, "AAA-AAA")).is_err());
        }
        // The guesses used up the window: the right code no longer claims.
        let refused = sign_in(&auth, "fp-mac", claim_with(&auth, &code)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        assert_eq!(auth.owner(), None);
        assert!(auth.sign_in_challenge(on("fp-mac")).unwrap().1.is_none());
        // A new window takes the owner.
        let (code, _) = auth.open_claim().unwrap();
        assert!(sign_in(&auth, "fp-mac", claim_with(&auth, &code)).is_ok());
    }

    /// The device Tomas claims from, and signs his commands on.
    const MAC: &str = "fp-mac";

    /// Asks `passkey` to sign a fresh challenge of `auth` on Tomas's Mac.
    fn fresh(auth: &Auth, passkey: &Authenticator) -> herder_protocol::PasskeyAssertion {
        fresh_on(auth, passkey, MAC)
    }

    /// Asks `passkey` to sign a fresh challenge of `auth` for the device `device`.
    fn fresh_on(
        auth: &Auth,
        passkey: &Authenticator,
        device: &str,
    ) -> herder_protocol::PasskeyAssertion {
        passkey.fresh(auth, device)
    }

    /// A fresh challenge of `auth` as an app on the device `device` gets it: bound to its
    /// connection.
    fn bound(auth: &Auth, device: &str) -> herder_protocol::PasskeyChallenge {
        let challenge = auth.challenge(on(device)).unwrap();
        herder_protocol::PasskeyChallenge {
            challenge: on(device).bind(&challenge.challenge),
            ..challenge
        }
    }

    #[test]
    fn registrations_and_assertions_verify_against_recorded_passkeys() {
        let passkeys = Passkeys::new().unwrap();
        let (passkey, registration) =
            Authenticator::register("tomas", &passkeys.creation().unwrap());
        let (person_id, key) = passkeys.register(&registration).unwrap();
        assert_eq!(
            uuid::Uuid::parse_str(person_id.as_str())
                .unwrap()
                .as_bytes(),
            passkey.user_handle.as_slice()
        );
        // A registration works once.
        assert_eq!(
            passkeys.register(&registration).unwrap_err().code,
            ErrorCode::Forbidden
        );

        let keys = |_: &herder_protocol::PersonId| vec![key.clone()];
        let assertion = passkey.assert_on(&passkeys.challenge(on(MAC)).unwrap(), on(MAC));
        assert_eq!(
            passkeys
                .verify(&assertion, on(MAC), keys)
                .unwrap()
                .person_id,
            person_id
        );
        // So does an assertion's challenge.
        assert!(passkeys.verify(&assertion, on(MAC), keys).is_err());

        // Another origin, another key, or a forged signature does not verify.
        let challenge = on(MAC).bind(&passkeys.challenge(on(MAC)).unwrap().challenge);
        let phished = passkey.assert_raw(&challenge, "https://herder.example");
        assert!(passkeys.verify(&phished, on(MAC), keys).is_err());
        let sam = Authenticator::new("sam", &passkey.user_handle);
        assert!(
            passkeys
                .verify(
                    &sam.assert_on(&passkeys.challenge(on(MAC)).unwrap(), on(MAC)),
                    on(MAC),
                    keys
                )
                .is_err()
        );
        let mut forged = passkey.assert_on(&passkeys.challenge(on(MAC)).unwrap(), on(MAC));
        forged.response.signature = sam
            .assert_on(&passkeys.challenge(on(MAC)).unwrap(), on(MAC))
            .response
            .signature;
        assert!(passkeys.verify(&forged, on(MAC), keys).is_err());
    }

    #[test]
    fn a_fresh_daemon_gets_its_first_owner_and_their_other_devices_need_no_code() {
        // Tomas created his passkey on another machine; this one learns it from his app.
        let (_mac_tmp, mac) = open();
        let (tomas, passkey) = claim(&mac);
        let key = mac.people()[0].passkeys[0].clone();
        let person_id = tomas.person_id.clone().unwrap();

        let (_tmp, auth) = open();
        assert!(auth.sign_in_challenge(on(MAC)).unwrap().1.is_none());
        let (code, _) = auth.open_claim().unwrap();
        assert!(auth.sign_in_challenge(on(MAC)).unwrap().1.is_some());
        let claim = |code: &str| SignIn::ClaimOwnership {
            devices: Vec::new(),
            code: code.to_owned(),
            person: NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Existing {
                    person_id: person_id.clone(),
                    key: key.clone(),
                    assertion: fresh(&auth, &passkey),
                },
            },
        };
        // The code on the phone must match the terminal's.
        let wrong = sign_in(&auth, "fp-mac", claim("AAA-AAA")).unwrap_err();
        assert_eq!(wrong.code, ErrorCode::Forbidden);
        assert_eq!(auth.owner(), None);

        let owner = sign_in(&auth, "fp-mac", claim(&code.to_lowercase())).unwrap();
        assert_eq!(owner.role, Role::Owner);
        assert_eq!(owner.person_id.as_ref(), Some(&person_id));
        assert_eq!(owner.user_id, UserId::new(person_id.as_str()));
        assert_eq!(auth.owner(), Some(owner.user_id.clone()));
        // The window closed with its first owner.
        assert!(auth.sign_in_challenge(on(MAC)).unwrap().1.is_none());
        assert!(sign_in(&auth, "fp-other", claim(&code)).is_err());
        assert!(auth.open_claim().is_err());

        // His iPhone holds the same passkey: an assertion is all it needs.
        let phone = SignIn::Passkey {
            assertion: fresh_on(&auth, &passkey, "fp-phone"),
        };
        let phone = sign_in(&auth, "fp-phone", phone).unwrap();
        assert_eq!(phone.user_id, owner.user_id);
        assert_ne!(phone.device_id, owner.device_id);
        let people = auth.people();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].devices.len(), 2);

        // Both devices are known from then on.
        let again = auth.authenticate(
            "fp-phone",
            None,
            "test",
            DeviceRole::Client,
            &CancellationToken::new(),
        );
        assert_eq!(again.unwrap(), phone);

        // A passkey of nobody here signs nothing in.
        let stranger = Authenticator::new("sam", &uuid::Uuid::now_v7().into_bytes());
        let refused = SignIn::Passkey {
            assertion: fresh_on(&auth, &stranger, "fp-stranger"),
        };
        assert_eq!(
            sign_in(&auth, "fp-stranger", refused).unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[tokio::test]
    async fn an_app_approves_a_terminal_login() {
        let (tmp, auth) = open();
        let (tomas, passkey) = claim(&auth);
        let code = "K7Q-4PD";
        let request = auth
            .start_login("fp-term", "herder-tui/0.7.0", code)
            .unwrap();
        assert!(!auth.is_paired("fp-term"));

        let wrong = auth.approve_login(&tomas, "ZZZ-ZZZ").unwrap_err();
        assert_eq!(wrong.code, ErrorCode::NotFound);
        auth.verify_assertion(
            tomas.person_id.as_ref().unwrap(),
            &fresh(&auth, &passkey),
            on(MAC),
        )
        .unwrap();
        let (device_id, client) = auth.approve_login(&tomas, code).unwrap();
        assert_eq!(client, "herder-tui/0.7.0");
        request.approved.await.unwrap();
        let terminal = auth
            .authenticate(
                "fp-term",
                None,
                "test",
                DeviceRole::Client,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            (terminal.device_id, terminal.user_id),
            (device_id, tomas.user_id.clone())
        );
        // A code works once.
        assert!(auth.approve_login(&tomas, code).is_err());

        // A per-daemon user, who has no passkey, approves nothing.
        let bob = auth.legacy_user("bob", Role::Member, "fp-bob");
        let _request = auth.start_login("fp-term-2", "test", "ABC-DEF").unwrap();
        assert!(auth.approve_login(&bob, "ABC-DEF").is_err());

        // People and their devices survive a restart.
        drop(auth);
        let auth = Auth::open(tmp.path()).unwrap();
        assert!(auth.is_paired("fp-term"));
        assert_eq!(auth.people()[0].devices.len(), 2);
    }

    /// A device is listed as the client it connects with now: a new version, or the name its
    /// app gives it, shows once it connects again.
    #[tokio::test]
    async fn a_device_is_listed_as_the_client_it_last_connected_with() {
        let (_tmp, auth) = open();
        let (tomas, _) = claim(&auth);
        let listed = |auth: &Auth| auth.people()[0].devices[0].client.clone();
        assert_eq!(listed(&auth), "test");
        let again = auth
            .authenticate(
                "fp-mac",
                None,
                "herder-macos/0.29.0 (Tomas’s MacBook Pro)",
                DeviceRole::Client,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(again.user_id, tomas.user_id);
        assert_eq!(listed(&auth), "herder-macos/0.29.0 (Tomas’s MacBook Pro)");
    }

    #[test]
    fn a_new_login_never_takes_the_code_of_one_waiting() {
        let (_tmp, auth) = open();
        let _waiting = auth
            .start_login("fp-mine", "herder-tui", "K7Q-4PD")
            .unwrap();
        // A stranger's login that comes to the waiting one's code, written another way.
        let Err(taken) = auth.start_login("fp-stranger", "herder-tui", "k7q4pd") else {
            panic!("the stranger took the waiting code");
        };
        assert_eq!(taken.code, ErrorCode::Conflict);
        let state = auth.lock();
        assert_eq!(
            state.logins[&super::normalize("K7Q-4PD")].fingerprint,
            "fp-mine"
        );
    }

    #[test]
    fn invites_and_roles() {
        let (_tmp, auth) = open();
        let (tomas, _) = claim(&auth);
        let tomas_id = tomas.person_id.clone().unwrap();
        let (invite, _) = auth.invite(Role::Member).unwrap();
        let (_, creation) = auth.sign_in_challenge(on(MAC)).unwrap();
        let (_, registration) = Authenticator::register("sam", &creation.unwrap());
        let accept = |registration| SignIn::AcceptInvite {
            invite: invite.clone(),
            person: NewPerson {
                name: "Sam".into(),
                passkey: PersonPasskey::Register { registration },
            },
        };
        let sam = sign_in(&auth, "fp-sam", accept(registration)).unwrap();
        assert_eq!(sam.role, Role::Member);
        let sam_id = sam.person_id.clone().unwrap();
        // An invite works once.
        let (_, creation) = auth.sign_in_challenge(on(MAC)).unwrap();
        assert!(creation.is_none());
        let (_tmp2, other) = open();
        let (_, registration) = Authenticator::register("sam", &other.creation().unwrap());
        assert!(sign_in(&auth, "fp-sam-2", accept(registration)).is_err());

        // Roles change, but never leave the daemon without an owner.
        let last = auth
            .set_person_role(&tomas_id, Role::Member, None)
            .unwrap_err();
        assert_eq!(last.code, ErrorCode::Conflict);
        assert_eq!(
            auth.revoke_person(&tomas_id).unwrap_err().code,
            ErrorCode::Conflict
        );
        auth.set_person_role(&sam_id, Role::Owner, None).unwrap();
        auth.set_person_role(&tomas_id, Role::Member, None).unwrap();
        assert_eq!(auth.role(&tomas.user_id), Some(Role::Member));

        // Another daemon learns Sam from the card this one lists.
        let (_tmp3, third) = open();
        claim(&third);
        let listed = auth
            .people()
            .into_iter()
            .find(|person| person.person_id == sam_id)
            .unwrap();
        let card = PersonCard {
            name: listed.name,
            passkeys: listed.passkeys,
        };
        assert_eq!(
            third
                .set_person_role(&sam_id, Role::Member, None)
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        third
            .set_person_role(&sam_id, Role::Member, Some(card))
            .unwrap();
        assert_eq!(third.role(&sam.user_id), Some(Role::Member));
        let empty = PersonCard {
            name: "Kim".into(),
            passkeys: Vec::new(),
        };
        let kim = herder_protocol::PersonId::new(uuid::Uuid::now_v7().to_string());
        assert_eq!(
            third
                .set_person_role(&kim, Role::Member, Some(empty))
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn revoking_a_person_or_device_disconnects_it() {
        let (_tmp, auth) = open();
        let (tomas, passkey) = claim(&auth);
        let (invite, _) = auth.invite(Role::Owner).unwrap();
        let (_, creation) = auth.sign_in_challenge(on(MAC)).unwrap();
        let (sam_passkey, registration) = Authenticator::register("sam", &creation.unwrap());
        let connection = CancellationToken::new();
        let sam = auth
            .sign_in(
                on("fp-sam"),
                "test",
                SignIn::AcceptInvite {
                    invite,
                    person: NewPerson {
                        name: "Sam".into(),
                        passkey: PersonPasskey::Register { registration },
                    },
                },
                &connection,
            )
            .unwrap();
        let phone = CancellationToken::new();
        let tomas_phone = auth
            .sign_in(
                on("fp-phone"),
                "test",
                SignIn::Passkey {
                    assertion: fresh_on(&auth, &passkey, "fp-phone"),
                },
                &phone,
            )
            .unwrap();
        assert!(auth.revoke(&tomas_phone.device_id).unwrap());
        assert!(phone.is_cancelled());
        assert!(auth.is_paired("fp-mac"));

        auth.revoke_person(sam.person_id.as_ref().unwrap()).unwrap();
        assert!(connection.is_cancelled());
        assert!(!auth.is_paired("fp-sam"));
        let gone = SignIn::Passkey {
            assertion: fresh_on(&auth, &sam_passkey, "fp-sam"),
        };
        assert!(sign_in(&auth, "fp-sam", gone).is_err());
        assert_eq!(auth.people().len(), 1);
        assert_eq!(auth.people()[0].person_id, tomas.person_id.unwrap());
    }

    #[test]
    fn an_assertion_must_be_fresh_and_the_callers_own() {
        let (_tmp, mut auth) = open();
        let (tomas, passkey) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let assertion = fresh(&auth, &passkey);
        auth.verify_assertion(&tomas_id, &assertion, on(MAC))
            .unwrap();
        // Used once.
        assert!(
            auth.verify_assertion(&tomas_id, &assertion, on(MAC))
                .is_err()
        );
        // Never minted here.
        assert!(
            auth.verify_assertion(
                &tomas_id,
                &passkey.assert_raw("bm90LW1pbnRlZA", "https://herder.sh"),
                on(MAC)
            )
            .is_err()
        );
        // By someone else's passkey.
        let other = herder_protocol::PersonId::new(uuid::Uuid::now_v7().to_string());
        assert!(
            auth.verify_assertion(&other, &fresh(&auth, &passkey), on(MAC))
                .is_err()
        );
        // Expired: challenges here last no time at all.
        auth.passkeys = Passkeys::with_ttl(Duration::ZERO).unwrap();
        let stale = fresh(&auth, &passkey);
        let refused = auth
            .verify_assertion(&tomas_id, &stale, on(MAC))
            .unwrap_err();
        assert!(refused.message.contains("expired"), "{}", refused.message);
    }

    #[test]
    fn one_assertion_signs_a_batch_of_trusts() {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        let (_tmp, auth) = open();
        let (tomas, passkey) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let (_other_tmp, other) = open();
        // Two of this daemon's challenges and one of another's, signed at once.
        let raw = |challenge: herder_protocol::PasskeyChallenge| {
            URL_SAFE_NO_PAD.decode(challenge.challenge).unwrap()
        };
        let signed = URL_SAFE_NO_PAD.encode(
            [
                raw(bound(&auth, MAC)),
                raw(bound(&other, MAC)),
                raw(bound(&auth, MAC)),
            ]
            .concat(),
        );
        let assertion = passkey.assert_raw(&signed, "https://herder.sh");
        // A single assertion's check refuses a batch.
        assert!(
            auth.verify_assertion(&tomas_id, &assertion, on(MAC))
                .is_err()
        );
        // Each of this daemon's challenges in it is good for one use.
        auth.verify_batch_assertion(&tomas_id, &assertion, on(MAC))
            .unwrap();
        auth.verify_batch_assertion(&tomas_id, &assertion, on(MAC))
            .unwrap();
        assert!(
            auth.verify_batch_assertion(&tomas_id, &assertion, on(MAC))
                .is_err()
        );
    }

    /// Tomas's second passkey, the recorded `carol`, created from `auth`'s creation for him.
    fn second_passkey(
        auth: &Auth,
        tomas: &herder_protocol::PersonId,
    ) -> (Authenticator, herder_protocol::PasskeyRegistration) {
        Authenticator::register("carol", &auth.creation_of(tomas).unwrap())
    }

    #[test]
    fn a_person_adds_a_passkey_created_now_and_signs_in_with_it() {
        let (_tmp, auth) = open();
        let (tomas, first) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let (second, registration) = second_passkey(&auth, &tomas_id);
        // Created under Tomas's user handle, so the platform files it with his first.
        assert_eq!(second.user_handle, first.user_handle);
        let register = PersonPasskey::Register { registration };

        // Only one of his passkeys authorizes it.
        let by_itself = second.assert(&bound(&auth, MAC));
        let refused = auth
            .add_passkey(&tomas_id, &register, &by_itself, on(MAC))
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);

        let (second, registration) = second_passkey(&auth, &tomas_id);
        let register = PersonPasskey::Register { registration };
        auth.add_passkey(&tomas_id, &register, &fresh(&auth, &first), on(MAC))
            .unwrap();
        let keys = &auth.people()[0].passkeys;
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[1].aaguid.as_deref(), Some(authenticator::AAGUID));
        assert!(keys[1].added_at.is_some());

        // A device signs in with it, as Tomas.
        assert_eq!(second.sign_in(&auth, "fp-phone").person_id, Some(tomas_id));

        // It survives a restart.
        let reopened = Auth::open(_tmp.path()).unwrap();
        assert_eq!(reopened.people()[0].passkeys, auth.people()[0].passkeys);
    }

    #[test]
    fn a_refused_passkey_sign_in_says_why() {
        let (_tmp, auth) = open();
        let (tomas, first) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let by_passkey = |assertion| {
            refused(&auth, "fp-phone", SignIn::Passkey { assertion })
                .map(|_| ())
                .unwrap_err()
        };

        // A passkey of nobody here: the device is told whom to ask.
        let stranger = Authenticator::new("sam", &uuid::Uuid::now_v7().into_bytes());
        let unknown = by_passkey(fresh_on(&auth, &stranger, "fp-phone"));
        assert_eq!(unknown.error.code, ErrorCode::Forbidden);
        assert_eq!(
            unknown.refusal,
            Some(SignInRefusal::UnknownPerson {
                owners: vec!["Tomas".into()]
            })
        );

        // A passkey of Tomas's this daemon was never given: it names the one it knows him by,
        // and where that one lives.
        let (other, _) = second_passkey(&auth, &tomas_id);
        let other_passkey = by_passkey(fresh_on(&auth, &other, "fp-phone"));
        assert_eq!(other_passkey.error.code, ErrorCode::Forbidden);
        assert_eq!(
            other_passkey.refusal,
            Some(SignInRefusal::OtherPasskey {
                passkeys: vec![RefusedPasskey {
                    label: "Tomas".into(),
                    aaguid: Some(authenticator::AAGUID.into()),
                }]
            })
        );

        // His own passkey, signed without Face ID.
        let skipped = by_passkey(first.assert_unverified(&bound(&auth, "fp-phone")));
        assert_eq!(skipped.error.code, ErrorCode::Forbidden);
        assert_eq!(skipped.refusal, Some(SignInRefusal::UserNotVerified));

        // A bad signature by his passkey is refused with no reason to give.
        let mut forged = fresh_on(&auth, &first, "fp-phone");
        forged.response.signature = fresh_on(&auth, &other, "fp-phone").response.signature;
        let forged = by_passkey(forged);
        assert_eq!(forged.error.code, ErrorCode::Forbidden);
        assert_eq!(forged.refusal, None);

        // An invite taken with a passkey that skipped Face ID says so too; the rest of its
        // refusals are of a person who is new here by definition.
        let (invite, _) = auth.invite(Role::Member).unwrap();
        let handle = uuid::Uuid::now_v7();
        let newcomer = Authenticator::new("sam", handle.as_bytes());
        let accept = |assertion| SignIn::AcceptInvite {
            invite: invite.clone(),
            person: NewPerson {
                name: "Sam".into(),
                passkey: PersonPasskey::Existing {
                    person_id: super::passkeys::person_of(handle),
                    key: newcomer.key(),
                    assertion,
                },
            },
        };
        let skipped = refused(
            &auth,
            "fp-sam",
            accept(newcomer.assert_unverified(&bound(&auth, "fp-sam"))),
        )
        .map(|_| ())
        .unwrap_err();
        assert_eq!(skipped.refusal, Some(SignInRefusal::UserNotVerified));

        // None of it signed a device in; his verified passkey does.
        assert_eq!(auth.people().len(), 1);
        assert_eq!(auth.people()[0].devices.len(), 1);
        assert_eq!(first.sign_in(&auth, "fp-phone").person_id, Some(tomas_id));
    }

    #[test]
    fn a_passkey_created_for_someone_else_is_refused() {
        let (_tmp, auth) = open();
        let (tomas, first) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        // A creation for a new person names someone who is not Tomas.
        let (_, registration) = Authenticator::register("carol", &auth.creation().unwrap());
        let refused = auth
            .add_passkey(
                &tomas_id,
                &PersonPasskey::Register { registration },
                &fresh(&auth, &first),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        assert_eq!(auth.people()[0].passkeys.len(), 1);
    }

    #[test]
    fn a_passkey_from_another_daemon_spreads_with_proof_of_possession() {
        // Tomas adds his second passkey on the Mac.
        let (_mac_tmp, mac) = open();
        let (tomas, first) = claim(&mac);
        let tomas_id = tomas.person_id.unwrap();
        let (second, registration) = second_passkey(&mac, &tomas_id);
        mac.add_passkey(
            &tomas_id,
            &PersonPasskey::Register { registration },
            &fresh(&mac, &first),
            on(MAC),
        )
        .unwrap();
        let listed = mac.people()[0].passkeys.clone();

        // The hub knows him by his first passkey only.
        let (_tmp, hub) = open();
        let (code, _) = hub.open_claim().unwrap();
        let claim = SignIn::ClaimOwnership {
            devices: Vec::new(),
            code,
            person: NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Existing {
                    person_id: tomas_id.clone(),
                    key: listed[0].clone(),
                    assertion: fresh(&hub, &first),
                },
            },
        };
        sign_in(&hub, "fp-mac", claim).unwrap();
        assert!(
            sign_in(
                &hub,
                "fp-phone",
                SignIn::Passkey {
                    assertion: fresh_on(&hub, &second, "fp-phone")
                }
            )
            .is_err()
        );

        let existing = |person_id: &herder_protocol::PersonId, by_key| PersonPasskey::Existing {
            person_id: person_id.clone(),
            key: listed[1].clone(),
            assertion: by_key,
        };
        // Both sign the same challenge.
        let challenge = bound(&hub, MAC);
        let refused = hub
            .add_passkey(
                &tomas_id,
                &existing(&tomas_id, fresh(&hub, &second)),
                &first.assert(&challenge),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        // The key is the caller's own.
        let challenge = bound(&hub, MAC);
        let someone = herder_protocol::PersonId::new(uuid::Uuid::now_v7().to_string());
        let refused = hub
            .add_passkey(
                &tomas_id,
                &existing(&someone, second.assert(&challenge)),
                &first.assert(&challenge),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        // The caller proves who they are with a passkey this daemon has.
        let challenge = bound(&hub, MAC);
        let refused = hub
            .add_passkey(
                &tomas_id,
                &existing(&tomas_id, second.assert(&challenge)),
                &second.assert(&challenge),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        // And holds the new one: Sam's signature is no proof.
        let sam = Authenticator::new("sam", &first.user_handle);
        let challenge = bound(&hub, MAC);
        let refused = hub
            .add_passkey(
                &tomas_id,
                &existing(&tomas_id, sam.assert(&challenge)),
                &first.assert(&challenge),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        assert_eq!(hub.people()[0].passkeys.len(), 1);

        let challenge = bound(&hub, MAC);
        hub.add_passkey(
            &tomas_id,
            &existing(&tomas_id, second.assert(&challenge)),
            &first.assert(&challenge),
            on(MAC),
        )
        .unwrap();
        // It keeps what the Mac knows of it.
        assert_eq!(hub.people()[0].passkeys, listed);
        // The challenge was used once.
        let replay = hub.add_passkey(
            &tomas_id,
            &existing(&tomas_id, second.assert(&challenge)),
            &first.assert(&challenge),
            on(MAC),
        );
        assert_eq!(replay.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(
            hub.verify_assertion(&tomas_id, &first.assert(&challenge), on(MAC))
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );

        assert_eq!(second.sign_in(&hub, "fp-phone").person_id, Some(tomas_id));
    }

    #[test]
    fn a_passkey_this_daemon_has_is_not_added_again() {
        let (_tmp, auth) = open();
        let (tomas, first) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let (sam, _) = super::authenticator::enroll(&auth, "sam", Role::Member, "fp-sam");
        let people = auth.people();
        let sams_key = people[1].passkeys[0].clone();
        let tomas_key = people[0].passkeys[0].clone();

        // Tomas's own, again.
        let challenge = bound(&auth, MAC);
        let again = PersonPasskey::Existing {
            person_id: tomas_id.clone(),
            key: tomas_key,
            assertion: first.assert(&challenge),
        };
        let refused = auth
            .add_passkey(&tomas_id, &again, &first.assert(&challenge), on(MAC))
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);

        // Sam's, whoever signs for it.
        let sam_as_tomas = Authenticator::new("sam", &first.user_handle);
        let challenge = bound(&auth, MAC);
        let theirs = PersonPasskey::Existing {
            person_id: tomas_id.clone(),
            key: sams_key,
            assertion: sam_as_tomas.assert(&challenge),
        };
        let refused = auth
            .add_passkey(&tomas_id, &theirs, &first.assert(&challenge), on(MAC))
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        // Sam's credential, created anew under Tomas's handle, is Sam's all the same.
        let (_, registration) =
            Authenticator::register("sam", &auth.creation_of(&tomas_id).unwrap());
        let refused = auth
            .add_passkey(
                &tomas_id,
                &PersonPasskey::Register { registration },
                &fresh(&auth, &first),
                on(MAC),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);

        let people = auth.people();
        assert_eq!((people[0].passkeys.len(), people[1].passkeys.len()), (1, 1));
        assert!(sam.sign_in(&auth, "fp-sam-phone").person_id.is_some());
    }

    #[test]
    fn a_person_removes_a_passkey_with_another_but_never_their_last() {
        let (_tmp, auth) = open();
        let (tomas, first) = claim(&auth);
        let tomas_id = tomas.person_id.unwrap();
        let (second, registration) = second_passkey(&auth, &tomas_id);
        auth.add_passkey(
            &tomas_id,
            &PersonPasskey::Register { registration },
            &fresh(&auth, &first),
            on(MAC),
        )
        .unwrap();
        let keys = auth.people()[0].passkeys.clone();
        let (first_id, second_id) = (&keys[0].credential_id, &keys[1].credential_id);

        let unknown = auth
            .remove_passkey(&tomas_id, "bm8tc3VjaA", &fresh(&auth, &first), on(MAC))
            .unwrap_err();
        assert_eq!(unknown.code, ErrorCode::NotFound);
        // Not with the passkey being removed.
        let by_itself = auth
            .remove_passkey(&tomas_id, first_id, &fresh(&auth, &first), on(MAC))
            .unwrap_err();
        assert_eq!(by_itself.code, ErrorCode::Forbidden);
        assert_eq!(auth.people()[0].passkeys.len(), 2);

        auth.remove_passkey(&tomas_id, first_id, &fresh(&auth, &second), on(MAC))
            .unwrap();
        assert_eq!(&auth.people()[0].passkeys[0].credential_id, second_id);
        // The removed passkey signs nothing any more; the other still does.
        let gone = SignIn::Passkey {
            assertion: fresh_on(&auth, &first, "fp-old"),
        };
        assert_eq!(
            sign_in(&auth, "fp-old", gone).unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert!(
            auth.verify_assertion(&tomas_id, &fresh(&auth, &first), on(MAC))
                .is_err()
        );
        auth.verify_assertion(&tomas_id, &fresh(&auth, &second), on(MAC))
            .unwrap();

        let last = auth
            .remove_passkey(&tomas_id, second_id, &fresh(&auth, &second), on(MAC))
            .unwrap_err();
        assert_eq!(last.code, ErrorCode::Conflict);
        assert_eq!(auth.people()[0].passkeys.len(), 1);
    }

    #[test]
    fn members_change_their_own_passkeys() {
        for body in [
            CommandBody::AddPasskey {
                passkey: Box::new(PersonPasskey::Register {
                    registration: herder_protocol::PasskeyRegistration {
                        id: String::new(),
                        raw_id: String::new(),
                        response: herder_protocol::RegistrationResponse {
                            client_data_json: String::new(),
                            attestation_object: String::new(),
                        },
                        kind: String::new(),
                    },
                }),
                assertion: Box::new(dummy_assertion()),
            },
            CommandBody::RemovePasskey {
                credential_id: String::new(),
                assertion: Box::new(dummy_assertion()),
            },
        ] {
            assert!(super::authorize(Role::Member, &body).is_ok());
        }
    }

    #[test]
    fn only_owners_install_developer_tools() {
        let body = CommandBody::InstallDeveloperTools;
        assert!(super::authorize(Role::Owner, &body).is_ok());
        let refused = super::authorize(Role::Member, &body).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
    }

    fn dummy_assertion() -> herder_protocol::PasskeyAssertion {
        herder_protocol::PasskeyAssertion {
            id: String::new(),
            raw_id: String::new(),
            response: herder_protocol::AssertionResponse {
                client_data_json: String::new(),
                authenticator_data: String::new(),
                signature: String::new(),
                user_handle: None,
            },
            kind: String::new(),
        }
    }

    /// Fuzz targets, run briefly by `cargo test`, at length with `PROPTEST_CASES`: sign-ins
    /// are what a device that is not authenticated sends, and the passkey's bytes in them are
    /// parsed as CBOR and checked as WebAuthn before anyone knows who sent them.
    mod fuzz {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use proptest::prelude::*;

        use super::*;

        /// The fields of an assertion or registration a stranger can change, by index.
        fn change(field: &mut String, edits: &[(prop::sample::Index, u8)], cut: Option<usize>) {
            let mut bytes = URL_SAFE_NO_PAD.decode(&*field).unwrap_or_default();
            for (at, byte) in edits {
                if !bytes.is_empty() {
                    let at = at.index(bytes.len());
                    bytes[at] = *byte;
                }
            }
            if let Some(cut) = cut {
                bytes.truncate(cut);
            }
            *field = URL_SAFE_NO_PAD.encode(bytes);
        }

        fn edits() -> impl Strategy<Value = Vec<(prop::sample::Index, u8)>> {
            prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..6)
        }

        proptest! {
            /// Tomas's assertion over a fresh challenge with any of its bytes changed signs
            /// no one in; unchanged, it signs him in.
            #[test]
            fn fuzz_a_changed_assertion(
                field in 0usize..5,
                edits in edits(),
                cut in proptest::option::of(0usize..200),
            ) {
                let (_tmp, auth) = open();
                let (_, passkey) = claim(&auth);
                let sent = fresh_on(&auth, &passkey, "fp-stranger");
                let mut changed = sent.clone();
                let response = &mut changed.response;
                match field {
                    0 => change(&mut response.client_data_json, &edits, cut),
                    1 => change(&mut response.authenticator_data, &edits, cut),
                    2 => change(&mut response.signature, &edits, cut),
                    3 => change(response.user_handle.get_or_insert_default(), &edits, cut),
                    _ => {
                        change(&mut changed.raw_id, &edits, cut);
                        changed.id.clone_from(&changed.raw_id);
                    }
                }
                let assertion = changed.clone();
                let signed_in = sign_in(&auth, "fp-stranger", SignIn::Passkey { assertion });
                prop_assert_eq!(signed_in.is_ok(), changed == sent, "{:?}", signed_in);
            }

            /// A new person's passkey, created from a fresh challenge, with any of its bytes
            /// changed: refused or added, never a panic.
            #[test]
            fn fuzz_a_changed_registration(
                field in 0usize..2,
                edits in edits(),
                cut in proptest::option::of(0usize..400),
            ) {
                let (_tmp, auth) = open();
                let invite = auth.invite(Role::Member).unwrap().0;
                let (_, creation) = auth.sign_in_challenge(on(MAC)).unwrap();
                let (_, mut registration) = Authenticator::register("sam", &creation.unwrap());
                match field {
                    0 => change(&mut registration.response.client_data_json, &edits, cut),
                    _ => change(&mut registration.response.attestation_object, &edits, cut),
                }
                let person = NewPerson {
                    name: "Sam".into(),
                    passkey: PersonPasskey::Register { registration },
                };
                let _ = sign_in(&auth, "fp-stranger", SignIn::AcceptInvite { invite, person });
            }
        }
    }

    /// One Face ID for the hub and its machines (#1144): a host's sign-in challenge, minted
    /// for the device signing in to the hub and carried by it, signed in one batch with the
    /// hub's, signs the device in to the host as the person the host already has, with their
    /// role there. A host that does not know the person refuses it and adds nobody.
    #[test]
    fn a_hosts_challenge_carried_by_the_hub_signs_in_only_a_person_it_has() {
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        let (_hub_tmp, hub) = open();
        let (_host_tmp, host) = open();
        let (_other_tmp, other) = open();
        let (_, passkey) = claim(&host);
        let (sam, _) = claim(&other);
        const PHONE: &str = "fp-phone";
        // The hub's challenge, bound to the hub; the hosts', minted for the phone, as the hub
        // asked them for it (`Relayed::challenge`), bound to each host.
        let on_hub = super::Binding {
            daemon: "fp-hub",
            device: PHONE,
        };
        let decode = |auth: &Auth, binding: super::Binding<'_>| {
            let challenge = auth.challenge(binding).unwrap().challenge;
            URL_SAFE_NO_PAD.decode(binding.bind(&challenge)).unwrap()
        };
        let batch = [
            decode(&hub, on_hub),
            decode(&host, on(PHONE)),
            decode(&other, on(PHONE)),
        ]
        .concat();
        let assertion = passkey.assert_raw(&URL_SAFE_NO_PAD.encode(batch), "https://herder.sh");

        let signed_in = sign_in(
            &host,
            PHONE,
            SignIn::Passkey {
                assertion: assertion.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            signed_in.person_id,
            host.people()[0].person_id.clone().into()
        );
        assert_eq!(signed_in.role, Role::Owner);
        // Its challenge is used up: the same assertion signs in there once.
        assert!(
            sign_in(
                &host,
                PHONE,
                SignIn::Passkey {
                    assertion: assertion.clone(),
                },
            )
            .is_err()
        );

        // A host that does not know the person refuses, and adds nobody.
        let refused = refused(&other, PHONE, SignIn::Passkey { assertion })
            .map(|_| ())
            .unwrap_err();
        assert_eq!(refused.error.code, ErrorCode::Forbidden);
        assert!(matches!(
            refused.refusal,
            Some(SignInRefusal::UnknownPerson { .. })
        ));
        assert_eq!(other.people().len(), 1);
        assert_eq!(other.people()[0].person_id, sam.person_id.unwrap());
    }
}
