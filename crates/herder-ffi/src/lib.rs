//! UniFFI bindings of `herder-client-core`, for the Swift apps.
//!
//! The objects wrap their client-core counterparts one to one, and the records and enums are
//! the client-core and protocol types themselves, declared to UniFFI in [`types`]. `API.md`
//! of `herder-client-core` is the contract; this crate adds only what a foreign language
//! needs on top of it:
//!
//! - The async runtime. [`Client::open`] starts a tokio runtime that the client and its
//!   streams run on, whatever executor the foreign side polls their futures from. Dropping a
//!   pending future (cancelling a Swift `Task` or a Kotlin coroutine) aborts the call.
//! - [`HerderError`], client-core's `Error` under a name and with field names that do not
//!   clash with Swift's `Error` or Kotlin's `Throwable.message`.
//! - [`parse_fleet_link`] and [`fleet_link_to_string`], `FleetLink`'s `FromStr` and
//!   `Display`, which UniFFI cannot export as trait impls on a record; likewise
//!   [`parse_login_uri`], [`login_uri_to_string`], [`parse_own_uri`] and [`own_uri_to_string`].
//! - [`image_media_types`], [`max_image_bytes`], [`max_file_bytes`], [`max_file_name_bytes`]
//!   and [`max_prompt_attachment_bytes`], the protocol's limits on a prompt's images and files,
//!   which UniFFI cannot export as constants.

mod types;

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use herder_client_core as client_core;
use herder_client_core::{
    FleetLink, GatewayState, LoginUri, Machine, NewAccount, OwnUri, RouteChoice, RouteKind,
    SessionUpdate, TerminalEvent, WireGuardTunnel,
};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, ErrorInfo, HostId, PasskeyAssertion, PasskeyChallenge,
    PasskeyCreation, PushRegistration, SessionId, SignIn, SignInRefusal, TerminalId,
};
use tokio::runtime::{Handle, Runtime};
use tokio_util::task::AbortOnDropHandle;

uniffi::setup_scaffolding!();

/// Why a client call failed; client-core's `Error`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum HerderError {
    /// The link is not a valid `herder://` link of its kind.
    #[error("{detail}")]
    InvalidLink {
        /// What is wrong with it.
        detail: String,
    },
    /// No paired machine has this host id.
    #[error("no paired machine {host_id}")]
    UnknownMachine {
        /// The host id asked for.
        host_id: HostId,
    },
    /// The daemon refused the command; nothing changed.
    #[error("{}", .info.message)]
    Rejected {
        /// The daemon's error; `info.code` says why.
        info: ErrorInfo,
    },
    /// The machine refused a sign-in by passkey and says why; its error is `forbidden`.
    #[error("{detail}")]
    SignInRefused {
        /// Why: another passkey it knows the person by, an unknown person, or no user
        /// verification.
        refusal: SignInRefusal,
        /// The machine's words for it.
        detail: String,
    },
    /// No address of the machine answered.
    #[error("no address answered: {detail}")]
    Unreachable {
        /// Why each address did not answer.
        detail: String,
    },
    /// Something on this device failed: the profile file, a device key, or the runtime.
    #[error("{detail}")]
    Local {
        /// What failed.
        detail: String,
    },
    /// The client stopped before the call finished.
    #[error("the client stopped")]
    Closed,
    /// The client shows a demo ([`Client::open_demo`]): nothing is sent.
    #[error("This is a demo; nothing is sent.")]
    Demo,
}

impl From<client_core::Error> for HerderError {
    fn from(error: client_core::Error) -> Self {
        match error {
            client_core::Error::InvalidLink { message } => Self::InvalidLink { detail: message },
            client_core::Error::UnknownMachine { host_id } => Self::UnknownMachine { host_id },
            client_core::Error::Rejected { info } => Self::Rejected { info },
            client_core::Error::SignInRefused { refusal, message } => Self::SignInRefused {
                refusal,
                detail: message,
            },
            client_core::Error::Unreachable { message } => Self::Unreachable { detail: message },
            client_core::Error::Local { message } => Self::Local { detail: message },
            client_core::Error::Closed => Self::Closed,
            client_core::Error::Demo => Self::Demo,
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for HerderError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Local {
            detail: format!("the app's passkey callback failed: {}", error.reason),
        }
    }
}

/// Signs passkey challenges for the person a client acts as: the app's passkey API, asking
/// for Face ID. Pass one to [`Client::open_with_passkey`]; client-core's `Authenticator`.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait PasskeyAuthenticator: Send + Sync {
    /// Signs `challenge`, which the machine `host_id` minted, asking the user; throws when
    /// they cancel, which fails the command that needed it.
    async fn assert(
        &self,
        host_id: HostId,
        challenge: PasskeyChallenge,
    ) -> Result<PasskeyAssertion, HerderError>;
}

