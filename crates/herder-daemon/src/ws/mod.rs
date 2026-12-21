//! The TLS WebSocket server clients connect to.
//!
//! Each connection runs (directly, or inside a tunnel's frames: [`tunnel`]): TLS with a
//! device certificate, WebSocket upgrade, client hello,
//! authentication, server hello, list messages, then subscriptions and commands. A subscription replays the session's journal after the
//! client's cursor, then streams live events from the [`Fanout`] without gaps or duplicates.

mod approvals;
mod commands;
mod conn;
mod gateway;
#[cfg(test)]
mod tests;
mod tls;
pub(crate) mod tunnel;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use herder_protocol::{
    Account, AccountId, CommandBody, CommandId, CommandResult, DeviceId, ErrorCode, ErrorInfo,
    Event, HostId, LeftoverDecision, PasskeyAssertion, PersonId, RelayGrant, Role,
    ScheduleCommandBody, Seq, SessionHead, SessionId, TerminalPurpose, Timestamp, UserId,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

#[cfg(target_os = "linux")]
pub(crate) use conn::hold_back_unsent;
pub(crate) use conn::{notice_a_gone_peer, secure, ws_config};
pub use tls::{Tls, fingerprint};
pub(crate) use tunnel::Transport;

/// Serves the clients that reach this host through its hub; see [`Server::relayed`].
#[derive(Clone)]
pub struct Relayed {
    serve: Arc<ServeRelayed>,
    card: Arc<HostCard>,
    challenge: Arc<HostChallenge>,
}

/// A sign-in challenge of this daemon for the device with the certificate of that
/// fingerprint, which its hub asked for on the device's behalf.
type HostChallenge = dyn Fn(&str) -> Option<herder_protocol::PasskeyChallenge> + Send + Sync;

/// The fingerprint of the daemon's certificate, and where it tells devices to reach it.
type HostCard = dyn Fn() -> (String, Vec<String>) + Send + Sync;

/// Takes a relay stream, the address of the hub forwarding it, and the hub's name for
/// the client's device.
type ServeRelayed = dyn Fn(Box<dyn tunnel::Io>, SocketAddr, DeviceId) + Send + Sync;

impl Relayed {
    /// Serves a client on the relay stream `stream`, which the hub at `peer` forwards;
    /// `device` is the hub's name for the client's device.
    pub(crate) fn serve(&self, stream: Box<dyn tunnel::Io>, peer: SocketAddr, device: DeviceId) {
        (self.serve)(stream, peer, device);
    }

    /// The fingerprint of this daemon's certificate, and where it tells devices to reach it
    /// (none until it listens): what its replication hello tells the hub, which lists them so
    /// devices of its people add it ([`herder_protocol::FleetHost::fingerprint`]).
    pub(crate) fn card(&self) -> (String, Vec<String>) {
        (self.card)()
    }

    /// A sign-in challenge for the device with the certificate of `device`, bound to it as
    /// this daemon's own `sign_in_challenge` would be: what the hub carries in the device's
    /// sign-in to the hub, so one assertion signs it in here too. The assertion comes later,
    /// on the device's own connection, and is checked as any sign-in.
    pub(crate) fn challenge(&self, device: &str) -> Option<herder_protocol::PasskeyChallenge> {
        (self.challenge)(device)
    }
}

/// A connection after the TLS and WebSocket handshakes.
pub(crate) type Ws =
    tokio_tungstenite::WebSocketStream<tokio_rustls::server::TlsStream<tunnel::Metered>>;

use crate::auth::browser::BrowserLogins;
use crate::auth::control::advertised;
use crate::auth::{self, Auth, Binding};
use crate::bots::Bots;
use crate::config::AccountSettings;
use crate::fanout::Fanout;
use crate::fanout::Outbox;
use crate::hub::Link;
use crate::listen;
use crate::login::{Login, Logins, NewAccount};
use crate::mcp::{Control, ControlFuture, Overview};
use crate::providers::Providers;
use crate::session::{Endpoint, EndpointKey, SessionManager};
use crate::settings::Settings;
use crate::terminal::{LoginHooks, OnExit, Terminals};
use approvals::{APPROVAL_TTL, Approvals, Waiting};
use commands::Commands;

/// Who a connection acts as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The user; a person's own id for a person.
    pub user_id: UserId,
    /// The device the connection comes from.
    pub device_id: DeviceId,
    /// Its certificate's fingerprint, which its passkey assertions are bound to.
    pub fingerprint: String,
    /// The user's role on this daemon.
    pub role: Role,
    /// The person, for a device signed in as one; `None` for a per-daemon user.
    pub person_id: Option<PersonId>,
}

/// The sessions the server gives clients access to: [`SessionManager`] in the daemon.
pub trait Backend: Send + Sync + 'static {
    /// Every session with its latest seq, sent after hello.
    fn sessions(&self) -> impl Future<Output = anyhow::Result<Vec<SessionHead>>> + Send;

    /// Every account sessions may run on, sent after the sessions.
    fn accounts(&self) -> Vec<Account>;

    /// Asks for fresh account usage, as a client opened; changes go out through the fanout.
    fn refresh_usage(&self);

    /// Pulls the skill library, as a client opened; changes go out through the fanout.
    fn refresh_skills(&self) {}

    /// Up to `limit` events of a session after `after_seq`, oldest first; for replay.
    fn read_since(
        &self,
        session_id: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> impl Future<Output = anyhow::Result<Vec<Event>>> + Send;

    /// Applies `user_id`'s command `command_id`; an error rejects it with nothing changed.
    /// Each command id reaches here once per daemon, unless it was rejected; an id accepted
    /// before a restart must be answered with its first result, not applied again.
    fn command(
        &self,
        user_id: &UserId,
        command_id: &CommandId,
        command: CommandBody,
    ) -> impl Future<Output = Result<CommandResult, ErrorInfo>> + Send;

    /// The worktree of a session that is not read-only, for a terminal to run in.
    fn worktree(
        &self,
        session_id: &SessionId,
    ) -> impl Future<Output = Result<PathBuf, ErrorInfo>> + Send;

    /// Applies a command that acts for the device it comes from, as `identity`: what a hub
    /// offers this device away from home, and enrolling its own WireGuard key. A daemon that
    /// is not a hub refuses them.
    fn device_command(
        &self,
        identity: &Identity,
        command: CommandBody,
    ) -> impl Future<Output = Result<CommandResult, ErrorInfo>> + Send {
        let _ = (identity, command);
        std::future::ready(Err(ErrorInfo {
            code: ErrorCode::Unsupported,
            message: "this machine is not a hub: herder's WireGuard and the Cloudflare relay \
                      and tunnel are set up on the hub it is linked to"
                .to_owned(),
        }))
    }

    /// The paired devices hosts replicate to this hub from, which a claim makes hosts of
    /// when they are all a user's; a daemon has none.
    fn replicated(&self) -> impl Future<Output = anyhow::Result<Vec<DeviceId>>> + Send {
        std::future::ready(Ok(Vec::new()))
    }
}

