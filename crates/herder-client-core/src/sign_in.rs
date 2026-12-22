//! Signing this device in to a machine as a person, rather than pairing it with a code.
//!
//! The device connects under a new key with `sign_in` set, and the daemon, which does not know
//! that key, answers with a challenge. The device then signs in one of the ways
//! [`SignIn`] names: an app with the person's passkey ([`Client::sign_in`]), or a terminal,
//! which holds none, by waiting until an app approves the code it shows ([`Client::log_in`]).
//! Once the daemon says hello the machine is saved, as pairing saves it.
//!
//! The code of a login is bound to this connection ([`herder_protocol::login_code`]): the
//! device commits to a nonce, the daemon sends a seed, the device reveals the nonce, and shows
//! a code made from both and the two certificates. A fake daemon relaying the login to a real
//! one cannot make the code shown here the one the real daemon waits for under its own key.
//!
//! A hub signed in to through a fleet link's sign-in pass ([`herder_protocol::SignInPass`]) is
//! reached through the pass's routes too. Once it says hello, this device sets up its own on
//! the same connection: it enrolls a WireGuard key of its own where the pass had a WireGuard
//! peer, and asks for a relay token where the pass had one. The pass itself is never saved.

use std::time::Duration;

use futures_util::SinkExt;
use herder_protocol::{
    ClientHello, ClientMessage, Command, CommandBody, CommandResult, ErrorCode, ErrorInfo,
    HostChallenge, HostId, PROTOCOL_VERSION, PasskeyAssertion, PasskeyChallenge, PasskeyCreation,
    ServerMessage, SignIn, SignInPass, Timestamp, bind_passkey_challenge, login_code,
    login_commitment,
};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::auth::DeviceKey;
use crate::profile::{HubEnrollment, SavedMachine};
use crate::relay::Via;
use crate::supervisor::{self, Opened, Ws};
use crate::{
    Client, Error, FleetMachine, Machine, address, discover, new_command_id, unsaved, wireguard,
};

/// Time the daemon gets to answer a sign-in that needs nobody's approval.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Time a sign-in to a host behind the hub, through it, gets once on the hub.
const BEHIND_HUB_TIMEOUT: Duration = Duration::from_secs(20);

/// A machine that asked this device to sign in, with the connection that waits for it.
pub struct PendingSignIn {
    client: Client,
    challenge: PasskeyChallenge,
    /// `challenge` with the bound challenges of the hosts behind the hub after it; the same
    /// as `challenge` for a machine that is no hub.
    with_hosts: PasskeyChallenge,
    /// The hosts behind the hub whose challenges `with_hosts` carries.
    hosts: Vec<HostChallenge>,
    registration: Option<PasskeyCreation>,
    /// Taken by the one [`PendingSignIn::finish`].
    connection: Mutex<Option<Connection>>,
}

/// The connection a sign-in goes on, the machine it saves, the fingerprint of this device's
/// certificate on it, and the pass it was reached with.
struct Connection {
    ws: Ws,
    saved: SavedMachine,
    device: String,
    pass: Option<SignInPass>,
}

/// [`Client::sign_in_shared`]: `machine`'s hosts, and its pass's routes.
pub(crate) async fn start(
    client: &Client,
    machine: FleetMachine,
    passkeys: Vec<String>,
) -> Result<PendingSignIn, Error> {
    let mut hosts = machine.hosts;
    hosts.extend(machine.pass.iter().flat_map(routes));
    if machine.host_id.is_some() {
        hosts.extend(relays(client, &hosts));
    }
    // A home address is also tried through a WireGuard config imported here, as a device
    // away from home may have brought one to set up with, before it has any machine.
    let tunnels: Vec<(String, Vec<String>)> = crate::wireguard::load(&client.inner.config_dir)?
        .into_iter()
        .map(|tunnel| (tunnel.id, tunnel.allowed_ips))
        .collect();
    address::vpn_routes(&mut hosts, &tunnels);
    let (saved, device) =
        unsaved(&hosts, &machine.fingerprint).map_err(|message| Error::Local { message })?;
    let hello = ClientHello {
        protocol_version: PROTOCOL_VERSION,
        client: client.inner.client.clone(),
        resume: Vec::new(),
        pairing_code: None,
        sign_in: true,
        passkey: false,
        deflate: false,
    };
    let via = Via::signing_in(
        machine.host_id,
        std::sync::Arc::downgrade(&client.inner.machines),
        std::sync::Arc::clone(&client.inner.tunnels),
        machine.pass.clone(),
    );
    let (ws, opened, _) =
        supervisor::open(&saved.addresses, &saved.fingerprint, &device, hello, &via)
            .await
            .map_err(|message| Error::Unreachable { message })?;
    let Opened::SignIn {
        challenge,
        registration,
        hosts: behind,
    } = opened
    else {
        // A key made just now cannot be known to the machine.
        return Err(Error::Local {
            message: "the machine knew a device key made just now".to_owned(),
        });
    };
    let mut challenge = *challenge;
    challenge.allow_credentials = passkeys;
    challenge.challenge = bind_passkey_challenge(
        &challenge.challenge,
        &saved.fingerprint,
        &device.fingerprint(),
    );
    let (with_hosts, behind) = batch(&challenge, behind, &device.fingerprint());
    Ok(PendingSignIn {
        client: client.clone(),
        challenge,
        with_hosts,
        hosts: behind,
        registration,
        connection: Mutex::new(Some(Connection {
            ws,
            saved,
            device: device.fingerprint(),
            pass: machine.pass,
        })),
    })
}