/// The app's [`PasskeyAuthenticator`] as client-core's `Authenticator`.
struct Authenticator(Arc<dyn PasskeyAuthenticator>);

impl client_core::Authenticator for Authenticator {
    fn assert(&self, host_id: HostId, challenge: PasskeyChallenge) -> client_core::Assertion {
        let app = Arc::clone(&self.0);
        Box::pin(async move {
            app.assert(host_id, challenge)
                .await
                .map_err(|error| client_core::Error::Local {
                    message: error.to_string(),
                })
        })
    }
}

impl Client {
    /// Starts the client's runtime, and the client `open` makes within it.
    fn start(
        open: impl FnOnce() -> Result<client_core::Client, client_core::Error>,
    ) -> Result<Arc<Self>, HerderError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("herder")
            .enable_all()
            .build()
            .map_err(|error| HerderError::Local {
                detail: format!("cannot start the async runtime: {error}"),
            })?;
        let inner = {
            let _entered = runtime.enter();
            open()?
        };
        Ok(Arc::new(Self {
            inner,
            handle: runtime.handle().clone(),
            _runtime: ClientRuntime(Some(runtime)),
        }))
    }
}

/// The version of client-core's API these bindings wrap, `CLIENT_API_VERSION`.
#[uniffi::export]
pub fn client_api_version() -> u32 {
    client_core::CLIENT_API_VERSION
}

/// Turns sharing diagnostics on, with `Some`, or off, with `None`, for the whole process,
/// as the app's one switch says; off until an app turns it on.
#[uniffi::export]
pub fn set_diagnostics(diagnostics: Option<client_core::Diagnostics>) {
    // The client core's spans reach Sentry through this subscriber: the apps install no
    // other. Installed once, on the first call, which every launch makes.
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber = tracing_subscriber::registry()
            .with(herder_telemetry::layer())
            .with(app_log());
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
    client_core::set_diagnostics(diagnostics);
}