impl Backend for SessionManager {
    async fn sessions(&self) -> anyhow::Result<Vec<SessionHead>> {
        SessionManager::sessions(self).await
    }

    fn accounts(&self) -> Vec<Account> {
        SessionManager::accounts(self)
    }

    fn refresh_usage(&self) {
        SessionManager::refresh_usage(self);
    }

    fn refresh_skills(&self) {
        SessionManager::refresh_skills(self);
    }

    async fn read_since(
        &self,
        session_id: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> anyhow::Result<Vec<Event>> {
        SessionManager::read_since(self, session_id, after_seq, limit).await
    }

    async fn command(
        &self,
        user_id: &UserId,
        command_id: &CommandId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        self.handle_once(user_id.clone(), command_id.clone(), command)
            .await
    }

    async fn worktree(&self, session_id: &SessionId) -> Result<PathBuf, ErrorInfo> {
        SessionManager::worktree(self, session_id).await
    }
}

/// The host this daemon runs on, as announced in the server hello.
#[derive(Clone, Debug)]
pub struct Host {
    /// Stable host id.
    pub id: HostId,
    /// Display name.
    pub name: String,
}

/// The WebSocket server.
pub struct Server<B> {
    shared: Arc<Shared<B>>,
}

struct Shared<B> {
    tls: Tls,
    auth: Arc<Auth>,
    fanout: Arc<Fanout>,
    backend: B,
    terminals: Terminals,
    logins: Logins,
    commands: Commands,
    host: Host,
    /// The host's link to its hub, which answers the hub link commands; a hub has none.
    link: OnceLock<Arc<Link>>,
    /// The addresses the server listens on, set once it does; the hello and `invite`
    /// advertise them.
    listen: OnceLock<Vec<SocketAddr>>,
    /// The daemon's settings, which answer the settings commands, once set.
    settings: OnceLock<Arc<Settings>>,
    /// The host's bots, which answer the bot commands, once set; a hub has none.
    bots: OnceLock<Arc<Bots>>,
    /// The host's provider CLIs, which answer install and the providers list, once set.
    providers: OnceLock<Arc<Providers>>,
    /// What a person's devices approve for each other, and the terminals each device had.
    approvals: Approvals,
    /// Count the connections not authenticated yet.
    gates: tunnel::Gates,
    /// Signs a device's tokens for the hub's Cloudflare relay, on a hub that has one.
    relay_tokens: OnceLock<RelayTokens>,
    /// The sign-in challenges of the hosts a hub relays, for a device signing in to it.
    host_challenges: OnceLock<HostChallenges>,
    /// The browsers signing in on the hub's web hostname, on a hub that serves one.
    browsers: OnceLock<Arc<BrowserLogins>>,
    /// The machine's WireGuard tunnels, through which it is the gateway of the clients on it;
    /// a hub has none.
    gateway: OnceLock<Arc<herder_client_core::wireguard::Tunnels>>,
}

/// The sign-in challenges of the hosts a hub relays, for the device with the certificate of
/// that fingerprint ([`herder_protocol::HostChallenge`]).
pub(crate) type HostChallenges = Arc<
    dyn Fn(String) -> futures_util::future::BoxFuture<'static, Vec<herder_protocol::HostChallenge>>
        + Send
        + Sync,
>;

/// A device's token for the hub's Cloudflare relay lasting the time given, while the relay is
/// up.
pub(crate) type RelayTokens = Arc<dyn Fn(&DeviceId, Duration) -> Option<RelayGrant> + Send + Sync>;

impl<B: Backend> Shared<B> {
    /// Applies command `command_id` from the connection with `outbox`: terminal commands and
    /// pairing a device here, as they act on the connection or its device, the rest in
    /// [`Shared::run`].
    async fn apply(
        &self,
        identity: &Identity,
        outbox: &Arc<Outbox>,
        command_id: &CommandId,
        command: CommandBody,
        approved: bool,
    ) -> Result<CommandResult, ErrorInfo> {
        if !approved && let Some(assertion) = self.unsigned(identity, &command) {
            let Some(assertion) = assertion else {
                return Err(ErrorInfo {
                    code: ErrorCode::AssertionRequired,
                    message: "this needs a fresh assertion by your passkey (Face ID)".to_owned(),
                });
            };
            self.assert(identity, assertion)?;
        }
        let terminals = &self.terminals;
        match command {
            CommandBody::OpenTerminal {
                session_id,
                cols,
                rows,
                ..
            } => {
                let cwd = self.backend.worktree(&session_id).await?;
                let terminal_id = terminals.open(session_id, &cwd, cols, rows, outbox)?;
                self.approvals.attached(&identity.device_id, &terminal_id);
                return Ok(CommandResult::TerminalOpened { terminal_id });
            }
            CommandBody::AddAccount {
                account_id,
                provider,
                label,
                config_dir,
                cols,
                rows,
            } => {
                let account = NewAccount {
                    account_id: &account_id,
                    provider: &provider,
                    label: label.as_deref(),
                    config_dir: config_dir.as_deref(),
                };
                let login = self.logins.start(&account, &logging_in(terminals))?;
                let opened = open_login(terminals, account_id, login, cols, rows, outbox);
                return self.opened_by(identity, opened);
            }
            CommandBody::LogInAccount {
                account_id,
                cols,
                rows,
            } => {
                let login = self.logins.again(&account_id, &logging_in(terminals))?;
                let opened = open_login(terminals, account_id, login, cols, rows, outbox);
                return self.opened_by(identity, opened);
            }
            CommandBody::InstallProvider {
                provider,
                cols,
                rows,
            } => {
                let Some(providers) = self.providers.get() else {
                    return Err(ErrorInfo {
                        code: ErrorCode::Unsupported,
                        message: "this daemon does not install providers".to_owned(),
                    });
                };
                let command = providers.command(&provider)?;
                let watching = providers.clone();
                let name = provider.as_str().to_owned();
                let on_exit: OnExit = Box::new(move |exit_code| {
                    watching.reprobe();
                    match exit_code {
                        Some(0) => format!("{name} install finished"),
                        Some(code) => format!("{name} install exited {code}"),
                        None => format!("{name} install ended"),
                    }
                });
                let opened =
                    open_install(terminals, provider, command, cols, rows, outbox, on_exit);
                return self.opened_by(identity, opened);
            }
            CommandBody::AttachTerminal { terminal_id, .. } => {
                terminals.attach(&terminal_id, outbox)?;
                self.approvals.attached(&identity.device_id, &terminal_id);
            }
            CommandBody::ApproveAction {
                request_id,
                assertion,
            } => {
                self.assert(identity, &assertion)?;
                let user_id = self.auth.resolve(&identity.user_id);
                self.approvals.settle(&user_id, &request_id, true)?;
            }
            CommandBody::RefuseAction { request_id } => {
                let user_id = self.auth.resolve(&identity.user_id);
                self.approvals.settle(&user_id, &request_id, false)?;
            }
            CommandBody::DetachTerminal { terminal_id } => {
                terminals.detach(&terminal_id, outbox)?
            }
            CommandBody::CloseTerminal { terminal_id } => terminals.close(&terminal_id)?,
            CommandBody::ResizeTerminal {
                terminal_id,
                cols,
                rows,
            } => terminals.resize(&terminal_id, outbox, cols, rows)?,
            CommandBody::TerminalInput { terminal_id, data } => {
                terminals.input(&terminal_id, outbox, data.0).await?;
            }
            CommandBody::PasskeyChallenge => return self.passkey_challenge(identity),
            CommandBody::ListPeople => {
                return Ok(CommandResult::People {
                    people: self.auth.people(),
                });
            }
            CommandBody::Invite { role, assertion } => {
                self.assert(identity, &assertion)?;
                return self.invite(role);
            }
            CommandBody::SetPersonRole {
                person_id,
                role,
                person,
                assertion,
            } => {
                self.assert(identity, &assertion)?;
                self.auth.set_person_role(&person_id, role, person)?;
            }
            CommandBody::RevokePerson {
                person_id,
                assertion,
            } => {
                self.assert(identity, &assertion)?;
                self.auth.revoke_person(&person_id)?;
                self.sign_browsers_out(&person_id);
            }
            CommandBody::AddPasskey { passkey, assertion } => {
                let person_id = self.caller(identity)?;
                self.auth
                    .add_passkey(&person_id, &passkey, &assertion, self.binding(identity))?;
            }
            CommandBody::RemovePasskey {
                credential_id,
                assertion,
            } => {
                let person_id = self.caller(identity)?;
                self.auth.remove_passkey(
                    &person_id,
                    &credential_id,
                    &assertion,
                    self.binding(identity),
                )?;
            }
            CommandBody::ApproveLogin { code, assertion } => {
                self.assert(identity, &assertion)?;
                let (device_id, client) = self.auth.approve_login(identity, &code)?;
                return Ok(CommandResult::LoginApproved { device_id, client });
            }
            CommandBody::TrustDevice { device, assertion } => {
                // One Face ID trusts every device of yours on every machine of yours.
                let person_id = self.caller(identity)?;
                self.auth
                    .verify_batch_assertion(&person_id, &assertion, self.binding(identity))?;
                self.auth.trust_device(identity, &device)?;
            }
            CommandBody::ClaimUsers { person, also } => {
                // A refused claim is logged: the app is where its owner reads why.
                let refused = |err: ErrorInfo| {
                    warn!(user_id = %identity.user_id, "claim refused: {}", err.message);
                    err
                };
                let proven = self
                    .auth
                    .verify_claimer(&person, self.binding(identity))
                    .map_err(refused)?;
                let person_id = proven.person_id.clone();
                let claimed = self
                    .claim(&identity.user_id, proven, &also)
                    .await
                    .map_err(refused)?;
                return Ok(CommandResult::Claimed {
                    person_id,
                    hosts: claimed.hosts,
                    leftovers: claimed.leftovers,
                });
            }
            CommandBody::DecideLeftover {
                user_id,
                decision,
                assertion,
            } => {
                // A connection opened before its claim acts as the person all the same.
                let Some(person_id) = self.auth.person_of(&identity.user_id) else {
                    return Err(ErrorInfo {
                        code: ErrorCode::Forbidden,
                        message: "claim this daemon with your passkey first".to_owned(),
                    });
                };
                self.auth
                    .verify_assertion(&person_id, &assertion, self.binding(identity))?;
                match decision {
                    LeftoverDecision::ItsMe => self.auth.claim_leftover(&user_id, &person_id)?,
                    LeftoverDecision::Remove => self.auth.remove_user(&user_id)?,
                }
            }
            CommandBody::MergePerson { from, assertion } => {
                let Some(person_id) = self.auth.person_of(&identity.user_id) else {
                    return Err(ErrorInfo {
                        code: ErrorCode::Forbidden,
                        message: "claim this daemon with your passkey first".to_owned(),
                    });
                };
                self.auth
                    .merge_person(&from, &person_id, &assertion, self.binding(identity))?;
                self.sign_browsers_out(&from);
            }
            CommandBody::InspectBrowserLogin { code } => {
                let browsers = self.browsers()?;
                self.caller(identity)?;
                let request = browsers.inspect(&code, Timestamp::now())?;
                return Ok(CommandResult::BrowserLoginRequest {
                    hostname: request.hostname,
                    client: request.client,
                    expires_at: request.expires_at,
                });
            }
            CommandBody::ApproveBrowserLogin {
                code,
                hostname,
                expires_at,
                assertion,
            } => {
                let browsers = self.browsers()?;
                self.assert(identity, &assertion)?;
                let person_id = self.caller(identity)?;
                browsers.approve(&code, &person_id, &hostname, expires_at, Timestamp::now())?;
            }
            CommandBody::ListBrowserSessions => {
                let browsers = self.browsers()?;
                let scope = self.browser_scope(identity)?;
                return Ok(CommandResult::BrowserSessions {
                    sessions: browsers.list(scope.as_ref(), Timestamp::now()),
                });
            }
            CommandBody::RevokeBrowserSession { session_id } => {
                let browsers = self.browsers()?;
                let scope = self.browser_scope(identity)?;
                browsers.revoke(&session_id, scope.as_ref(), Timestamp::now())?;
            }
            CommandBody::RevokeDevice { device_id, .. } => self.revoke_device(&device_id)?,
            CommandBody::GetRelayToken if let Some(tokens) = self.relay_tokens.get() => {
                return match tokens(&identity.device_id, crate::hub::RELAY_CLIENT_TTL) {
                    Some(grant) => Ok(CommandResult::RelayToken { grant }),
                    None => Err(ErrorInfo {
                        code: ErrorCode::Unsupported,
                        message: "this hub's Cloudflare relay is not up".to_owned(),
                    }),
                };
            }
            CommandBody::GetSignInPass => {
                // The backend gives the WireGuard part, and says who may have a pass.
                let answer = self
                    .backend
                    .device_command(identity, CommandBody::GetSignInPass)
                    .await?;
                let CommandResult::SignInPass { mut pass } = answer else {
                    return Ok(answer);
                };
                pass.relay = self.relay_tokens.get().and_then(|tokens| {
                    tokens(
                        &identity.device_id,
                        Duration::from_secs(herder_protocol::SIGN_IN_PASS_TTL_SECONDS),
                    )
                });
                return Ok(CommandResult::SignInPass { pass });
            }
            command @ (CommandBody::GetRemoteAccess
            | CommandBody::EnrollWireGuard { .. }
            | CommandBody::UnenrollWireGuard
            | CommandBody::RegisterPush { .. }
            | CommandBody::UnregisterPush) => {
                return self.backend.device_command(identity, command).await;
            }
            command => return self.run(&identity.user_id, command_id, command).await,
        }
        Ok(CommandResult::Applied)
    }