/// `challenge`, bound already, with the challenges of the hosts behind the hub after it, each
/// bound to its host's certificate and `device`: what one assertion signs to sign in to the hub
/// and to each of them. A host whose challenge is not base64url is left out.
fn batch(
    challenge: &PasskeyChallenge,
    hosts: Vec<HostChallenge>,
    device: &str,
) -> (PasskeyChallenge, Vec<HostChallenge>) {
    let decode = |text: &str| URL_SAFE_NO_PAD.decode(text).ok();
    let Some(mut bytes) = decode(&challenge.challenge) else {
        return (challenge.clone(), Vec::new());
    };
    let mut batch = challenge.clone();
    let mut kept = Vec::new();
    for host in hosts {
        let bound = bind_passkey_challenge(&host.challenge.challenge, &host.fingerprint, device);
        let Some(host_bytes) = decode(&bound) else {
            continue;
        };
        bytes.extend(host_bytes);
        batch.expires_at = batch.expires_at.min(host.challenge.expires_at);
        kept.push(host);
    }
    batch.challenge = URL_SAFE_NO_PAD.encode(bytes);
    (batch, kept)
}

/// The challenge `assertion` signed, from its client data; `None` when it names none.
fn signed(assertion: &PasskeyAssertion) -> Option<String> {
    let json = URL_SAFE_NO_PAD
        .decode(&assertion.response.client_data_json)
        .ok()?;
    let data: serde_json::Value = serde_json::from_slice(&json).ok()?;
    data.get("challenge")?.as_str().map(str::to_owned)
}

/// Signs this device in to `host`, behind `hub`, through the hub, under `key`, the device key
/// it signed in to the hub with, with `assertion`, which signed the host's challenge in a
/// batch with the hub's; saves it once it says hello.
async fn behind_hub(
    client: &Client,
    hub: &HostId,
    key: &str,
    host: HostChallenge,
    assertion: PasskeyAssertion,
) -> Result<Machine, Error> {
    let local = |message: String| Error::Local { message };
    let (mut saved, _) = unsaved(&[address::through_hub(hub)], &host.fingerprint).map_err(local)?;
    let device = DeviceKey::from_pem(key).map_err(|err| local(format!("{err:#}")))?;
    saved.device_key = key.to_owned();
    let hello = ClientHello {
        protocol_version: PROTOCOL_VERSION,
        client: client.inner.client.clone(),
        resume: Vec::new(),
        pairing_code: None,
        sign_in: true,
        passkey: false,
        deflate: false,
    };
    let via = Via::signing_in(
        Some(host.host_id.clone()),
        std::sync::Arc::downgrade(&client.inner.machines),
        std::sync::Arc::clone(&client.inner.tunnels),
        None,
    );
    let (ws, opened, _) =
        supervisor::open(&saved.addresses, &saved.fingerprint, &device, hello, &via)
            .await
            .map_err(|message| Error::Unreachable { message })?;
    // A host that knows the key already says hello: nothing left to sign.
    let mut connection = Connection {
        ws,
        saved,
        device: device.fingerprint(),
        pass: None,
    };
    let answer = match opened {
        Opened::Hello(hello) => ServerMessage::Hello(*hello),
        Opened::SignIn { .. } => {
            connection.send(SignIn::Passkey { assertion }).await?;
            connection.answer(ANSWER_TIMEOUT).await?
        }
    };
    if let ServerMessage::Hello(hello) = &answer
        && hello.host_id != host.host_id
    {
        return Err(local(format!(
            "the hub listed {} but another machine answered",
            host.host_id
        )));
    }
    connection.welcomed(client, answer).await
}