/// The app's own log on a Mac, `~/Library/Logs/herder/app.log` beside the daemon's, for the
/// owner to `tail`: how each connection went, route by route, and whether it went through
/// this Mac's herder. Whatever the diagnostics switch says, it stays on the Mac. A log grown
/// over 10 MB starts afresh at launch, the one before kept as `app.log.1`.
#[cfg(target_os = "macos")]
fn app_log<S>() -> Option<impl tracing_subscriber::Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
{
    use tracing_subscriber::Layer as _;
    const MAX: u64 = 10 * 1024 * 1024;
    let dir = std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs/herder");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("app.log");
    if std::fs::metadata(&path).is_ok_and(|log| log.len() > MAX) {
        let _ = std::fs::rename(&path, dir.join("app.log.1"));
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    Some(
        tracing_subscriber::fmt::layer()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .with_filter(tracing_subscriber::EnvFilter::new(
                "warn,herder_client_core=info,herder_ffi=info,herder_wireguard=info",
            )),
    )
}

/// Elsewhere the app keeps no log file of its own.
#[cfg(not(target_os = "macos"))]
fn app_log() -> Option<tracing_subscriber::layer::Identity> {
    None
}

/// Most turns a host may be set to run at once, `herder_protocol::MAX_TURNS_LIMIT`.
#[uniffi::export]
pub fn max_turns_limit() -> u32 {
    herder_protocol::MAX_TURNS_LIMIT
}

/// The media types a prompt's image may have, `herder_protocol::IMAGE_MEDIA_TYPES`.
#[uniffi::export]
pub fn image_media_types() -> Vec<String> {
    herder_protocol::IMAGE_MEDIA_TYPES
        .iter()
        .map(|media_type| (*media_type).to_owned())
        .collect()
}

/// The most bytes one image of a prompt may have, `herder_protocol::MAX_IMAGE_BYTES`.
#[uniffi::export]
pub fn max_image_bytes() -> u64 {
    herder_protocol::MAX_IMAGE_BYTES as u64
}

/// The most bytes one file of a prompt may have, `herder_protocol::MAX_FILE_BYTES`.
#[uniffi::export]
pub fn max_file_bytes() -> u64 {
    herder_protocol::MAX_FILE_BYTES as u64
}

/// The most bytes the name of a prompt's file may have, `herder_protocol::MAX_FILE_NAME_BYTES`.
#[uniffi::export]
pub fn max_file_name_bytes() -> u64 {
    herder_protocol::MAX_FILE_NAME_BYTES as u64
}

/// The most bytes all images and files of one prompt may have together,
/// `herder_protocol::MAX_PROMPT_ATTACHMENT_BYTES`.
#[uniffi::export]
pub fn max_prompt_attachment_bytes() -> u64 {
    herder_protocol::MAX_PROMPT_ATTACHMENT_BYTES as u64
}

/// The most bytes a project's icon may have, `herder_protocol::MAX_PROJECT_ICON_BYTES`.
#[uniffi::export]
pub fn max_project_icon_bytes() -> u64 {
    herder_protocol::MAX_PROJECT_ICON_BYTES as u64
}

/// The most bytes a bot's instructions may have, `herder_protocol::MAX_BOT_INSTRUCTIONS_BYTES`.
#[uniffi::export]
pub fn max_bot_instructions_bytes() -> u64 {
    herder_protocol::MAX_BOT_INSTRUCTIONS_BYTES as u64
}

/// The most facts a bot's memory holds, `herder_protocol::MAX_BOT_FACTS`.
#[uniffi::export]
pub fn max_bot_facts() -> u64 {
    herder_protocol::MAX_BOT_FACTS as u64
}

/// The most characters one fact of a bot's memory may have, `herder_protocol::MAX_BOT_FACT_CHARS`.
#[uniffi::export]
pub fn max_bot_fact_chars() -> u64 {
    herder_protocol::MAX_BOT_FACT_CHARS as u64
}

/// Parses a `herder://fleet` link, which another device of yours shares, to sign in to each
/// of its machines with your passkey.
#[uniffi::export]
pub fn parse_fleet_link(link: String) -> Result<FleetLink, HerderError> {
    Ok(link.parse::<FleetLink>()?)
}

/// What carries a connection to `address`, one of a machine's addresses, for naming the
/// route.
#[uniffi::export]
pub fn route_kind(address: String) -> RouteKind {
    client_core::route_kind(address)
}

/// Formats a fleet link as `herder://fleet?…`, for a QR code.
#[uniffi::export]
pub fn fleet_link_to_string(link: FleetLink) -> String {
    link.to_string()
}

/// Parses a `herder://login` link, which `herder login` shows for an app to approve.
#[uniffi::export]
pub fn parse_login_uri(link: String) -> Result<LoginUri, HerderError> {
    Ok(link.parse::<LoginUri>()?)
}

/// Formats a login link as `herder://login?…`.
#[uniffi::export]
pub fn login_uri_to_string(uri: LoginUri) -> String {
    uri.to_string()
}

/// Parses a `herder://own` link, which a fresh machine shows for its first owner.
#[uniffi::export]
pub fn parse_own_uri(link: String) -> Result<OwnUri, HerderError> {
    Ok(link.parse::<OwnUri>()?)
}

/// Formats a claim link as `herder://own?…`.
#[uniffi::export]
pub fn own_uri_to_string(uri: OwnUri) -> String {
    uri.to_string()
}

/// Runs `call` on the client's runtime and waits for it; `None` once the runtime is gone.
/// Dropping the returned future aborts the call.
async fn on<T: Send + 'static>(
    runtime: &Handle,
    call: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    match AbortOnDropHandle::new(runtime.spawn(call)).await {
        Ok(value) => Some(value),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => None,
    }
}