    /// Unpairs `device_id`, closing its connections.
    fn revoke_device(&self, device_id: &DeviceId) -> Result<(), ErrorInfo> {
        match self.auth.revoke(device_id) {
            Ok(true) => {}
            Ok(false) => {
                return Err(ErrorInfo {
                    code: ErrorCode::NotFound,
                    message: format!("no paired device {device_id}"),
                });
            }
            Err(err) => {
                return Err(ErrorInfo {
                    code: ErrorCode::Internal,
                    message: format!("{err:#}"),
                });
            }
        }
        Ok(())
    }

    /// The assertion `command` carries, when `identity` is a person and runs it only with a
    /// fresh one; `None` when it needs none, such as a re-attach of a terminal this device had.
    /// A connection opened before its claim acts as the person all the same.
    fn unsigned<'a>(
        &self,
        identity: &Identity,
        command: &'a CommandBody,
    ) -> Option<Option<&'a PasskeyAssertion>> {
        let assertion = command.fresh_assertion()?;
        self.auth.person_of(&identity.user_id)?;
        if let CommandBody::AttachTerminal { terminal_id, .. } = command
            && self.approvals.had(&identity.device_id, terminal_id)
        {
            return None;
        }
        Some(assertion)
    }

    /// For a connection that signs no assertions (`signs` unset), as a terminal's: has the
    /// person's other devices approve `command` when it needs a fresh assertion and carries
    /// none. A connection that signs them is told to send one instead.
    fn approval(
        &self,
        identity: &Identity,
        client: &str,
        signs: bool,
        command: &CommandBody,
    ) -> Result<Option<Waiting>, ErrorInfo> {
        if signs {
            return Ok(None);
        }
        let Some(None) = self.unsigned(identity, command) else {
            return Ok(None);
        };
        let user_id = self.auth.resolve(&identity.user_id);
        self.approvals
            .request(&user_id, describe(command), client)
            .map(Some)
    }

    /// Refuses unless `assertion`, over a fresh challenge, is by `identity`'s person.
    fn assert(&self, identity: &Identity, assertion: &PasskeyAssertion) -> Result<(), ErrorInfo> {
        let person_id = self.caller(identity)?;
        self.auth
            .verify_assertion(&person_id, assertion, self.binding(identity))
    }

    /// What `identity`'s connection binds its passkey assertions to: this daemon's certificate
    /// and the device's.
    fn binding<'a>(&'a self, identity: &'a Identity) -> Binding<'a> {
        Binding {
            daemon: self.tls.fingerprint(),
            device: &identity.fingerprint,
        }
    }

    /// The browser sign-ins, on a hub with a web hostname.
    fn browsers(&self) -> Result<&BrowserLogins, ErrorInfo> {
        self.browsers
            .get()
            .map(Arc::as_ref)
            .ok_or_else(|| ErrorInfo {
                code: ErrorCode::Unsupported,
                message: "this machine is not a hub; browsers sign in on a hub's web hostname"
                    .to_owned(),
            })
    }

    /// Whose browser sessions `identity` sees and revokes: an owner's every one, a member's
    /// their own.
    fn browser_scope(&self, identity: &Identity) -> Result<Option<PersonId>, ErrorInfo> {
        let person_id = self.caller(identity)?;
        Ok(match identity.role {
            Role::Owner => None,
            Role::Member => Some(person_id),
        })
    }

    /// Ends the browser sessions of `person_id`, who has left this daemon.
    fn sign_browsers_out(&self, person_id: &PersonId) {
        if let Some(browsers) = self.browsers.get()
            && let Err(err) = browsers.revoke_person(person_id, Timestamp::now())
        {
            warn!(%person_id, "cannot end the browser sessions of a removed person: {}", err.message);
        }
    }

    /// The person `identity` acts as; refused for a per-daemon user, who has no passkey.
    fn caller(&self, identity: &Identity) -> Result<PersonId, ErrorInfo> {
        self.auth
            .person_of(&identity.user_id)
            .ok_or_else(|| ErrorInfo {
                code: ErrorCode::Forbidden,
                message: "this needs a person's passkey; sign in to this daemon with yours"
                    .to_owned(),
            })
    }

    /// A challenge for the caller's passkey, with what to create another one from: for a
    /// person, another of theirs; for a per-daemon owner, their first, to become a person.
    fn passkey_challenge(&self, identity: &Identity) -> Result<CommandResult, ErrorInfo> {
        // A connection opened before its claim acts as the person all the same.
        let person_id = self.auth.person_of(&identity.user_id);
        let registration = match (person_id, identity.role) {
            (Some(person_id), _) => Some(self.auth.creation_of(&person_id)?),
            (None, Role::Owner) => Some(self.auth.creation()?),
            (None, Role::Member) => {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "you have no passkey on this daemon; ask an owner to invite you"
                        .to_owned(),
                });
            }
        };
        Ok(CommandResult::PasskeyChallenge {
            challenge: self.auth.challenge(self.binding(identity))?,
            registration,
        })
    }

    /// Where the daemon tells devices to reach it: the addresses it listens on, then its
    /// public addresses as the settings have them now; `None` until it listens.
    pub(super) fn advertised(&self) -> Option<Vec<String>> {
        let listen = self.listen.get()?;
        let public = self
            .settings
            .get()
            .map(|settings| settings.public_addresses().get())
            .unwrap_or_default();
        Some(advertised(listen, &public))
    }

    /// An invite to join as a person with `role`, with this daemon's own addresses.
    fn invite(&self, role: Role) -> Result<CommandResult, ErrorInfo> {
        let Some(addresses) = self.advertised() else {
            return Err(ErrorInfo {
                code: ErrorCode::Internal,
                message: "the daemon is not listening yet".to_owned(),
            });
        };
        let (invite, expires_at) = self.auth.invite(role)?;
        Ok(CommandResult::Invite {
            invite,
            role,
            fingerprint: self.tls.fingerprint().to_owned(),
            addresses,
            expires_at,
        })
    }

    /// Applies `user_id`'s command `command_id` that needs no connection: every command but
    /// the terminal ones and pairing a device.
    async fn run(
        &self,
        user_id: &UserId,
        command_id: &CommandId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        match command {
            CommandBody::AddEndpointAccount {
                account_id,
                provider,
                label,
                endpoint,
                key,
                key_secret,
            } => {
                let key = match (key, key_secret) {
                    (Some(key), None) => EndpointKey::Held(key),
                    (None, Some(secret)) => EndpointKey::Secret(secret),
                    _ => {
                        return Err(ErrorInfo {
                            code: ErrorCode::BadRequest,
                            message: "an endpoint account needs its client key or the hub \
                                      secret holding it, not both"
                                .to_owned(),
                        });
                    }
                };
                let endpoint = Endpoint { url: endpoint, key };
                self.logins
                    .add_endpoint(&account_id, &provider, label.as_deref(), endpoint)?;
                Ok(CommandResult::Applied)
            }
            CommandBody::SetAccountSettings {
                account_id,
                label,
                config_dir,
                fallback,
                endpoint,
                key,
                key_secret,
            } => {
                let settings = AccountSettings {
                    label: &label,
                    config_dir: config_dir.as_deref(),
                    fallback,
                    endpoint: endpoint.as_deref(),
                    key: key.as_ref(),
                    key_secret: key_secret.as_ref(),
                };
                self.logins.set_settings(&account_id, &settings).await?;
                Ok(CommandResult::Applied)
            }
            CommandBody::RemoveAccount { account_id } => {
                self.logins.remove(&account_id).await?;
                Ok(CommandResult::Applied)
            }
            command @ (CommandBody::GetHubLink
            | CommandBody::LinkHub { .. }
            | CommandBody::SetHubLink { .. }
            | CommandBody::UnlinkHub)
                if let Some(link) = self.link.get() =>
            {
                link.command(command).await
            }
            CommandBody::InstallHub if let Some(link) = self.link.get() => link.install_hub().await,
            command @ (CommandBody::GetSettings
            | CommandBody::SetSettings { .. }
            | CommandBody::SetResourceLimits { .. }
            | CommandBody::RestartDaemon
            | CommandBody::UpdateDaemon { .. }) => match self.settings.get() {
                Some(settings) => match command {
                    CommandBody::UpdateDaemon { when } => settings.update(when, &self.fanout),
                    command => settings.command(command).await,
                },
                None => Err(ErrorInfo {
                    code: ErrorCode::Unsupported,
                    message: "this daemon's settings are not changed from a client".to_owned(),
                }),
            },
            command @ (CommandBody::ListBots
            | CommandBody::PutBot { .. }
            | CommandBody::RemoveBot { .. }
            | CommandBody::GetBotStatus
            | CommandBody::GetBotMemory { .. }
            | CommandBody::SetBotFact { .. }
            | CommandBody::DeleteBotFact { .. }
            | CommandBody::ClearBotMemory { .. }) => match self.bots.get() {
                Some(bots) => {
                    if let CommandBody::PutBot { bot } = &command {
                        self.check_links(bot)?;
                    }
                    bots.command(command).await
                }
                None => Err(ErrorInfo {
                    code: ErrorCode::Unsupported,
                    message: "this daemon holds no bots; a hub runs none".to_owned(),
                }),
            },
            command => self.backend.command(user_id, command_id, command).await,
        }
    }

    /// The paired user an agent acts as, and their role, for a turn whose prompt `by` sent:
    /// `by` itself, or the user a bot's person is linked to, either as the person a claim moved
    /// it to.
    async fn sender(
        &self,
        by: UserId,
        session_id: &SessionId,
    ) -> Result<(UserId, Role), ErrorInfo> {
        if let Some(role) = self.auth.role(&by) {
            return Ok((self.auth.resolve(&by), role));
        }
        let forbidden = |message: String| ErrorInfo {
            code: ErrorCode::Forbidden,
            message,
        };
        let person = match self.bots.get() {
            Some(bots) => bots.person(&by).await?,
            None => None,
        };
        let Some((bot, person)) = person else {
            let host = &self.host;
            return Err(forbidden(format!(
                "this turn was sent by {by}, who isn't paired with {}; prompt the session yourself \
                 in a herder app and its agents act for you: \
                 herder://session?host={}&session={session_id}",
                host.name, host.id
            )));
        };
        let name = &person.display_name;
        let bot = &bot.name;
        let Some(user_id) = person.user_id else {
            return Err(forbidden(format!(
                "this turn was sent by {name} via {bot}, who isn't linked to a herder user; an \
                 owner can link them in the bot's People"
            )));
        };
        match self.auth.role(&user_id) {
            Some(role) => Ok((self.auth.resolve(&user_id), role)),
            None => Err(forbidden(format!(
                "this turn was sent by {name} via {bot}, who is linked to {user_id}, no longer \
                 paired with this daemon; an owner can link them again in the bot's People"
            ))),
        }
    }

    /// Moves the owner `caller` to `person`, with the ids `also` the person has on the other
    /// machines claimed with this one, making hosts of the users this hub's hosts replicate
    /// as: what `claim_users` does once the person proved their passkey.
    async fn claim(
        &self,
        caller: &UserId,
        person: auth::ProvenPerson,
        also: &[UserId],
    ) -> Result<auth::claim::Claimed, ErrorInfo> {
        let replicated = self.backend.replicated().await.map_err(|err| {
            warn!("cannot list the devices hosts replicate from: {err:#}");
            ErrorInfo {
                code: ErrorCode::Internal,
                message: "cannot read the hub database".to_owned(),
            }
        })?;
        self.auth.claim(caller, person, also, &replicated)
    }

    /// Refuses `bot` when it links a person to a user who is not paired with this daemon.
    fn check_links(&self, bot: &herder_protocol::Bot) -> Result<(), ErrorInfo> {
        for person in &bot.allow {
            if let Some(user_id) = &person.user_id
                && self.auth.role(user_id).is_none()
            {
                return Err(ErrorInfo {
                    code: ErrorCode::BadRequest,
                    message: format!(
                        "{} is linked to {user_id}, who is not paired with this daemon; link \
                         them to a paired user or to none",
                        person.display_name
                    ),
                });
            }
        }
        Ok(())
    }

    /// `opened`, having noted the terminal it opened as `identity`'s device's, which re-attaches
    /// it without a fresh assertion, as one it opened with `open_terminal`.
    fn opened_by(
        &self,
        identity: &Identity,
        opened: Result<CommandResult, ErrorInfo>,
    ) -> Result<CommandResult, ErrorInfo> {
        if let Ok(CommandResult::TerminalOpened { terminal_id }) = &opened {
            self.approvals.attached(&identity.device_id, terminal_id);
        }
        opened
    }
}