/// The routes through the Cloudflare relays of the hubs `hosts` goes through (`hub://`), as
/// this device holds tokens for them: a hub relays to its machines through its relay too.
fn relays(client: &Client, hosts: &[String]) -> Vec<String> {
    let machines = client.lock();
    hosts
        .iter()
        .filter_map(|host| address::hub(host))
        .filter_map(|hub| machines.iter().find(|m| m.saved.host_id == hub))
        .filter_map(|hub| hub.relay_grant())
        .filter_map(|grant| address::through_relay(&grant.url))
        .collect()
}

/// The routes through a hub that `pass` gives, as addresses.
fn routes(pass: &SignInPass) -> Vec<String> {
    let wireguard = pass.wireguard.iter().map(|wireguard| {
        address::through_tunnel(wireguard::HUB, &wireguard.enrollment.hub_address)
    });
    let relay = pass
        .relay
        .iter()
        .filter_map(|grant| address::through_relay(&grant.url));
    wireguard.chain(relay).collect()
}

/// [`Client::log_in`].
pub(crate) async fn log_in(
    client: &Client,
    machine: FleetMachine,
    shown: impl FnOnce(&str, Timestamp) + Send,
) -> Result<Machine, Error> {
    let pending = start(client, machine, Vec::new()).await?;
    let Some(mut connection) = pending.connection.into_inner() else {
        return Err(Error::Closed);
    };
    let nonce = nonce()?;
    connection
        .send(SignIn::StartLogin {
            commitment: login_commitment(&nonce),
        })
        .await?;
    let seed = match connection.answer(ANSWER_TIMEOUT).await? {
        ServerMessage::LoginSeed { seed } => seed,
        other => return Err(unexpected(other)),
    };
    connection
        .send(SignIn::RevealLogin {
            nonce: nonce.clone(),
        })
        .await?;
    // Shown once the machine waits for it, so an approval never comes before.
    let expires_at = match connection.answer(ANSWER_TIMEOUT).await? {
        ServerMessage::LoginRequest { expires_at } => expires_at,
        other => return Err(unexpected(other)),
    };
    let code = login_code(
        &seed,
        &nonce,
        &connection.saved.fingerprint,
        &connection.device,
    );
    shown(&code, expires_at);
    // The daemon says when the request ends; it answers by then.
    let left = expires_at.duration_since(Timestamp::now()).unsigned_abs();
    let answer = connection.answer(left + ANSWER_TIMEOUT).await?;
    connection.welcomed(client, answer).await
}

/// A login's nonce: 32 random bytes, as base64url.
fn nonce() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Local {
            message: "the system random number generator failed".to_owned(),
        })?;
    Ok(base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        bytes,
    ))
}

impl PendingSignIn {
    /// What an existing passkey signs, for every way of signing in but a login, bound to this
    /// connection ([`herder_protocol::bind_passkey_challenge`]); its `allow_credentials` are
    /// the passkeys [`Client::sign_in`] was given.
    pub fn challenge(&self) -> PasskeyChallenge {
        self.challenge.clone()
    }

    /// [`PendingSignIn::challenge`] with, on a hub, the challenges of the hosts behind it after
    /// it, each bound to its host and this device: signed for a `SignIn::Passkey`, the one
    /// assertion signs this device in to the hub and then, through it, to each of them, so one
    /// Face ID does for all. The same as `challenge` for any other machine.
    pub fn challenge_with_hosts(&self) -> PasskeyChallenge {
        self.with_hosts.clone()
    }

    /// What a new passkey is created from, to claim a machine or accept an invite with a new
    /// passkey; `None` while the machine takes neither.
    pub fn registration(&self) -> Option<PasskeyCreation> {
        self.registration.clone()
    }