/// [`on`] for calls that fail with an error.
async fn call<T: Send + 'static>(
    runtime: &Handle,
    call: impl Future<Output = Result<T, client_core::Error>> + Send + 'static,
) -> Result<T, HerderError> {
    on(runtime, call)
        .await
        .ok_or(HerderError::Closed)?
        .map_err(HerderError::from)
}

/// The tokio runtime of one [`Client`], shut down without waiting when the client goes.
struct ClientRuntime(Option<Runtime>);

impl Drop for ClientRuntime {
    fn drop(&mut self) {
        // Unlike dropping it, this does not panic if a foreign callback releases the last
        // reference to the client from inside a runtime thread.
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// The client: paired machines and one connection supervisor per machine.
#[derive(uniffi::Object)]
pub struct Client {
    inner: client_core::Client,
    handle: Handle,
    // Declared last so the client stops before its runtime does.
    _runtime: ClientRuntime,
}

#[uniffi::export]
impl Client {
    /// Opens the profile in `config_dir` and starts connecting to every saved machine;
    /// `client` names the client in daemon logs.
    #[uniffi::constructor]
    pub fn open(config_dir: String, client: String) -> Result<Arc<Self>, HerderError> {
        Self::start(|| client_core::Client::open(config_dir, client))
    }

    /// Opens the profile as [`Client::open`] does, for an app that signs passkey assertions
    /// with `authenticator`: terminal and secret commands that need one ask it, and the
    /// machines list what the person's devices without a passkey ask to approve.
    #[uniffi::constructor]
    pub fn open_with_passkey(
        config_dir: String,
        client: String,
        authenticator: Arc<dyn PasskeyAuthenticator>,
    ) -> Result<Arc<Self>, HerderError> {
        let authenticator = Arc::new(Authenticator(authenticator));
        Self::start(|| client_core::Client::open_with_passkey(config_dir, client, authenticator))
    }

    /// Opens `demo`, the JSON of a recorded fleet (`fake_daemon --record-demo`), with no
    /// profile and no connection: its machines show as connected with what was recorded,
    /// and anything that would reach a daemon fails with [`HerderError::Demo`].
    #[uniffi::constructor]
    pub fn open_demo(demo: String) -> Result<Arc<Self>, HerderError> {
        let demo = serde_json::from_str(&demo).map_err(|error| client_core::Error::Local {
            message: format!("the demo is not one: {error}"),
        })?;
        Self::start(|| Ok(client_core::Client::open_demo(demo)))
    }

    /// Approves `request_id`, one of a machine's `approvals`, asking the authenticator for an
    /// assertion: the device that asked does what it asked, once.
    pub async fn approve_action(
        &self,
        host_id: HostId,
        request_id: String,
    ) -> Result<(), HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move {
            client.approve_action(host_id, request_id).await
        })
        .await
    }