/// What `command` does, as a person's devices are asked to approve it.
fn describe(command: &CommandBody) -> String {
    match command {
        CommandBody::OpenTerminal { .. } => "Open a terminal".to_owned(),
        CommandBody::AttachTerminal { .. } => "Attach to a terminal".to_owned(),
        CommandBody::RevokeDevice { .. } => "Revoke a device".to_owned(),
        CommandBody::CreateSecretSet { set, .. } => format!("Create the secret set {set}"),
        CommandBody::DeleteSecretSet { set, .. } => format!("Delete the secret set {set}"),
        CommandBody::PutSecret { set, name, .. } => format!("Store the secret {name} in {set}"),
        CommandBody::DeleteSecret { set, name, .. } => {
            format!("Delete the secret {name} from {set}")
        }
        CommandBody::GrantSecretSet { set, .. } => format!("Let a host use the secret set {set}"),
        CommandBody::RevokeSecretSet { set, .. } => {
            format!("Stop a host using the secret set {set}")
        }
        CommandBody::ConfirmSecretStored { set, .. } => {
            format!("Store an agent's secret in {set}")
        }
        _ => "Change something".to_owned(),
    }
}

/// The accounts with a login running in `terminals`.
fn logging_in(terminals: &Terminals) -> Vec<AccountId> {
    terminals
        .list()
        .into_iter()
        .filter_map(|terminal| match terminal.purpose {
            TerminalPurpose::Login { account_id } => Some(account_id),
            TerminalPurpose::Shell { .. } | TerminalPurpose::Install { .. } => None,
        })
        .collect()
}