    /// Signs in with `sign_in` and saves the machine once it accepts, replacing it if paired
    /// before. Fails with `SignInRefused` when the machine says why it refused the passkey,
    /// and `Rejected` when it refuses otherwise, e.g. `forbidden` for an assertion it cannot
    /// verify or a wrong code. A login, which waits for an app's
    /// approval, goes through [`Client::log_in`] instead. A sign-in finishes once: calling
    /// this again fails with `Closed`.
    pub async fn finish(&self, sign_in: SignIn) -> Result<Machine, Error> {
        if matches!(
            sign_in,
            SignIn::StartLogin { .. } | SignIn::RevealLogin { .. }
        ) {
            return Err(Error::Local {
                message: "a login waits for an app's approval; use log_in".to_owned(),
            });
        }
        let Some(mut connection) = self.connection.lock().await.take() else {
            return Err(Error::Closed);
        };
        let mut sign_in = sign_in;
        // A claim by a person with a hub trusts their other devices and links to the hub.
        let hub = discover::claimer(&sign_in)
            .and_then(|person| discover::own_hub(&self.client, &person).map(|hub| (hub, person)));
        if let (Some((hub, person)), SignIn::ClaimOwnership { devices, .. }) = (&hub, &mut sign_in)
            && devices.is_empty()
        {
            *devices = discover::claim_devices(&self.client, hub, person).await;
        }
        // An assertion over the hosts' challenges too signs in to them once on the hub.
        let behind = match &sign_in {
            SignIn::Passkey { assertion }
                if !self.hosts.is_empty()
                    && signed(assertion).as_deref() == Some(&self.with_hosts.challenge) =>
            {
                Some((assertion.clone(), connection.saved.device_key.clone()))
            }
            _ => None,
        };
        connection.send(sign_in).await?;
        let answer = connection.answer(ANSWER_TIMEOUT).await?;
        let machine = connection
            .welcomed_linking(&self.client, answer, hub.map(|(hub, _)| hub))
            .await?;
        if let Some((assertion, key)) = behind {
            self.sign_in_behind(&machine.host_id, &key, &assertion)
                .await;
        }
        Ok(machine)
    }

    /// Signs in to each host behind `hub` whose challenge the assertion signed, through the
    /// hub, all at once, within [`BEHIND_HUB_TIMEOUT`]; one that refuses or does not answer is
    /// logged and left for the device to sign in to later.
    async fn sign_in_behind(&self, hub: &HostId, key: &str, assertion: &PasskeyAssertion) {
        let tries = self.hosts.iter().map(|host| {
            let host = host.clone();
            async move {
                let host_id = host.host_id.clone();
                let result = crate::rt::time::timeout(
                    BEHIND_HUB_TIMEOUT,
                    behind_hub(&self.client, hub, key, host, assertion.clone()),
                )
                .await;
                match result {
                    Ok(Ok(machine)) => {
                        info!(host = %host_id, name = %machine.name, "signed in through the hub")
                    }
                    Ok(Err(err)) => warn!(host = %host_id, "cannot sign in through the hub: {err}"),
                    Err(_) => warn!(host = %host_id, "signing in through the hub timed out"),
                }
            }
        });
        futures_util::future::join_all(tries).await;
    }
}

impl Connection {
    async fn send(&mut self, sign_in: SignIn) -> Result<(), Error> {
        self.write(&ClientMessage::SignIn(sign_in)).await
    }

    async fn write(&mut self, message: &ClientMessage) -> Result<(), Error> {
        let text = serde_json::to_string(message).map_err(|err| Error::Local {
            message: format!("encoding a message: {err}"),
        })?;
        self.ws
            .send(Message::text(text))
            .await
            .map_err(|err| Error::Unreachable {
                message: format!("{err}"),
            })
    }