    /// Refuses `request_id`, one of a machine's `approvals`.
    pub async fn refuse_action(
        &self,
        host_id: HostId,
        request_id: String,
    ) -> Result<(), HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move {
            client.refuse_action(host_id, request_id).await
        })
        .await
    }

    /// Every paired machine, in pairing order.
    pub fn machines(&self) -> Vec<Machine> {
        self.inner.machines()
    }

    /// Notifications that `machines()` changed.
    pub fn changes(&self) -> Arc<Changes> {
        Arc::new(Changes {
            inner: Arc::new(self.inner.changes()),
            handle: self.handle.clone(),
        })
    }

    /// The `herder://fleet` link of this device's machines and of you, with your passkeys,
    /// for another device of yours to sign in to each with one of them. Fails while no
    /// machine is saved and while no connected machine knows this device as a person.
    pub async fn share(&self) -> Result<FleetLink, HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move { client.share().await }).await
    }

    /// Connects to the machine at `hosts` with certificate `fingerprint` under a new device
    /// key, to sign in as a person with one of the passkeys `passkeys` (credential ids, as a
    /// fleet link's person names them; empty for any); finish with
    /// [`PendingSignIn::finish`].
    pub async fn sign_in(
        &self,
        hosts: Vec<String>,
        fingerprint: String,
        passkeys: Vec<String>,
    ) -> Result<Arc<PendingSignIn>, HerderError> {
        let client = self.inner.clone();
        let inner = call(&self.handle, async move {
            client.sign_in(hosts, fingerprint, passkeys).await
        })
        .await?;
        Ok(Arc::new(PendingSignIn {
            inner: Arc::new(inner),
            handle: self.handle.clone(),
        }))
    }

    /// [`Client::sign_in`] to `machine` of a fleet link, also through the routes the link
    /// gives it: through the hub, once signed in to it, and through the hub's sign-in pass, for
    /// the hub. Sign in to the hub first.
    pub async fn sign_in_shared(
        &self,
        machine: client_core::FleetMachine,
        passkeys: Vec<String>,
    ) -> Result<Arc<PendingSignIn>, HerderError> {
        let client = self.inner.clone();
        let inner = call(&self.handle, async move {
            client.sign_in_shared(machine, passkeys).await
        })
        .await?;
        Ok(Arc::new(PendingSignIn {
            inner: Arc::new(inner),
            handle: self.handle.clone(),
        }))
    }

    /// Shows a machine as `name` on this device.
    pub fn rename(&self, host_id: HostId, name: String) -> Result<(), HerderError> {
        Ok(self.inner.rename(host_id, name)?)
    }

    /// Connects to a machine at `addresses`, in this order of preference, from now on.
    pub fn set_addresses(
        &self,
        host_id: HostId,
        addresses: Vec<String>,
    ) -> Result<(), HerderError> {
        Ok(self.inner.set_addresses(host_id, addresses)?)
    }

    /// Sends `headers` on the WebSocket upgrade of `address`, one of the machine's tunnel
    /// URLs, for a proxy in front of it; none removes them. Kept on this device only.
    pub fn set_address_headers(
        &self,
        host_id: HostId,
        address: String,
        headers: HashMap<String, String>,
    ) -> Result<(), HerderError> {
        Ok(self.inner.set_address_headers(host_id, address, headers)?)
    }

    /// Starts signing in with a browser to the login proxy in front of `address`, one of the
    /// machine's tunnel URLs, such as Cloudflare Access: open [`FrontDoorSignIn::url`] in an
    /// `ASWebAuthenticationSession`, and close it once [`FrontDoorSignIn::finish`] returns.
    pub async fn begin_front_door_sign_in(
        &self,
        host_id: HostId,
        address: String,
    ) -> Result<Arc<FrontDoorSignIn>, HerderError> {
        let client = self.inner.clone();
        let inner = call(&self.handle, async move {
            client.begin_front_door_sign_in(host_id, address).await
        })
        .await?;
        Ok(Arc::new(FrontDoorSignIn {
            inner: Arc::new(inner),
            handle: self.handle.clone(),
        }))
    }

    /// Pins one of a machine's addresses (the only one dialled), disables it (never
    /// dialled), or puts it back in the race.
    pub fn set_route(
        &self,
        host_id: HostId,
        address: String,
        choice: RouteChoice,
    ) -> Result<(), HerderError> {
        Ok(self.inner.set_route(host_id, address, choice)?)
    }

    /// Imports a WireGuard config (a `.conf` file's text or its QR code's) as the tunnel
    /// `name`, for herder's own connections only.
    pub fn import_wireguard(
        &self,
        name: String,
        config: String,
    ) -> Result<WireGuardTunnel, HerderError> {
        Ok(self.inner.import_wireguard(name, config)?)
    }

    /// The WireGuard tunnels herder's connections may run through.
    pub fn wireguard_tunnels(&self) -> Result<Vec<WireGuardTunnel>, HerderError> {
        Ok(self.inner.wireguard_tunnels()?)
    }

    /// How connections to other machines leave this device: through the herder daemon that
    /// runs on it, directly where none runs, or directly while it does not answer.
    pub fn gateway(&self) -> GatewayState {
        self.inner.gateway()
    }

    /// Removes an imported WireGuard tunnel and its key.
    pub fn remove_wireguard(&self, id: String) -> Result<(), HerderError> {
        Ok(self.inner.remove_wireguard(id)?)
    }

    /// Has every hub this device is signed in to push its notifications to `registration`,
    /// or stop with `None`; kept in memory only, so set it on every launch.
    pub async fn set_push(
        &self,
        registration: Option<PushRegistration>,
    ) -> Result<(), HerderError> {
        let client = self.inner.clone();
        call(
            &self.handle,
            async move { client.set_push(registration).await },
        )
        .await
    }

    /// Drops a machine's connection and connects again at once, racing its addresses in
    /// order: the address the new connection uses.
    pub async fn reconnect(&self, host_id: HostId) -> Result<String, HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move { client.reconnect(host_id).await }).await
    }

    /// Unpairs a machine on this device.
    pub fn forget(&self, host_id: HostId) -> Result<(), HerderError> {
        Ok(self.inner.forget(host_id)?)
    }

    /// Lets a hub's list add a forgotten machine back, once it trusts this device again.
    pub fn unforget(&self, host_id: HostId) -> Result<(), HerderError> {
        Ok(self.inner.unforget(host_id)?)
    }

    /// Waits until a machine is connected and has sent everything owed for what was sent
    /// before.
    pub async fn synced(&self, host_id: HostId) -> Result<(), HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move { client.synced(host_id).await }).await
    }

    /// The app went to the background: saves the offline cache, blocking on the file system,
    /// and stops retrying lost connections until `wake()`.
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// The app is in the foreground: reconnects every disconnected machine now and probes
    /// every connected one, replacing a dead connection.
    pub fn wake(&self) {
        self.inner.wake();
    }

    /// Says which sessions of a machine the app shows now, replacing what it said before;
    /// empty when it shows none. After a reconnect they catch up first.
    pub fn show_sessions(
        &self,
        host_id: HostId,
        session_ids: Vec<SessionId>,
    ) -> Result<(), HerderError> {
        Ok(self.inner.show_sessions(host_id, session_ids)?)
    }

    /// Streams a session, cached state first, across reconnects.
    pub fn subscribe_session(
        &self,
        host_id: HostId,
        session_id: SessionId,
    ) -> Result<Arc<SessionSubscription>, HerderError> {
        Ok(Arc::new(SessionSubscription {
            inner: Arc::new(self.inner.subscribe_session(host_id, session_id)?),
            handle: self.handle.clone(),
        }))
    }

    /// Sends a command and waits for the answer; resent with the same id after a reconnect.
    pub async fn send(
        &self,
        host_id: HostId,
        command: CommandBody,
    ) -> Result<CommandResult, HerderError> {
        let client = self.inner.clone();
        call(
            &self.handle,
            async move { client.send(host_id, command).await },
        )
        .await
    }

    /// `send` under the app's span: `trace` is its W3C `traceparent`, which goes to the daemon
    /// only while the process shares diagnostics.
    pub async fn send_traced(
        &self,
        host_id: HostId,
        command: CommandBody,
        trace: String,
    ) -> Result<CommandResult, HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move {
            client.send_traced(host_id, command, trace).await
        })
        .await
    }

    /// Forks a session `source` lists onto `destination`: from its own journal there, else
    /// relayed from the session's machine while it is connected, else from the destination's
    /// hub; owners of `destination` only. Answers `session_forked`.
    pub async fn fork_session(
        &self,
        source: HostId,
        session_id: SessionId,
        destination: HostId,
        account_id: Option<AccountId>,
    ) -> Result<CommandResult, HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move {
            client
                .fork_session(source, session_id, destination, account_id)
                .await
        })
        .await
    }

    /// Opens a shell in a session's worktree; owners only.
    pub async fn open_terminal(
        &self,
        host_id: HostId,
        session_id: SessionId,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<TerminalStream>, HerderError> {
        let client = self.inner.clone();
        let stream = call(&self.handle, async move {
            client.open_terminal(host_id, session_id, cols, rows).await
        })
        .await?;
        Ok(self.terminal(stream))
    }

    /// Runs a provider login in a login terminal; owners only.
    pub async fn add_account(
        &self,
        host_id: HostId,
        account: NewAccount,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<TerminalStream>, HerderError> {
        let client = self.inner.clone();
        let stream = call(&self.handle, async move {
            client.add_account(host_id, account, cols, rows).await
        })
        .await?;
        Ok(self.terminal(stream))
    }

    /// Installs or updates a provider's CLI in a terminal; owners only.
    pub async fn install_provider(
        &self,
        host_id: HostId,
        provider: herder_protocol::Provider,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<TerminalStream>, HerderError> {
        let client = self.inner.clone();
        let stream = call(&self.handle, async move {
            client.install_provider(host_id, provider, cols, rows).await
        })
        .await?;
        Ok(self.terminal(stream))
    }

    /// Closes a terminal, streamed or not, hanging up its program; a login not yet logged in
    /// adds no account. Owners only.
    pub async fn close_terminal(
        &self,
        host_id: HostId,
        terminal_id: TerminalId,
    ) -> Result<(), HerderError> {
        let client = self.inner.clone();
        call(&self.handle, async move {
            client.close_terminal(host_id, terminal_id).await
        })
        .await
    }

    /// Logs an existing account in again in a login terminal; owners only.
    pub async fn log_in_account(
        &self,
        host_id: HostId,
        account_id: AccountId,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<TerminalStream>, HerderError> {
        let client = self.inner.clone();
        let stream = call(&self.handle, async move {
            client.log_in_account(host_id, account_id, cols, rows).await
        })
        .await?;
        Ok(self.terminal(stream))
    }

    /// Attaches to an open terminal; owners only, one stream per terminal per client.
    pub async fn attach_terminal(
        &self,
        host_id: HostId,
        terminal_id: TerminalId,
    ) -> Result<Arc<TerminalStream>, HerderError> {
        let client = self.inner.clone();
        let stream = call(&self.handle, async move {
            client.attach_terminal(host_id, terminal_id).await
        })
        .await?;
        Ok(self.terminal(stream))
    }
}

impl Client {
    fn terminal(&self, stream: client_core::TerminalStream) -> Arc<TerminalStream> {
        Arc::new(TerminalStream {
            inner: Arc::new(stream),
            handle: self.handle.clone(),
        })
    }
}

/// Notifications that a client's machines changed.
#[derive(uniffi::Object)]
pub struct Changes {
    inner: Arc<client_core::Changes>,
    handle: Handle,
}

#[uniffi::export]
impl Changes {
    /// `true` once the machines changed, coalescing; `false` once the client stops.
    pub async fn next(&self) -> bool {
        let changes = Arc::clone(&self.inner);
        on(&self.handle, async move { changes.next().await })
            .await
            .unwrap_or(false)
    }
}

/// A machine that asked this device to sign in; releasing it closes the connection.
#[derive(uniffi::Object)]
pub struct PendingSignIn {
    inner: Arc<client_core::PendingSignIn>,
    handle: Handle,
}

#[uniffi::export]
impl PendingSignIn {
    /// What an existing passkey signs.
    pub fn challenge(&self) -> PasskeyChallenge {
        self.inner.challenge()
    }

    /// `challenge` with, on a hub, the challenges of the hosts behind it: signed for a
    /// `SignIn::Passkey`, one assertion signs in to the hub and to each of them.
    pub fn challenge_with_hosts(&self) -> PasskeyChallenge {
        self.inner.challenge_with_hosts()
    }

    /// What a new passkey is created from, to claim the machine or accept an invite with one.
    pub fn registration(&self) -> Option<PasskeyCreation> {
        self.inner.registration()
    }

    /// Signs in with `sign_in` and saves the machine once it accepts.
    pub async fn finish(&self, sign_in: SignIn) -> Result<Machine, HerderError> {
        let inner = Arc::clone(&self.inner);
        call(&self.handle, async move { inner.finish(sign_in).await }).await
    }
}

/// A browser sign-in to a login proxy in front of a tunnel address, under way.
#[derive(uniffi::Object)]
pub struct FrontDoorSignIn {
    inner: Arc<client_core::FrontDoorSignIn>,
    handle: Handle,
}

#[uniffi::export]
impl FrontDoorSignIn {
    /// The page the person signs in on.
    pub fn url(&self) -> String {
        self.inner.url()
    }

    /// Waits for the person to sign in, then connects with the token the proxy gave.
    pub async fn finish(&self) -> Result<(), HerderError> {
        let inner = Arc::clone(&self.inner);
        call(&self.handle, async move { inner.finish().await }).await
    }
}

/// A session's updates; releasing it unsubscribes.
#[derive(uniffi::Object)]
pub struct SessionSubscription {
    inner: Arc<client_core::SessionSubscription>,
    handle: Handle,
}

#[uniffi::export]
impl SessionSubscription {
    /// The next update; `None` once the client or the machine stops.
    pub async fn next(&self) -> Option<SessionUpdate> {
        let subscription = Arc::clone(&self.inner);
        on(&self.handle, async move { subscription.next().await })
            .await
            .flatten()
    }
}

/// A terminal's output and input; releasing it detaches, and the shell keeps running.
#[derive(uniffi::Object)]
pub struct TerminalStream {
    inner: Arc<client_core::TerminalStream>,
    handle: Handle,
}

#[uniffi::export]
impl TerminalStream {
    /// The terminal.
    pub fn terminal_id(&self) -> TerminalId {
        self.inner.terminal_id()
    }

    /// The next output, re-attach or exit; `None` once the client stops.
    pub async fn next(&self) -> Option<TerminalEvent> {
        let stream = Arc::clone(&self.inner);
        on(&self.handle, async move { stream.next().await })
            .await
            .flatten()
    }

    /// Writes bytes to the terminal's input; dropped while disconnected.
    pub fn input(&self, data: Vec<u8>) {
        self.inner.input(data);
    }

    /// Changes the terminal's size.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.inner.resize(cols, rows);
    }
}

/// A named model in the shared catalog.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CatalogModel {
    /// The id the CLI takes.
    pub id: String,
    /// The name shown in pickers.
    pub name: String,
    /// A few words on when to pick it.
    pub detail: Option<String>,
}

/// One provider in the shared catalog.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CatalogEntry {
    /// The provider.
    pub provider: herder_protocol::Provider,
    /// How people write its name.
    pub display_name: String,
    /// The model a new session starts on; empty is the provider's own default.
    pub default_model: String,
    /// Named models the switch picker offers.
    pub models: Vec<CatalogModel>,
}