/// Runs `login`, of `account_id`, in a login terminal of `cols` by `rows` attached to `outbox`.
fn open_login(
    terminals: &Terminals,
    account_id: AccountId,
    login: Login,
    cols: u16,
    rows: u16,
    outbox: &Arc<Outbox>,
) -> Result<CommandResult, ErrorInfo> {
    let pending = login.pending;
    let hooks = LoginHooks {
        done: Box::new(pending.check()),
        on_exit: Box::new(move |exit_code| pending.finish(exit_code)),
    };
    let terminal_id = terminals.open_login(account_id, login.command, cols, rows, outbox, hooks)?;
    Ok(CommandResult::TerminalOpened { terminal_id })
}

/// Runs `command`, the installer of `provider`, in a terminal of `cols` by `rows`.
fn open_install(
    terminals: &Terminals,
    provider: herder_protocol::Provider,
    command: portable_pty::CommandBuilder,
    cols: u16,
    rows: u16,
    outbox: &Arc<Outbox>,
    on_exit: OnExit,
) -> Result<CommandResult, ErrorInfo> {
    let terminal_id = terminals.open_install(provider, command, cols, rows, outbox, on_exit)?;
    Ok(CommandResult::TerminalOpened { terminal_id })
}

/// The server's [`Control`], for agents; weak, as the session manager that holds it is the
/// server's backend.
struct AgentControl<B>(Weak<Shared<B>>);