    /// The daemon's next message, within `wait`.
    async fn answer(&mut self, wait: Duration) -> Result<ServerMessage, Error> {
        match crate::rt::time::timeout(wait, supervisor::receive(&mut self.ws)).await {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(err)) => Err(Error::Unreachable {
                message: format!("{err:#}"),
            }),
            Err(_) => Err(Error::Unreachable {
                message: format!("the machine did not answer within {wait:?}"),
            }),
        }
    }

    /// The machine as saved once `answer`, its hello, says this device is signed in, with
    /// the routes of its own it set up in place of a pass's.
    async fn welcomed(self, client: &Client, answer: ServerMessage) -> Result<Machine, Error> {
        self.welcomed_linking(client, answer, None).await
    }

    /// [`Connection::welcomed`], first linking the machine, just claimed, to `hub`.
    async fn welcomed_linking(
        mut self,
        client: &Client,
        answer: ServerMessage,
        hub: Option<discover::Hub>,
    ) -> Result<Machine, Error> {
        let ServerMessage::Hello(hello) = answer else {
            return Err(unexpected(answer));
        };
        self.saved.host_id = hello.host_id;
        self.saved.name = hello.host_name;
        if let Some(pass) = self.pass.take() {
            self.own_routes(&pass).await;
        }
        if let Some(hub) = hub {
            self.link_to(client, &hub).await;
        }
        // The supervisor opens its own connection; this one only signed in.
        client
            .add(self.saved)
            .map_err(|(_, message)| Error::Local { message })
    }

    /// Sets up this device's own routes to the hub it signed in to through `pass`, on this
    /// connection: its own WireGuard key where the pass had a peer, which replaces the pass's
    /// route, and a relay token of its own where the pass had one. A route the hub refuses is
    /// left out, and the device signed in all the same.
    async fn own_routes(&mut self, pass: &SignInPass) {
        let host_id = self.saved.host_id.clone();
        if pass.wireguard.is_some() {
            let hub = |address: &String| matches!(address::wireguard(address), Some((tunnel, _)) if tunnel == wireguard::HUB);
            self.saved.addresses.retain(|address| !hub(address));
            match self.enroll().await {
                Ok(enrollment) => {
                    let route = address::through_tunnel(wireguard::HUB, &enrollment.hub_address);
                    address::insert_ranked(&mut self.saved.addresses, route);
                    self.saved.wireguard = Some(enrollment);
                }
                Err(err) => warn!(hub = %host_id, "cannot enroll with the hub's WireGuard: {err}"),
            }
        }
        if pass.relay.is_some() {
            match self.command(CommandBody::GetRelayToken).await {
                Ok(CommandResult::RelayToken { grant }) => self.saved.relay_grant = Some(grant),
                Ok(other) => warn!(hub = %host_id, "a relay token was answered with {other:?}"),
                Err(err) => warn!(hub = %host_id, "cannot get a relay token: {err}"),
            }
        }
    }

    /// Links the machine, claimed on this connection, to `hub`, unless it is a hub or linked
    /// already: it backs up there, and the hub lists it to the person's other devices. A
    /// failure leaves the machine claimed and unlinked, as before, and is logged.
    async fn link_to(&mut self, client: &Client, hub: &discover::Hub) {
        let host_id = self.saved.host_id.clone();
        match self.command(CommandBody::GetHubLink).await {
            Ok(CommandResult::HubLink {
                is_hub: false,
                hub: None,
                ..
            }) => {}
            Ok(_) => return,
            Err(err) => {
                return warn!(host = %host_id, "cannot ask where a new machine backs up: {err}");
            }
        }
        let code = match hub.pairing_code(client, &self.saved.name).await {
            Ok(code) => code,
            Err(err) => {
                return warn!(hub = %hub.host_id(), "cannot pair a new machine with the hub: {err}");
            }
        };
        match self.command(hub.link(code)).await {
            Ok(_) => {
                info!(host = %host_id, hub = %hub.host_id(), "linked a new machine to the hub")
            }
            Err(err) => warn!(host = %host_id, "cannot link a new machine to the hub: {err}"),
        }
    }

    /// Enrolls a WireGuard key made now with the hub: the enrollment, its private key in it.
    async fn enroll(&mut self) -> Result<HubEnrollment, Error> {
        let (private_key, public_key) =
            wireguard::generate_key().map_err(|message| Error::Local { message })?;
        let body = CommandBody::EnrollWireGuard { public_key };
        let enrollment = match self.command(body).await? {
            CommandResult::WireGuardEnrolled { enrollment } => enrollment,
            other => {
                return Err(Error::Local {
                    message: format!("the hub answered enroll_wireguard with {other:?}"),
                });
            }
        };
        Ok(HubEnrollment {
            private_key,
            hub_public_key: enrollment.hub_public_key,
            endpoint: enrollment.endpoint,
            address: enrollment.address,
            hub_address: enrollment.hub_address,
        })
    }

    /// Sends `body` on the connection and waits for its answer, passing over whatever else
    /// the daemon sends meanwhile, as the lists that follow a hello.
    async fn command(&mut self, body: CommandBody) -> Result<CommandResult, Error> {
        let id = new_command_id();
        self.write(&ClientMessage::Command(Command {
            id: id.clone(),
            body,
            trace: None,
        }))
        .await?;
        let deadline = crate::rt::time::Instant::now() + ANSWER_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(crate::rt::time::Instant::now());
            match self.answer(left).await? {
                ServerMessage::CommandAccepted { command_id, result } if command_id == id => {
                    return Ok(result);
                }
                ServerMessage::CommandRejected { command_id, error } if command_id == id => {
                    return Err(Error::Rejected { info: error });
                }
                _ => {}
            }
        }
    }
}

/// The error for `answer`, which is not what the sign-in waited for.
fn unexpected(answer: ServerMessage) -> Error {
    let info = match answer {
        ServerMessage::Error {
            error,
            refusal: Some(refusal),
        } => {
            return Error::SignInRefused {
                refusal,
                message: error.message,
            };
        }
        ServerMessage::Error { error, .. } => error,
        _ => ErrorInfo {
            code: ErrorCode::Internal,
            message: "the machine answered the sign-in with something else".to_owned(),
        },
    };
    Error::Rejected { info }
}