/// A quiet used-elsewhere or version line for one machine.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ProviderHint {
    /// The provider the line is about.
    pub provider: herder_protocol::Provider,
    /// The muted line.
    pub text: String,
    /// Whether this is a missing-elsewhere hint; otherwise an update.
    pub missing: bool,
}

/// The providers and models the TUI and apps share.
#[uniffi::export]
pub fn provider_catalog() -> Vec<CatalogEntry> {
    client_core::provider_catalog()
        .iter()
        .map(|entry| CatalogEntry {
            provider: entry.provider.clone(),
            display_name: entry.display_name.into(),
            default_model: entry.default_model.into(),
            models: entry
                .models
                .iter()
                .map(|model| CatalogModel {
                    id: model.id.into(),
                    name: model.name.into(),
                    detail: model.detail.map(str::to_owned),
                })
                .collect(),
        })
        .collect()
}

/// The next account id for `provider` that is not in `taken`.
#[uniffi::export]
pub fn next_account_id(provider: herder_protocol::Provider, taken: Vec<String>) -> String {
    client_core::next_account_id(&provider, taken.iter().map(String::as_str))
}

/// Quiet hint lines for `machine`, from every machine you own.
#[uniffi::export]
pub fn provider_hints(machine: Machine, all: Vec<Machine>) -> Vec<ProviderHint> {
    client_core::provider_hints(&machine, &all)
        .into_iter()
        .map(|hint| ProviderHint {
            provider: hint.provider.clone(),
            text: hint.text(),
            missing: matches!(hint.kind, client_core::ProviderHintKind::Missing { .. }),
        })
        .collect()
}

/// The first prompt of a tracker task's session when its project gives none, as the hub uses
/// it: the apps prefill a project's template with it.
#[uniffi::export]
pub fn default_task_template() -> String {
    herder_protocol::DEFAULT_TASK_TEMPLATE.to_owned()
}

/// The JQL a Jira source matches when it gives none, as the hub uses it.
#[uniffi::export]
pub fn default_jira_jql() -> String {
    herder_protocol::DEFAULT_JIRA_JQL.to_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_apps_get_the_hubs_task_defaults() {
        assert_eq!(
            super::default_task_template(),
            herder_protocol::DEFAULT_TASK_TEMPLATE
        );
        assert!(super::default_task_template().contains("{url}"));
        assert_eq!(super::default_jira_jql(), herder_protocol::DEFAULT_JIRA_JQL);
    }
}