impl<B: Backend> AgentControl<B> {
    fn shared(&self) -> Result<Arc<Shared<B>>, ErrorInfo> {
        self.0.upgrade().ok_or_else(|| ErrorInfo {
            code: ErrorCode::Internal,
            message: "the daemon is shutting down".to_owned(),
        })
    }
}

impl<B: Backend> Control for AgentControl<B> {
    fn overview(&self) -> ControlFuture<Overview> {
        let shared = self.shared();
        Box::pin(async move {
            let shared = shared?;
            let sessions = shared.backend.sessions().await.map_err(|err| ErrorInfo {
                code: ErrorCode::Internal,
                message: format!("{err:#}"),
            })?;
            Ok(Overview {
                sessions,
                projects: shared.fanout.projects(),
                accounts: shared.backend.accounts(),
            })
        })
    }

    fn command(
        &self,
        session_id: SessionId,
        user_id: UserId,
        command: CommandBody,
    ) -> ControlFuture<CommandResult> {
        let shared = self.shared();
        Box::pin(async move {
            let shared = shared?;
            let connection = matches!(
                command,
                CommandBody::OpenTerminal { .. }
                    | CommandBody::AttachTerminal { .. }
                    | CommandBody::DetachTerminal { .. }
                    | CommandBody::ResizeTerminal { .. }
                    | CommandBody::TerminalInput { .. }
                    | CommandBody::AddAccount { .. }
                    | CommandBody::LogInAccount { .. }
                    | CommandBody::InstallProvider { .. }
                    | CommandBody::StartProviderLogin { .. }
                    | CommandBody::CompleteProviderLogin { .. }
                    | CommandBody::CancelProviderLogin { .. }
                    | CommandBody::SetProviderLogin { .. }
                    | CommandBody::RemoveProviderLogin { .. }
            );
            // A bot's allowlist grants people access, as a pairing code does, and a bot's
            // memory is its owners', which its own sessions keep with `remember` and `forget`
            // only. An update restarts the daemon, ending the turn that asked for it. Web
            // artifact settings decide what the hub publishes to anyone with a link.
            let pairing = matches!(
                command,
                CommandBody::RevokeDevice { .. }
                    | CommandBody::PasskeyChallenge
                    | CommandBody::ListPeople
                    | CommandBody::Invite { .. }
                    | CommandBody::SetPersonRole { .. }
                    | CommandBody::RevokePerson { .. }
                    | CommandBody::InspectBrowserLogin { .. }
                    | CommandBody::ApproveBrowserLogin { .. }
                    | CommandBody::ListBrowserSessions
                    | CommandBody::RevokeBrowserSession { .. }
                    | CommandBody::ApproveLogin { .. }
                    | CommandBody::AddPasskey { .. }
                    | CommandBody::RemovePasskey { .. }
                    | CommandBody::ClaimUsers { .. }
                    | CommandBody::DecideLeftover { .. }
                    | CommandBody::MergePerson { .. }
                    | CommandBody::ApproveAction { .. }
                    | CommandBody::RefuseAction { .. }
                    | CommandBody::PairHubHost { .. }
                    | CommandBody::InstallHub
                    | CommandBody::PutBot { .. }
                    | CommandBody::RemoveBot { .. }
                    | CommandBody::GetBotMemory { .. }
                    | CommandBody::SetBotFact { .. }
                    | CommandBody::DeleteBotFact { .. }
                    | CommandBody::ClearBotMemory { .. }
                    | CommandBody::UpdateDaemon { .. }
                    | CommandBody::SetWebArtifacts { .. }
                    | CommandBody::CheckWebArtifacts { .. }
                    | CommandBody::UnpublishArtifact { .. }
            );
            // An agent never sees a secret's value: not one it would put, nor one an agent's
            // `store_secret` read.
            let secret = matches!(
                command,
                CommandBody::PutSecret { .. }
                    | CommandBody::GetSecretToStore { .. }
                    | CommandBody::ConfirmSecretStored { .. }
            );
            if secret {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "an agent never handles a secret's value: store a file's contents \
                              with store_secret, which an owner allows in a herder app, or ask \
                              the user to supply the value with request_secret"
                        .to_owned(),
                });
            }
            if connection || pairing {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "terminals, logins, installs, pairing codes, users, people, \
                              bots, updates and web artifact settings are never run for an \
                              agent; ask the user to do this in a herder app"
                        .to_owned(),
                });
            }
            let (user_id, role) = shared.sender(user_id, &session_id).await?;
            if command.fresh_assertion().is_some() && shared.auth.person_of(&user_id).is_some() {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "this needs the Face ID of the person the agent acts for; ask them \
                              to do it in a herder app"
                        .to_owned(),
                });
            }
            auth::authorize(role, &command)?;
            let command_id = CommandId::new(ulid::Ulid::generate().to_string());
            shared.run(&user_id, &command_id, command).await
        })
    }

    fn schedule(
        &self,
        session_id: SessionId,
        user_id: UserId,
        command: ScheduleCommandBody,
    ) -> ControlFuture<CommandResult> {
        let shared = self.shared();
        Box::pin(async move {
            let shared = shared?;
            let (user_id, role) = shared.sender(user_id, &session_id).await?;
            auth::authorize(role, &command.clone().into())?;
            let Some(person) = shared.auth.person_of(&user_id) else {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "the user you act for has not signed in with a passkey on this \
                              machine, so the hub does not know them; ask them to sign in in \
                              a herder app"
                        .to_owned(),
                });
            };
            match shared.link.get() {
                Some(link) => link.schedule(person, command).await,
                None => Err(crate::hub::no_hub()),
            }
        })
    }

    fn personal_agent(
        &self,
        session_id: SessionId,
        user_id: UserId,
        command: herder_protocol::PersonalAgentCommandBody,
    ) -> ControlFuture<CommandResult> {
        let shared = self.shared();
        Box::pin(async move {
            let shared = shared?;
            let (user_id, role) = shared.sender(user_id, &session_id).await?;
            auth::authorize(role, &command.clone().into())?;
            let Some(person) = shared.auth.person_of(&user_id) else {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "your person has not signed in with a passkey on this machine, so \
                              the hub does not know them"
                        .to_owned(),
                });
            };
            match shared.link.get() {
                Some(link) => link.personal_agent(person, command).await,
                None => Err(crate::hub::no_hub()),
            }
        })
    }
}

impl<B: Backend> Server<B> {
    /// A server for `backend` and `terminals`, adding accounts through `logins`, whose events
    /// reach clients through `fanout`; `auth` decides who may connect.
    pub fn new(
        tls: Tls,
        auth: Arc<Auth>,
        fanout: Arc<Fanout>,
        backend: B,
        terminals: Terminals,
        logins: Logins,
        host: Host,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                tls,
                auth,
                fanout,
                backend,
                terminals,
                logins,
                commands: Commands::default(),
                host,
                link: OnceLock::new(),
                listen: OnceLock::new(),
                settings: OnceLock::new(),
                bots: OnceLock::new(),
                relay_tokens: OnceLock::new(),
                host_challenges: OnceLock::new(),
                browsers: OnceLock::new(),
                gateway: OnceLock::new(),
                providers: OnceLock::new(),
                approvals: Approvals::new(APPROVAL_TTL),
                gates: tunnel::Gates::new(),
            }),
        }
    }

    /// The commands this server runs for clients, for agents to run through MCP.
    pub fn control(&self) -> Arc<dyn Control> {
        Arc::new(AgentControl(Arc::downgrade(&self.shared)))
    }

    /// Answers install and the providers list with `providers`; once per server.
    pub fn manage_providers(&self, providers: Providers) -> anyhow::Result<()> {
        self.shared
            .providers
            .set(Arc::new(providers))
            .map_err(|_| anyhow::anyhow!("the providers are managed already"))
    }

    /// Answers the settings commands with `settings`; once per server.
    pub fn manage_settings(&self, settings: Arc<Settings>) -> anyhow::Result<()> {
        self.shared
            .settings
            .set(settings)
            .map_err(|_| anyhow::anyhow!("the settings are managed already"))
    }

    /// Answers the bot commands with `bots`; once per server.
    pub fn manage_bots(&self, bots: Arc<Bots>) -> anyhow::Result<()> {
        self.shared
            .bots
            .set(bots)
            .map_err(|_| anyhow::anyhow!("the bots are managed already"))
    }

    /// Answers `get_relay_token` with `tokens`; once per server, on a hub.
    pub(crate) fn issue_relay_tokens(&self, tokens: RelayTokens) -> anyhow::Result<()> {
        self.shared
            .relay_tokens
            .set(tokens)
            .map_err(|_| anyhow::anyhow!("the relay's tokens are issued already"))
    }

    /// Carries the sign-in challenges `challenges` gives, of the hosts a hub relays, in the
    /// sign-in challenge of each device signing in to it; once per server, on a hub.
    pub(crate) fn carry_host_challenges(&self, challenges: HostChallenges) -> anyhow::Result<()> {
        self.shared
            .host_challenges
            .set(challenges)
            .map_err(|_| anyhow::anyhow!("the hosts' challenges are carried already"))
    }

    /// Answers the browser sign-in commands with `browsers`; once per server, on a hub with
    /// a web hostname.
    pub(crate) fn sign_in_browsers(&self, browsers: Arc<BrowserLogins>) -> anyhow::Result<()> {
        self.shared
            .browsers
            .set(browsers)
            .map_err(|_| anyhow::anyhow!("the browser sign-ins are kept already"))
    }

    /// What serves the clients that reach this host through its hub, each on the relay
    /// stream given, until `shutdown`.
    pub fn relayed(&self, shutdown: CancellationToken) -> Relayed {
        let shared = Arc::clone(&self.shared);
        let card = Arc::clone(&self.shared);
        let minting = Arc::clone(&self.shared);
        Relayed {
            serve: Arc::new(move |stream, peer, device| {
                let (shared, cancel) = (Arc::clone(&shared), shutdown.child_token());
                tokio::spawn(async move {
                    conn::run_relayed(stream, peer, &device, shared, cancel).await;
                });
            }),
            card: Arc::new(move || {
                (
                    card.tls.fingerprint().to_owned(),
                    card.advertised().unwrap_or_default(),
                )
            }),
            challenge: Arc::new(move |device| {
                let binding = Binding {
                    daemon: minting.tls.fingerprint(),
                    device: &device.to_ascii_lowercase(),
                };
                minting
                    .auth
                    .challenge(binding)
                    .map_err(|err| {
                        tracing::warn!("cannot mint a sign-in challenge: {}", err.message)
                    })
                    .ok()
            }),
        }
    }

    /// Answers the hub link commands with `link`; once per server.
    pub fn link_hub(&self, link: Arc<Link>) -> anyhow::Result<()> {
        self.shared
            .link
            .set(link)
            .map_err(|_| anyhow::anyhow!("the hub is linked already"))
    }

    /// Is the gateway of the clients on this machine, through its WireGuard `tunnels` and the
    /// hub it is linked to ([`gateway`]); once per server.
    pub fn serve_gateway(
        &self,
        tunnels: Arc<herder_client_core::wireguard::Tunnels>,
    ) -> anyhow::Result<()> {
        self.shared
            .gateway
            .set(tunnels)
            .map_err(|_| anyhow::anyhow!("the server is a gateway already"))
    }

    /// Takes `listen` for the addresses clients reach the server on; [`Server::run`] does it
    /// itself, the hub, which accepts connections for the server, before it serves one.
    pub(crate) fn listening_on(&self, listen: Vec<SocketAddr>) {
        let _ = self.shared.listen.set(listen);
    }

    /// Serves one client whose handshakes are done and whose first text frame, `first`, was
    /// already read: for the hub, whose port takes hosts and clients alike. `pass` counts it
    /// until it authenticated. The caller runs the fanout's flusher.
    pub(crate) async fn serve(
        &self,
        ws: Ws,
        device: String,
        first: String,
        pass: tunnel::Pass,
        peer: SocketAddr,
        cancel: CancellationToken,
    ) {
        let shared = Arc::clone(&self.shared);
        conn::serve(ws, device, Some(first), pass, peer, shared, cancel).await;
    }

    /// Accepts connections on every one of `listeners` until `shutdown`, which also closes
    /// every connection.
    pub async fn run(self, listeners: Vec<TcpListener>, shutdown: CancellationToken) {
        self.run_tunneled(listeners, None, shutdown).await;
    }

    /// [`Server::run`], also accepting connections `cloudflared` delivers on `tunnel`.
    pub async fn run_tunneled(
        self,
        listeners: Vec<TcpListener>,
        tunnel: Option<TcpListener>,
        shutdown: CancellationToken,
    ) {
        match listen::local_addrs(&listeners) {
            Ok(listen) => self.listening_on(listen),
            Err(err) => warn!("cannot tell the addresses the server listens on: {err}"),
        }
        let fanout = Arc::clone(&self.shared.fanout);
        let flusher = tokio::spawn({
            let shutdown = shutdown.clone();
            async move { fanout.run_flusher(shutdown).await }
        });
        let mut acceptor = listen::Acceptor::default();
        loop {
            let (accepted, tunneled) = tokio::select! {
                () = shutdown.cancelled() => break,
                accepted = acceptor.accept(&listeners) => (accepted, false),
                accepted = listen::accept_tunneled(tunnel.as_ref()) => (accepted, true),
            };
            match accepted {
                Ok((stream, peer)) => {
                    debug!(%peer, tunneled, "connection accepted");
                    let shared = Arc::clone(&self.shared);
                    tokio::spawn(conn::run(
                        stream,
                        peer,
                        tunneled,
                        shared,
                        shutdown.child_token(),
                    ));
                }
                Err(err) => {
                    // Usually out of file descriptors; back off instead of spinning.
                    warn!("cannot accept a connection: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        let _ = flusher.await;
    }
}
