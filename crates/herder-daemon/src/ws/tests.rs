//! The server over real TLS sockets on localhost.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use herder_client_core::auth::{DeviceKey, client_config};
use herder_protocol::{
    Account, AccountId, ClientHello, ClientMessage, Command, CommandBody, CommandId, CommandResult,
    Cursor, DaemonSettings, DeviceId, ErrorCode, ErrorInfo, Event, EventBody, HostId, Item,
    ItemBody, ItemId, LATEST_EVENTS, LATEST_EVENTS_BYTES, LeftoverDecision, MAX_MESSAGE_BYTES,
    NewPerson, PROTOCOL_VERSION, PasskeyAssertion, PasskeyChallenge, PasskeyCreation, PasskeyKey,
    PermissionMode, PersonId, PersonPasskey, ProjectId, Provider, Role, Seq, ServerHello,
    ServerMessage, SessionHead, SessionId, SignIn, Terminal, TerminalPurpose, TurnId, UserId,
};
use herder_store::{NewEvent, Store};
use rustls::pki_types::ServerName;
use tokio::net::{TcpSocket, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_util::sync::CancellationToken;

use super::{Backend, Host, Server, Tls, Transport, tunnel};
use crate::auth::Auth;
use crate::auth::authenticator::{self, Authenticator};
use crate::auth::browser::{BrowserLogins, Claim};
use crate::auth::passkeys::Passkeys;
use crate::fanout::{self, DELTA_BACKLOG, Fanout};
use crate::login::Logins;
use crate::mcp::Control;
use crate::session::EventSink;
use crate::settings::{self, Settings};
use crate::terminal::Terminals;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Streamed by the throttled-client test: far more than the socket buffers between server and
/// client hold, so a client that stops reading pushes back on the server.
const CHUNK: usize = 8 * 1024;
const CHUNKS: usize = 1200;

/// Serves the journal the test writes to; accepts `send_prompt`, rejects everything else.
/// Every session's worktree is `worktree`.
struct TestBackend {
    store: Arc<Mutex<Store>>,
    commands: Arc<AtomicUsize>,
    worktree: PathBuf,
    /// The devices hosts replicate from, as a hub knows them.
    replicated: Arc<Mutex<Vec<DeviceId>>>,
    /// Held for writing by a test, it keeps every command from being applied until released.
    busy: Arc<tokio::sync::RwLock<()>>,
}

impl Backend for TestBackend {
    fn accounts(&self) -> Vec<Account> {
        vec![Account {
            config_dir: None,
            account_id: AccountId::new("claude-main"),
            provider: Provider::Claude,
            label: "Main".into(),
            email: None,
            usage: Vec::new(),
            fallback: false,
            needs_login: None,
            endpoint: None,
            key_secret: None,
            hub_login: None,
            hub_proxy: false,
            provided_by_hub: None,
        }]
    }

    fn refresh_usage(&self) {}

    async fn sessions(&self) -> anyhow::Result<Vec<SessionHead>> {
        let sessions = self.store.lock().unwrap().sessions()?;
        Ok(sessions
            .into_iter()
            .map(|session| SessionHead {
                session_id: session.session_id,
                host_id: None,
                head_seq: session.last_seq,
                status: session.status,
                parent: session.parent,
                parent_host: None,
                task: session.task,
                title: session.title,
                summary: None,
                project_id: None,
                account_id: session.account_id,
                children_need_you: 0,
                queue: Vec::new(),
                threads: Vec::new(),
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            })
            .collect())
    }

    async fn read_since(
        &self,
        session_id: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> anyhow::Result<Vec<Event>> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .read_since(session_id, after_seq, limit)?)
    }

    async fn command(
        &self,
        _: &UserId,
        _: &CommandId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let _free = self.busy.read().await;
        self.commands.fetch_add(1, Ordering::SeqCst);
        match command {
            CommandBody::SendPrompt { .. }
            | CommandBody::RemoveQueued { .. }
            | CommandBody::MoveQueued { .. }
            | CommandBody::SendQueuedNow { .. }
            | CommandBody::MergeQueued { .. } => Ok(CommandResult::Applied),
            CommandBody::ListDirectory { path } => Ok(CommandResult::Directory {
                path,
                entries: Vec::new(),
            }),
            CommandBody::CloneProject { .. } => Ok(CommandResult::ProjectAdded {
                project_id: ProjectId::new("github.com/org/app"),
            }),
            CommandBody::GetProjectIcon { .. } => Ok(CommandResult::ProjectIcon {
                icon: "ab".into(),
                media_type: "image/png".into(),
                data: herder_protocol::Bytes(b"png".to_vec()),
            }),
            _ => Err(ErrorInfo {
                code: ErrorCode::Unsupported,
                message: "test backend".into(),
            }),
        }
    }

    async fn worktree(&self, session_id: &SessionId) -> Result<PathBuf, ErrorInfo> {
        if self
            .store
            .lock()
            .unwrap()
            .session(session_id)
            .unwrap()
            .is_none()
        {
            return Err(ErrorInfo {
                code: ErrorCode::NotFound,
                message: "no such session".into(),
            });
        }
        Ok(self.worktree.clone())
    }

    async fn replicated(&self) -> anyhow::Result<Vec<DeviceId>> {
        Ok(self.replicated.lock().unwrap().clone())
    }
}

/// A running server, with the journal writer the session manager would own.
struct Daemon {
    addr: SocketAddr,
    /// A second address the server listens on, as a daemon given a list of them does.
    other: SocketAddr,
    /// Where the server takes tunneled clients, as `cloudflared` delivers them.
    tunnel: SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    /// A device paired as the owner.
    owner: DeviceKey,
    fanout: Arc<Fanout>,
    store: Arc<Mutex<Store>>,
    commands: Arc<AtomicUsize>,
    /// The devices hosts replicate from, when the daemon plays a hub.
    replicated: Arc<Mutex<Vec<DeviceId>>>,
    /// Held for writing, it keeps the backend from applying any command.
    busy: Arc<tokio::sync::RwLock<()>>,
    shutdown: CancellationToken,
    /// The daemon's config file, which the settings commands change.
    config: PathBuf,
    /// The commands the server runs for agents.
    control: Arc<dyn Control>,
    /// The browsers signing in on the daemon's web hostname, as a hub serving one has.
    browsers: Arc<BrowserLogins>,
    /// The machine's profile, whose machines the daemon opens connections to for its clients.
    profile: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Daemon {
    /// A daemon whose owner is the person `tomas`, signed in on the owner's device.
    async fn start() -> Arc<Self> {
        Self::start_with(Owner::Person).await
    }

    /// A daemon with no owner, nobody paired: as `herder service install` leaves it.
    async fn start_fresh() -> Arc<Self> {
        Self::start_with(Owner::None).await
    }

    /// A daemon from before people, unclaimed: its owner is the per-daemon user `owner`.
    async fn start_unclaimed() -> Arc<Self> {
        Self::start_with(Owner::User).await
    }

    async fn start_with(seeded: Owner) -> Arc<Self> {
        let tmp = tempfile::tempdir().unwrap();
        let tls = Tls::load_or_create(tmp.path(), "localhost").unwrap();
        let store = Arc::new(Mutex::new(
            Store::open(tmp.path().join("journal.sqlite3")).unwrap(),
        ));
        let commands = Arc::new(AtomicUsize::new(0));
        let replicated = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(tokio::sync::RwLock::new(()));
        let backend = TestBackend {
            store: Arc::clone(&store),
            commands: Arc::clone(&commands),
            worktree: tmp.path().to_owned(),
            replicated: Arc::clone(&replicated),
            busy: Arc::clone(&busy),
        };
        let fanout = Arc::new(Fanout::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let other_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = other_listener.local_addr().unwrap();
        let tunnel_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tunnel = tunnel_listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let host = Host {
            id: HostId::new("host"),
            name: "localhost".into(),
        };
        let fingerprint = tls.fingerprint().to_owned();
        let owner = DeviceKey::generate().unwrap();
        if seeded == Owner::User {
            std::fs::write(tmp.path().join("auth.json"), legacy_owner(&owner)).unwrap();
        }
        let auth = Arc::new(Auth::open(tmp.path()).unwrap());
        if seeded == Owner::Person {
            authenticator::enroll(&auth, "tomas", Role::Owner, &owner.fingerprint());
        }
        let terminals = Terminals::new(Arc::clone(&fanout), PathBuf::from("/bin/sh"));
        let server = Server::new(
            tls,
            Arc::clone(&auth),
            Arc::clone(&fanout),
            backend,
            terminals,
            Logins::default(),
            host,
        );
        let config = tmp.path().join("daemon.toml");
        std::fs::write(&config, CONFIG).unwrap();
        let settings = Settings::new(
            &crate::Config::load_file(&config).unwrap(),
            None,
            shutdown.clone(),
        );
        server.manage_settings(Arc::new(settings)).unwrap();
        let bots = crate::bots::Bots::new(&crate::Config::load_file(&config).unwrap());
        server.manage_bots(Arc::new(bots)).unwrap();
        let browsers = Arc::new(BrowserLogins::open(tmp.path()).unwrap());
        server.sign_in_browsers(Arc::clone(&browsers)).unwrap();
        let profile = tmp.path().join("profile");
        std::fs::create_dir(&profile).unwrap();
        let tunnels = herder_client_core::wireguard::Tunnels::new(profile.clone());
        tunnels
            .announce(&HostId::new("host"), addr.port(), &fingerprint)
            .unwrap();
        server.serve_gateway(Arc::new(tunnels)).unwrap();
        let control = server.control();
        tokio::spawn(server.run_tunneled(
            vec![listener, other_listener],
            Some(tunnel_listener),
            shutdown.clone(),
        ));
        Arc::new(Self {
            addr,
            other,
            tunnel,
            fingerprint,
            auth,
            owner,
            fanout,
            store,
            commands,
            replicated,
            busy,
            shutdown,
            config,
            control,
            browsers,
            profile,
            _tmp: tmp,
        })
    }

    /// Appends to the journal and publishes, as the session manager does.
    fn append(&self, session: &SessionId, body: EventBody) -> Event {
        let event = self
            .store
            .lock()
            .unwrap()
            .append(NewEvent {
                session_id: session.clone(),
                at: jiff::Timestamp::now(),
                by: None,
                body,
            })
            .unwrap();
        self.fanout.event(&event);
        event
    }

    fn create_session(&self, id: &str) -> SessionId {
        let session = SessionId::new(id);
        self.append(
            &session,
            EventBody::SessionCreated {
                repo: "/repo".into(),
                worktree: "/repo/wt".into(),
                branch: Some("b".into()),
                provider: Provider::Claude,
                account_id: AccountId::new("a"),
                model: "m".into(),
                permission_mode: PermissionMode::Ask,
                parent: None,
                parent_host: None,
                task: None,
                failover_pin: None,
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            },
        );
        session
    }

    /// A client on the owner's device.
    async fn client(&self) -> Client {
        Client::connect(self.addr, &self.fingerprint, &self.owner, None, None)
            .await
            .unwrap()
    }

    /// A device signed in as the new person `name`, a member.
    fn member(&self, name: &str) -> DeviceKey {
        let device = DeviceKey::generate().unwrap();
        authenticator::enroll(&self.auth, name, Role::Member, &device.fingerprint());
        device
    }

    /// A client on `device`, sending `code` if given.
    async fn client_on(&self, device: &DeviceKey, code: Option<&str>) -> Client {
        Client::connect(self.addr, &self.fingerprint, device, code, None)
            .await
            .unwrap()
    }
}

/// Who owns a test daemon as it starts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    None,
    /// A person, by passkey.
    Person,
    /// A per-daemon user, as installs from before people have one.
    User,
}

/// The users file of an install from before people, whose owner `owner` paired `device`.
fn legacy_owner(device: &DeviceKey) -> String {
    serde_json::json!({
        "version": 0,
        "users": [{
            "user_id": "01J9A0OWNER00000000000000",
            "name": "owner",
            "role": "owner",
            "created_at": "2026-10-03T09:41:40.130129Z",
        }],
        "devices": [{
            "device_id": "01J9A0DOWNER0000000000000",
            "user_id": "01J9A0OWNER00000000000000",
            "client": "herder-ios/0.1.0",
            "fingerprint": device.fingerprint(),
            "paired_at": "2026-10-03T09:41:40.130129Z",
            "role": "client",
        }],
    })
    .to_string()
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn message(id: &str, text: &str) -> Item {
    Item {
        agent_message: None,
        follow_up: None,
        parent_call_id: None,
        id: ItemId::new(id),
        turn_id: TurnId::new("t1"),
        body: ItemBody::AssistantMessage { text: text.into() },
    }
}

fn added(id: &str, text: &str) -> EventBody {
    EventBody::ItemAdded {
        item: message(id, text),
    }
}

/// What a client knows: the durable events it holds and the items streaming right now.
#[derive(Debug, Default)]
struct View {
    events: Vec<Event>,
    streaming: HashMap<ItemId, Item>,
    snapshots: usize,
    deltas: usize,
}

impl View {
    fn apply(&mut self, message: ServerMessage) {
        match message {
            ServerMessage::Event(event) => {
                if let EventBody::ItemAdded { item } = &event.body {
                    self.streaming.remove(&item.id);
                }
                if let Some(last) = self.events.last() {
                    assert_eq!(event.seq, last.seq + 1, "gap or duplicate");
                }
                self.events.push(event);
            }
            ServerMessage::Snapshot { item, .. } => {
                self.snapshots += 1;
                self.streaming.insert(item.id.clone(), item);
            }
            ServerMessage::Delta { item_id, text, .. } => {
                self.deltas += 1;
                let item = self
                    .streaming
                    .get_mut(&item_id)
                    .expect("a delta for an item without a snapshot");
                fanout::append(&mut item.body, &text);
            }
            _ => {}
        }
    }

    fn last_seq(&self) -> Seq {
        self.events.last().map_or(0, |event| event.seq)
    }

    fn text(&self, id: &str) -> Option<&str> {
        match &self.streaming.get(&ItemId::new(id))?.body {
            ItemBody::AssistantMessage { text } => Some(text),
            _ => None,
        }
    }
}

struct Client {
    ws: WebSocketStream<TlsStream<Transport>>,
    view: View,
    /// Sent in the hello.
    pairing_code: Option<String>,
    /// Said in the hello: the client reads compressed frames.
    deflate: bool,
    /// Messages of a compressed frame not read yet.
    inbox: VecDeque<String>,
    /// Bytes of the frames' payloads read so far, and how many frames were compressed.
    received: usize,
    compressed: usize,
    /// The daemon certificate fingerprint pinned and the device's own, which every passkey
    /// challenge the client reads is bound to, as `herder-client-core` binds it.
    binding: (String, String),
}

impl Client {
    /// Connects over TLS as `device`, pinning `fingerprint` and sending `code` if given;
    /// `recv_buffer` shrinks the socket's receive buffer so a client that stops reading pushes
    /// back on the server sooner. Fails when the TLS handshake does.
    async fn connect(
        addr: SocketAddr,
        fingerprint: &str,
        device: &DeviceKey,
        code: Option<&str>,
        recv_buffer: Option<u32>,
    ) -> std::io::Result<Self> {
        let config = client_config(fingerprint, device).unwrap();
        let socket = TcpSocket::new_v4().unwrap();
        if let Some(size) = recv_buffer {
            socket.set_recv_buffer_size(size).unwrap();
        }
        let tcp = socket.connect(addr).await.unwrap();
        let mut client = Self::over(Transport::Tcp(tcp), addr, &config, code).await?;
        client.binding = (fingerprint.to_owned(), device.fingerprint());
        Ok(client)
    }

    /// Connects through the tunnel listener at `tunnel`, as `cloudflared` relays a client that
    /// reached the public hostname, with an `Origin` header if given; then as [`Client::connect`].
    async fn connect_tunneled(
        tunnel: SocketAddr,
        fingerprint: &str,
        device: &DeviceKey,
        origin: Option<&str>,
    ) -> anyhow::Result<Self> {
        let config = client_config(fingerprint, device).unwrap();
        let frames = Transport::Tunnel(Box::new(tunnel_from(tunnel, CLIENT_IP, origin).await?));
        let mut client = Self::over(frames, tunnel, &config, None).await?;
        client.binding = (fingerprint.to_owned(), device.fingerprint());
        Ok(client)
    }

    /// The TLS and WebSocket handshakes over `transport`.
    async fn over(
        transport: Transport,
        addr: SocketAddr,
        config: &rustls::ClientConfig,
        code: Option<&str>,
    ) -> std::io::Result<Self> {
        let tls = TlsConnector::from(Arc::new(config.clone()))
            .connect(ServerName::try_from("localhost").unwrap(), transport)
            .await?;
        let ws_config = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let request = format!("wss://localhost:{}/", addr.port())
            .into_client_request()
            .unwrap();
        let (ws, _) = tokio_tungstenite::client_async_with_config(request, tls, Some(ws_config))
            .await
            .unwrap();
        Ok(Self {
            ws,
            view: View::default(),
            pairing_code: code.map(str::to_owned),
            deflate: false,
            inbox: VecDeque::new(),
            received: 0,
            compressed: 0,
            binding: Default::default(),
        })
    }

    async fn send(&mut self, message: &ClientMessage) {
        let text = serde_json::to_string(message).unwrap();
        self.ws.send(Message::text(text)).await.unwrap();
    }

    /// The next message, or `None` once the server closed the connection.
    async fn try_recv(&mut self) -> Option<ServerMessage> {
        loop {
            if let Some(text) = self.inbox.pop_front() {
                let message = serde_json::from_str(&text).unwrap();
                assert!(
                    !matches!(message, ServerMessage::Hello(_)),
                    "the hello came compressed"
                );
                return Some(message);
            }
            let frame = tokio::time::timeout(TIMEOUT, self.ws.next())
                .await
                .expect("no message from the server");
            match frame {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return None,
                Some(Ok(Message::Text(text))) => {
                    self.received += text.len();
                    return Some(serde_json::from_str(&text).unwrap());
                }
                Some(Ok(Message::Binary(data))) => {
                    assert!(
                        self.deflate,
                        "a compressed frame to a client that did not ask"
                    );
                    self.received += data.len();
                    self.compressed += 1;
                    let text = herder_protocol::deflate::inflate(&data, usize::MAX).unwrap();
                    self.inbox.extend(text.split('\n').map(str::to_owned));
                }
                Some(Ok(_)) => {}
            }
        }
    }

    async fn recv(&mut self) -> ServerMessage {
        let mut message = self
            .try_recv()
            .await
            .expect("the server closed the connection");
        if let ServerMessage::SignInChallenge { challenge, .. }
        | ServerMessage::CommandAccepted {
            result: CommandResult::PasskeyChallenge { challenge, .. },
            ..
        } = &mut message
        {
            let (daemon, device) = &self.binding;
            challenge.challenge =
                herder_protocol::bind_passkey_challenge(&challenge.challenge, daemon, device);
        }
        message
    }

    /// Says hello and reads the server hello and the lists that follow it.
    async fn hello(&mut self, resume: Vec<Cursor>) -> ServerHello {
        self.send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume,
            pairing_code: self.pairing_code.clone(),
            sign_in: false,
            passkey: false,
            deflate: self.deflate,
        }))
        .await;
        let ServerMessage::Hello(hello) = self.recv().await else {
            panic!("expected a hello");
        };
        self.lists(&hello).await;
        hello
    }

    /// Signs in as a person: says hello with `sign_in`, answers the challenge with what
    /// `answer` makes of it, and reads the server hello and the lists that follow it.
    async fn sign_in(
        &mut self,
        answer: impl FnOnce(PasskeyChallenge, Option<PasskeyCreation>) -> SignIn,
    ) -> ServerHello {
        self.send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: true,
            passkey: true,
            deflate: false,
        }))
        .await;
        let ServerMessage::SignInChallenge {
            challenge,
            registration,
            ..
        } = self.recv().await
        else {
            panic!("expected a sign-in challenge");
        };
        self.send(&ClientMessage::SignIn(answer(challenge, registration)))
            .await;
        let ServerMessage::Hello(hello) = self.recv().await else {
            panic!("expected a hello");
        };
        self.lists(&hello).await;
        hello
    }

    /// Says hello with `sign_in` and returns the daemon's challenge as it sent it, unbound.
    async fn raw_sign_in_challenge(&mut self) -> PasskeyChallenge {
        self.send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: true,
            passkey: true,
            deflate: false,
        }))
        .await;
        let Some(ServerMessage::SignInChallenge { challenge, .. }) = self.try_recv().await else {
            panic!("expected a sign-in challenge");
        };
        challenge
    }

    /// Starts a login after the sign-in challenge, with `nonce`, and returns the code a device
    /// with certificate `device` shows when it pinned `daemon`.
    async fn start_login(&mut self, nonce: &str, daemon: &str, device: &str) -> String {
        self.send(&ClientMessage::SignIn(SignIn::StartLogin {
            commitment: herder_protocol::login_commitment(nonce),
        }))
        .await;
        let ServerMessage::LoginSeed { seed } = self.recv().await else {
            panic!("expected a login seed");
        };
        self.send(&ClientMessage::SignIn(SignIn::RevealLogin {
            nonce: nonce.to_owned(),
        }))
        .await;
        assert!(matches!(
            self.recv().await,
            ServerMessage::LoginRequest { .. }
        ));
        herder_protocol::login_code(&seed, nonce, daemon, device)
    }

    /// Reads the lists that follow the server hello.
    async fn lists(&mut self, hello: &ServerHello) {
        assert!(matches!(self.recv().await, ServerMessage::Sessions { .. }));
        assert!(matches!(self.recv().await, ServerMessage::Accounts { .. }));
        assert!(matches!(self.recv().await, ServerMessage::Providers { .. }));
        if hello.role == Role::Owner {
            assert!(matches!(self.recv().await, ServerMessage::Terminals { .. }));
        }
    }

    async fn command(&mut self, id: &str, body: CommandBody) -> ServerMessage {
        self.send(&ClientMessage::Command(Command {
            id: CommandId::new(id),
            body,
            trace: None,
        }))
        .await;
        self.recv().await
    }

    /// Sends a command and skips what the server broadcasts until its answer.
    async fn answer(&mut self, id: &str, body: CommandBody) -> ServerMessage {
        self.send(&ClientMessage::Command(Command {
            id: CommandId::new(id),
            body,
            trace: None,
        }))
        .await;
        loop {
            let message = self.recv().await;
            if matches!(
                message,
                ServerMessage::CommandAccepted { .. } | ServerMessage::CommandRejected { .. }
            ) {
                return message;
            }
        }
    }

    async fn subscribe(&mut self, session: &SessionId, after_seq: Seq) {
        self.send(&ClientMessage::Subscribe(Cursor {
            session_id: session.clone(),
            after_seq,
        }))
        .await;
    }

    /// Applies messages until `done` holds for the view.
    async fn read_until(&mut self, done: impl Fn(&View) -> bool) {
        while !done(&self.view) {
            let message = self.recv().await;
            self.view.apply(message);
        }
    }
}

/// An assertion over a challenge no daemon minted.
fn stale_assertion() -> PasskeyAssertion {
    let passkey = Authenticator::new("tomas", &[0; 16]);
    passkey.assert_raw("bm90LW1pbnRlZA", "https://herder.sh")
}

fn cursor(session: &SessionId, after_seq: Seq) -> Cursor {
    Cursor {
        session_id: session.clone(),
        after_seq,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_is_answered_with_the_protocol_version_and_lists() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut client = daemon.client().await;
    client
        .send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        }))
        .await;
    let ServerMessage::Hello(hello) = client.recv().await else {
        panic!("expected a hello");
    };
    assert_eq!(hello.protocol_version, PROTOCOL_VERSION);
    assert_eq!(hello.host_id, HostId::new("host"));
    let ServerMessage::Sessions { sessions } = client.recv().await else {
        panic!("expected the sessions list");
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        (&sessions[0].session_id, sessions[0].head_seq),
        (&session, 1)
    );
    let ServerMessage::Accounts { accounts, .. } = client.recv().await else {
        panic!("expected the accounts list");
    };
    let ids: Vec<_> = accounts.iter().map(|a| a.account_id.as_str()).collect();
    assert_eq!(ids, ["claude-main"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_protocol_version_is_refused() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client
        .send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION + 1,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        }))
        .await;
    let ServerMessage::Error { error, .. } = client.recv().await else {
        panic!("expected an error");
    };
    assert_eq!(error.code, ErrorCode::BadRequest);
    assert!(client.try_recv().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_this_build_cannot_read_is_refused_as_that_command() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    // As a client from another build may send it: a command this build does not know.
    let text = r#"{"type":"command","id":"c1","body":{"type":"no_such_command"}}"#;
    client.ws.send(Message::text(text)).await.unwrap();
    let ServerMessage::CommandRejected { command_id, error } = client.recv().await else {
        panic!("expected the command refused");
    };
    assert_eq!(command_id, CommandId::new("c1"));
    assert_eq!(error.code, ErrorCode::BadRequest);
    // A frame that is no command still gets a plain error.
    client.ws.send(Message::text("{}")).await.unwrap();
    assert!(matches!(
        client.recv().await,
        ServerMessage::Error { error, .. } if error.code == ErrorCode::BadRequest
    ));
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
}

/// What the daemons of this test process log at info and above, as a daemon does by default.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

/// The log of this test process.
///
/// Its subscriber is the process's, not one test's: whether anyone listens to a log statement
/// is settled once, on the thread that reaches it first, and a subscriber of one test's
/// thread is unknown on another test's, which may reach it first.
static LOGGED: LazyLock<Logged> = LazyLock::new(|| {
    let logged = Logged::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer({
            let logged = logged.clone();
            move || logged.clone()
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("no other test sets the process's subscriber");
    logged
});

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    /// The first `count` lines holding `text` and `field`, once they are logged.
    async fn lines(&self, text: &str, field: &str, count: usize) -> Vec<String> {
        let logged = async {
            loop {
                let all = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
                let lines: Vec<_> = all
                    .lines()
                    .filter(|line| line.contains(text) && line.contains(field))
                    .collect();
                if lines.len() >= count {
                    return lines.into_iter().map(str::to_owned).collect();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, logged)
            .await
            .unwrap_or_else(|_| {
                panic!("fewer than {count} lines logged with {text:?} and {field:?}")
            })
    }
}

#[tokio::test]
async fn a_closed_connection_is_logged_at_info_with_why_it_closed() {
    let logged = &*LOGGED;
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    let hello = client.hello(Vec::new()).await;
    client.ws.close(None).await.unwrap();
    // Every test's daemon logs here: this one's lines are those of its device.
    let device = format!("device_id={}", hello.device_id);
    let closed = "client disconnected";
    let line = logged.lines(closed, &device, 1).await.remove(0);
    assert!(line.contains("the client closed the connection"), "{line}");
    assert!(line.contains("client=test"), "{line}");

    // A client that goes away without a word is told apart from one that closed.
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    drop(client);
    let line = logged.lines(closed, &device, 2).await.remove(1);
    assert!(!line.contains("the client closed the connection"), "{line}");

    // A client that gives its connection up says why, and the log shows it, with where the
    // client was and how much it had not been sent.
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: "the daemon did not answer a probe".into(),
    };
    client.ws.close(Some(frame)).await.unwrap();
    let line = logged.lines(closed, &device, 3).await.remove(2);
    assert!(
        line.contains(r#"the client closed the connection: "the daemon did not answer a probe""#),
        "{line}"
    );
    assert!(line.contains("peer=127.0.0.1:"), "{line}");
    assert!(line.contains("unsent=0"), "{line}");
    let line = logged.lines("client connected", &device, 3).await.remove(2);
    assert!(line.contains("peer=127.0.0.1:"), "{line}");
    assert!(line.contains("resumes=0"), "{line}");
}

/// A client that left without a word, asleep or off its network, is not served for the
/// quarter of an hour the kernel retransmits by default: its socket asks whether the peer is
/// there, and gives up on what stays unacknowledged.
#[tokio::test]
async fn a_clients_socket_gives_up_on_a_peer_that_is_gone() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (stream, _) = listener.accept().await.unwrap();
    let socket = socket2::SockRef::from(&stream);
    assert!(!socket.keepalive().unwrap());

    super::conn::notice_a_gone_peer(&stream).unwrap();
    assert!(socket.keepalive().unwrap());
    assert_eq!(
        socket.tcp_keepalive_time().unwrap(),
        Duration::from_secs(30)
    );
    assert_eq!(
        socket.tcp_keepalive_interval().unwrap(),
        Duration::from_secs(10)
    );
    assert_eq!(socket.tcp_keepalive_retries().unwrap(), 3);
    #[cfg(target_os = "linux")]
    assert_eq!(
        socket.tcp_user_timeout().unwrap(),
        Some(Duration::from_secs(60))
    );
}

/// A client pings to learn whether its connection is alive, and replaces one that does not
/// answer: the daemon answers while it is busy with what the client sent before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ping_is_answered_while_a_command_is_applied() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let busy = daemon.busy.write().await;
    let command = |id: &str, body| {
        ClientMessage::Command(Command {
            id: CommandId::new(id),
            body,
            trace: None,
        })
    };
    let prompt = CommandBody::SendPrompt {
        session_id: session,
        text: "hi".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    client.send(&command("c1", prompt)).await;
    let list = CommandBody::ListDirectory { path: "/".into() };
    client.send(&command("c2", list)).await;
    client
        .send(&ClientMessage::Sync { token: "t".into() })
        .await;
    client
        .ws
        .send(Message::Ping("still there?".into()))
        .await
        .unwrap();
    loop {
        let frame = tokio::time::timeout(TIMEOUT, client.ws.next())
            .await
            .expect("no pong while a command is applied");
        match frame {
            Some(Ok(Message::Pong(payload))) => {
                assert_eq!(&payload[..], b"still there?");
                break;
            }
            // Whatever the hello still had to say.
            Some(Ok(Message::Text(text))) => {
                assert!(!text.contains("command_accepted"), "{text}");
            }
            frame => panic!("expected a pong, got {frame:?}"),
        }
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);

    // What the client sent meanwhile is handled in the order it was sent.
    drop(busy);
    loop {
        match client.recv().await {
            ServerMessage::CommandAccepted { command_id, result } => {
                assert_eq!(command_id, CommandId::new("c1"));
                assert_eq!(result, CommandResult::Applied);
                break;
            }
            ServerMessage::CommandRejected { error, .. } => panic!("{error:?}"),
            ServerMessage::Synced { .. } => panic!("synced before the commands were answered"),
            _ => {}
        }
    }
    let ServerMessage::CommandAccepted { command_id, result } = client.recv().await else {
        panic!("expected the second command's answer");
    };
    assert_eq!(command_id, CommandId::new("c2"));
    assert!(matches!(result, CommandResult::Directory { .. }));
    assert_eq!(
        client.recv().await,
        ServerMessage::Synced { token: "t".into() }
    );
}

fn clone_of_app() -> CommandBody {
    CommandBody::CloneProject {
        url: "org/app".into(),
        path: None,
    }
}

/// `body` as the command `id`.
fn command(id: &str, body: CommandBody) -> ClientMessage {
    ClientMessage::Command(Command {
        id: CommandId::new(id),
        body,
        trace: None,
    })
}

/// A clone or a `compose_down` takes minutes; what the client sends after it does not wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_messages_are_answered_while_a_long_command_runs() {
    let down = CommandBody::ComposeDown {
        session_id: SessionId::new("s1"),
        project: "app".into(),
    };
    for long in [clone_of_app(), down] {
        let daemon = Daemon::start().await;
        let mut client = daemon.client().await;
        client.hello(Vec::new()).await;
        let busy = daemon.busy.write().await;
        client.send(&command("long", long)).await;
        client.send(&command("c1", CommandBody::ListPeople)).await;
        // The first answer, while the backend still holds the long command.
        assert!(matches!(
            client.recv().await,
            ServerMessage::CommandAccepted { command_id, .. } if command_id == CommandId::new("c1")
        ));
        assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
        drop(busy);
        answer_to(&mut client, "long").await;
        assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_command_resent_on_the_next_connection_runs_once() {
    let daemon = Daemon::start().await;
    let busy = daemon.busy.write().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    client.send(&command("long", clone_of_app())).await;
    // Answered, so the clone before it was taken up.
    client.answer("c1", CommandBody::ListPeople).await;
    drop(client);

    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    client.send(&command("long", clone_of_app())).await;
    client.answer("c2", CommandBody::ListPeople).await;
    drop(busy);
    assert!(matches!(
        answer_to(&mut client, "long").await,
        ServerMessage::CommandAccepted {
            result: CommandResult::ProjectAdded { .. },
            ..
        }
    ));
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_runs_only_so_many_long_commands_at_once() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let busy = daemon.busy.write().await;
    for n in 0..super::conn::LONG_COMMANDS {
        client
            .send(&command(&format!("long{n}"), clone_of_app()))
            .await;
    }
    client.answer("c1", CommandBody::ListPeople).await;
    // One more waits for its turn, and what follows it too.
    client.send(&command("more", clone_of_app())).await;
    client.send(&command("c2", CommandBody::ListPeople)).await;
    let early = tokio::time::timeout(Duration::from_millis(300), client.recv()).await;
    assert!(early.is_err(), "{early:?}");
    drop(busy);
    answer_to(&mut client, "c2").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_over_the_limit_is_refused_and_the_connection_stays() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    // A prompt whose message has exactly `len` bytes.
    let prompt = |id: &str, len: usize| {
        let message = |text: String| {
            serde_json::to_string(&ClientMessage::Command(Command {
                id: CommandId::new(id),
                body: CommandBody::SendPrompt {
                    session_id: session.clone(),
                    text,
                    images: Vec::new(),
                    files: Vec::new(),
                },
                trace: None,
            }))
            .unwrap()
        };
        let empty = message(String::new()).len();
        let text = message("x".repeat(len - empty));
        assert_eq!(text.len(), len);
        Message::text(text)
    };
    // The largest message a client may send is read.
    client
        .ws
        .send(prompt("c1", MAX_MESSAGE_BYTES))
        .await
        .unwrap();
    assert_eq!(
        client.recv().await,
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("c1"),
            result: CommandResult::Applied,
        }
    );
    // One byte more is refused as that command, as an older client may send it ...
    client
        .ws
        .send(prompt("c2", MAX_MESSAGE_BYTES + 1))
        .await
        .unwrap();
    let ServerMessage::CommandRejected { command_id, error } = client.recv().await else {
        panic!("expected the command refused");
    };
    assert_eq!(command_id, CommandId::new("c2"));
    assert_eq!(error.code, ErrorCode::BadRequest);
    assert!(error.message.contains("too large"), "{}", error.message);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
    // ... and the connection lives on.
    client
        .send(&ClientMessage::Sync { token: "t".into() })
        .await;
    assert_eq!(
        client.recv().await,
        ServerMessage::Synced { token: "t".into() }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_are_answered_by_the_backend() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let command = |id: &str, body| {
        ClientMessage::Command(Command {
            id: CommandId::new(id),
            body,
            trace: None,
        })
    };
    let prompt = CommandBody::SendPrompt {
        session_id: session.clone(),
        text: "hi".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    client.send(&command("c1", prompt)).await;
    assert_eq!(
        client.recv().await,
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("c1"),
            result: CommandResult::Applied,
        }
    );
    // A resend is answered again without reaching the backend.
    let prompt = CommandBody::SendPrompt {
        session_id: session.clone(),
        text: "hi".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    client.send(&command("c1", prompt)).await;
    assert!(matches!(
        client.recv().await,
        ServerMessage::CommandAccepted { .. }
    ));
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
    let interrupt = CommandBody::Interrupt {
        session_id: session.clone(),
    };
    client.send(&command("c2", interrupt)).await;
    assert!(matches!(
        client.recv().await,
        ServerMessage::CommandRejected { command_id, .. } if command_id == CommandId::new("c2")
    ));
    client.subscribe(&SessionId::new("nope"), 0).await;
    assert!(matches!(
        client.recv().await,
        ServerMessage::Error { error, .. } if error.code == ErrorCode::NotFound
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_see_identical_durable_streams() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    for n in 0..300 {
        daemon.append(&session, added(&format!("old{n}"), "x"));
    }
    let mut early = daemon.client().await;
    early.hello(vec![cursor(&session, 0)]).await;

    // Events keep landing while the second client replays the journal.
    let publisher = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        let session = session.clone();
        async move {
            for n in 0..300 {
                let id = format!("new{n}");
                daemon.fanout.snapshot(&session, &message(&id, ""));
                EventSink::delta(&*daemon.fanout, &session, &ItemId::new(&id), "partial");
                daemon.append(&session, added(&id, "final"));
                if n % 10 == 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut late = daemon.client().await;
    late.hello(Vec::new()).await;
    late.subscribe(&session, 0).await;
    publisher.await.unwrap();

    let head = 1 + 300 + 300;
    early.read_until(|view| view.last_seq() == head).await;
    late.read_until(|view| view.last_seq() == head).await;
    assert_eq!(early.view.events, late.view.events);
    let seqs: Vec<Seq> = early.view.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=head).collect::<Vec<_>>());
    assert!(early.view.streaming.is_empty() && late.view.streaming.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_throttled_client_never_builds_a_backlog_and_converges() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut fast = daemon.client().await;
    fast.hello(vec![cursor(&session, 0)]).await;
    let mut slow = Client::connect(
        daemon.addr,
        &daemon.fingerprint,
        &daemon.owner,
        None,
        Some(4096),
    )
    .await
    .unwrap();
    slow.hello(vec![cursor(&session, 0)]).await;
    fast.read_until(|view| view.last_seq() == 1).await;
    slow.read_until(|view| view.last_seq() == 1).await;

    let turn = daemon.append(
        &session,
        EventBody::TurnStarted {
            turn_id: TurnId::new("t1"),
        },
    );
    daemon.fanout.snapshot(&session, &message("long", ""));
    let chunk = "y".repeat(CHUNK);
    let full_text = chunk.repeat(CHUNKS);
    let fast_reader = tokio::spawn({
        let full_text = full_text.clone();
        async move {
            fast.read_until(|view| view.text("long") == Some(&full_text))
                .await;
            fast
        }
    });

    // Far more text than the socket buffers hold, streamed while the slow client reads
    // nothing at all.
    for _ in 0..CHUNKS {
        EventSink::delta(&*daemon.fanout, &session, &ItemId::new("long"), &chunk);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let peak = daemon.fanout.peak_backlog();

    // Now the slow client reads, slowly, and catches up with the item still in progress.
    let mut slow_messages = 0;
    while slow.view.text("long") != Some(&full_text) {
        let message = slow.recv().await;
        slow.view.apply(message);
        slow_messages += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mut fast = fast_reader.await.unwrap();
    assert!(
        peak <= DELTA_BACKLOG + 2,
        "a client queued {peak} messages, over the delta backlog of {DELTA_BACKLOG}"
    );
    assert!(
        slow.view.snapshots >= 2,
        "the slow client never lost deltas: {} snapshots",
        slow.view.snapshots
    );
    assert!(
        slow_messages < 100,
        "{slow_messages} messages reached the slow client"
    );
    assert_eq!(slow.view.streaming, fast.view.streaming);

    // Both converge on the same durable stream once the item completes.
    daemon.append(&session, added("long", &full_text));
    daemon.fanout.snapshot(&session, &message("tail", "the"));
    EventSink::delta(&*daemon.fanout, &session, &ItemId::new("tail"), " end");
    fast.read_until(|view| view.text("tail") == Some("the end"))
        .await;
    slow.read_until(|view| view.text("tail") == Some("the end"))
        .await;
    assert_eq!(slow.view.events, fast.view.events);
    assert_eq!(slow.view.last_seq(), turn.seq + 1);
    assert_eq!(slow.view.streaming, fast.view.streaming);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_replay_to_a_slow_client_does_not_hold_up_its_commands() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    // Far more journal than the socket buffers hold, as a phone resuming a long session has.
    let text = "y".repeat(CHUNK);
    for n in 0..CHUNKS {
        daemon.append(&session, added(&format!("i{n}"), &text));
    }
    let mut slow = Client::connect(
        daemon.addr,
        &daemon.fingerprint,
        &daemon.owner,
        None,
        Some(4096),
    )
    .await
    .unwrap();
    slow.hello(vec![cursor(&session, 0)]).await;
    // The replay is stuck on the client, which reads nothing; its command still applies.
    tokio::time::sleep(Duration::from_millis(500)).await;
    slow.send(&ClientMessage::Command(Command {
        id: CommandId::new("c1"),
        body: CommandBody::SendPrompt {
            session_id: session.clone(),
            text: "hi".into(),
            images: Vec::new(),
            files: Vec::new(),
        },
        trace: None,
    }))
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.commands.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command waited for the replay");

    // Once the client reads, the answer comes ahead of the rest of the replay: behind only
    // what its socket and the daemon's held when it was queued.
    let mut answered = None;
    while answered.is_none() || slow.view.last_seq() < 1 + CHUNKS as Seq {
        match slow.recv().await {
            ServerMessage::CommandAccepted { command_id, .. } => {
                assert_eq!(command_id, CommandId::new("c1"));
                answered = Some(slow.view.last_seq());
            }
            message => slow.view.apply(message),
        }
    }
    let replayed = answered.unwrap();
    assert!(
        replayed < 16,
        "answered after {replayed} of {CHUNKS} replayed events"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_shown_replays_ahead_of_those_waiting() {
    let daemon = Daemon::start().await;
    // Two long sessions resume ahead of the one the user opens.
    let text = "y".repeat(CHUNK);
    let long: Vec<SessionId> = ["a", "b"]
        .into_iter()
        .map(|id| {
            let session = daemon.create_session(id);
            for n in 0..CHUNKS / 2 {
                daemon.append(&session, added(&format!("i{n}"), &text));
            }
            session
        })
        .collect();
    let shown = daemon.create_session("shown");
    let mut client = Client::connect(
        daemon.addr,
        &daemon.fingerprint,
        &daemon.owner,
        None,
        Some(4096),
    )
    .await
    .unwrap();
    client
        .hello(vec![
            cursor(&long[0], 0),
            cursor(&long[1], 0),
            cursor(&shown, 0),
        ])
        .await;
    client
        .send(&ClientMessage::Command(Command {
            id: CommandId::new("c1"),
            body: CommandBody::ShowSessions {
                session_ids: vec![shown.clone()],
            },
            trace: None,
        }))
        .await;
    client
        .send(&ClientMessage::Sync { token: "t".into() })
        .await;
    // The order sessions' events arrive in, each named once.
    let mut order: Vec<SessionId> = Vec::new();
    loop {
        match client.recv().await {
            ServerMessage::Event(event) => {
                if order.last() != Some(&event.session_id) {
                    order.push(event.session_id);
                }
            }
            ServerMessage::Synced { .. } => break,
            _ => {}
        }
    }
    // The first long session's replay may have begun before the client said what it
    // shows; the second waits for the shown one.
    order.retain(|session| *session != long[0]);
    assert_eq!(order, vec![shown, long[1].clone()]);
}

fn latest(session: &SessionId) -> CommandBody {
    CommandBody::GetLatestEvents {
        session_id: session.clone(),
    }
}

fn latest_seqs(answer: ServerMessage) -> Vec<Seq> {
    match answer {
        ServerMessage::CommandAccepted {
            result: CommandResult::LatestEvents { events },
            ..
        } => events.iter().map(|event| event.seq).collect(),
        other => panic!("expected the latest events, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_latest_events_are_the_journals_last_within_their_bytes() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut head = 0;
    for n in 0..2 * LATEST_EVENTS {
        head = daemon
            .append(&session, added(&format!("i{n}"), "short"))
            .seq;
    }
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let seqs = latest_seqs(client.answer("c1", latest(&session)).await);
    let first = head + 1 - LATEST_EVENTS as Seq;
    assert_eq!(seqs, (first..=head).collect::<Vec<_>>());

    // Fewer once they would take more bytes; the latest alone, however large.
    let big = "y".repeat(LATEST_EVENTS_BYTES / 3);
    for n in 0..4 {
        head = daemon.append(&session, added(&format!("b{n}"), &big)).seq;
    }
    let seqs = latest_seqs(client.answer("c2", latest(&session)).await);
    assert_eq!(seqs, vec![head - 1, head]);
    let huge = "y".repeat(LATEST_EVENTS_BYTES + 1);
    head = daemon.append(&session, added("h", &huge)).seq;
    let seqs = latest_seqs(client.answer("c3", latest(&session)).await);
    assert_eq!(seqs, vec![head]);

    let ServerMessage::CommandRejected { error, .. } =
        client.answer("c4", latest(&SessionId::new("gone"))).await
    else {
        panic!("a session that does not exist was answered");
    };
    assert_eq!(error.code, ErrorCode::NotFound);
}

/// The kernel holds little of what waits for a slow client, so the answer the outbox puts
/// first overtakes a replay of megabytes. Linux only: elsewhere the kernel buffers as it will.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_latest_events_overtake_a_long_replay() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let text = "y".repeat(CHUNK);
    for n in 0..CHUNKS {
        daemon.append(&session, added(&format!("i{n}"), &text));
    }
    let mut slow = Client::connect(
        daemon.addr,
        &daemon.fingerprint,
        &daemon.owner,
        None,
        Some(4096),
    )
    .await
    .unwrap();
    slow.hello(vec![cursor(&session, 0)]).await;
    // The replay fills what the sockets hold before the client asks.
    tokio::time::sleep(Duration::from_millis(200)).await;
    slow.send(&ClientMessage::Command(Command {
        id: CommandId::new("c1"),
        body: latest(&session),
        trace: None,
    }))
    .await;
    let mut ahead = 0;
    loop {
        match slow.recv().await {
            ServerMessage::CommandAccepted { command_id, .. } => {
                assert_eq!(command_id, CommandId::new("c1"));
                break;
            }
            ServerMessage::Event(_) => ahead += 1,
            _ => {}
        }
    }
    // Some 9.6 MB of replay waited; what the kernel's auto-tuned send buffer holds came
    // first, a few hundred kB that varies by machine. Behind the replay, ~1170 would.
    assert!(
        ahead < CHUNKS / 8,
        "{ahead} events of {CHUNK} bytes came first"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_resumes_from_its_cursor_after_a_disconnect() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    for n in 0..10 {
        daemon.append(&session, added(&format!("i{n}"), "x"));
    }
    let mut client = daemon.client().await;
    client.hello(vec![cursor(&session, 0)]).await;
    client.read_until(|view| view.last_seq() == 6).await;
    let held = std::mem::take(&mut client.view.events);
    drop(client);

    for n in 10..15 {
        daemon.append(&session, added(&format!("i{n}"), "x"));
    }
    let mut client = daemon.client().await;
    client.hello(vec![cursor(&session, 6)]).await;
    client.read_until(|view| view.last_seq() == 16).await;
    let seqs: Vec<Seq> = client.view.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (7..=16).collect::<Vec<_>>());
    assert_eq!(held.last().unwrap().seq, 6);

    // Live events follow the replay with nothing repeated.
    daemon.append(&session, added("i15", "x"));
    client.read_until(|view| view.last_seq() == 17).await;
    assert_eq!(client.view.events.len(), 11);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sync_is_answered_after_the_replay_before_it() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    for n in 0..300 {
        daemon.append(&session, added(&format!("i{n}"), "x"));
    }
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    client.subscribe(&session, 0).await;
    let token = "01J9SYNC".to_owned();
    client
        .send(&ClientMessage::Sync {
            token: token.clone(),
        })
        .await;
    loop {
        match client.recv().await {
            ServerMessage::Synced { token: synced } => {
                assert_eq!(synced, token);
                break;
            }
            message => client.view.apply(message),
        }
    }
    assert_eq!(client.view.last_seq(), 301);
}

/// Says hello and expects the daemon to refuse the device and close the connection.
async fn refused(mut client: Client) -> ErrorInfo {
    client
        .send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: client.pairing_code.clone(),
            sign_in: false,
            passkey: false,
            deflate: false,
        }))
        .await;
    let ServerMessage::Error { error, .. } = client.recv().await else {
        panic!("expected the device to be refused");
    };
    assert!(
        client.try_recv().await.is_none(),
        "the connection stayed open"
    );
    error
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpaired_device_is_refused() {
    let daemon = Daemon::start().await;
    let stranger = DeviceKey::generate().unwrap();
    let error = refused(daemon.client_on(&stranger, None).await).await;
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert!(error.message.contains("not signed in"), "{}", error.message);
    let error = refused(daemon.client_on(&stranger, Some("NOPE0-NOPE0")).await).await;
    assert_eq!(error.code, ErrorCode::Forbidden);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_may_send_only_so_much_before_it_is_authenticated() {
    let daemon = Daemon::start().await;
    let hello = |client: String| {
        ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client,
            resume: Vec::new(),
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        })
    };
    let stranger = DeviceKey::generate().unwrap();
    // A hello over the share is never read whole: the connection closes on it unanswered.
    let mut client = daemon.client_on(&stranger, None).await;
    let text = serde_json::to_string(&hello("x".repeat(tunnel::UNAUTHENTICATED_BYTES))).unwrap();
    let _ = client.ws.send(Message::text(text)).await;
    assert_eq!(client.try_recv().await, None);
    // One within it is read, and the stranger refused.
    let mut client = daemon.client_on(&stranger, None).await;
    client
        .send(&hello("x".repeat(tunnel::UNAUTHENTICATED_BYTES / 2)))
        .await;
    let ServerMessage::Error { error, .. } = client.recv().await else {
        panic!("expected the stranger refused");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    // Authenticated, a device is no longer limited.
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let token = "x".repeat(2 * tunnel::UNAUTHENTICATED_BYTES);
    owner
        .send(&ClientMessage::Sync {
            token: token.clone(),
        })
        .await;
    assert_eq!(owner.recv().await, ServerMessage::Synced { token });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_strangers_are_capped_before_tls_but_signed_in_devices_are_not() {
    let daemon = Daemon::start().await;
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    // Strangers that connect and say nothing fill their address's share.
    let mut strangers = Vec::new();
    for _ in 0..tunnel::UNAUTHENTICATED_PER_PEER {
        strangers.push(TcpStream::connect(daemon.addr).await.unwrap());
    }
    let connect = || Client::connect(daemon.addr, &daemon.fingerprint, &daemon.owner, None, None);
    // Once the daemon took every one of them, a device not signed in yet is refused before
    // its TLS starts. One that got in first took a stranger's place, and that stranger was
    // refused instead: another one takes it.
    tokio::time::timeout(TIMEOUT, async {
        while connect().await.is_ok() {
            strangers.push(TcpStream::connect(daemon.addr).await.unwrap());
        }
    })
    .await
    .unwrap();
    // The device that signed in before them is untouched.
    owner.send(&ClientMessage::Sync { token: "t".into() }).await;
    assert_eq!(
        owner.recv().await,
        ServerMessage::Synced { token: "t".into() }
    );
    // Strangers gone free their places.
    drop(strangers);
    let mut device = tokio::time::timeout(TIMEOUT, async {
        loop {
            match connect().await {
                Ok(device) => return device,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(device.hello(Vec::new()).await.role, Role::Owner);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_listen_address_serves_clients() {
    let daemon = Daemon::start().await;
    for addr in [daemon.other, daemon.addr] {
        let mut client = Client::connect(addr, &daemon.fingerprint, &daemon.owner, None, None)
            .await
            .unwrap();
        let hello = client.hello(Vec::new()).await;
        assert_eq!(hello.role, Role::Owner);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunneled_client_is_authenticated_as_a_direct_one() {
    let daemon = Daemon::start().await;
    let mut client =
        Client::connect_tunneled(daemon.tunnel, &daemon.fingerprint, &daemon.owner, None)
            .await
            .unwrap();
    let hello = client.hello(Vec::new()).await;
    assert_eq!(hello.role, Role::Owner);
    let session = daemon.create_session("s-tunnel");
    let mut head = 0;
    for n in 0..300 {
        head = daemon
            .append(&session, added(&format!("i{n}"), &"x".repeat(1000)))
            .seq;
    }
    client.subscribe(&session, 0).await;
    client.read_until(|view| view.last_seq() == head).await;
    let seqs: Vec<Seq> = client.view.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=head).collect::<Vec<_>>());

    // A device the daemon does not know gets no further through the tunnel than directly.
    let stranger = DeviceKey::generate().unwrap();
    let client = Client::connect_tunneled(daemon.tunnel, &daemon.fingerprint, &stranger, None)
        .await
        .unwrap();
    assert_eq!(refused(client).await.code, ErrorCode::Forbidden);

    // Cloudflare relays only ciphertext: the daemon's certificate is still pinned inside.
    let other = tempfile::tempdir().unwrap();
    let replaced = Tls::load_or_create(other.path(), "localhost").unwrap();
    let err = Client::connect_tunneled(daemon.tunnel, replaced.fingerprint(), &daemon.owner, None)
        .await
        .err()
        .expect("the tunneled handshake succeeded against an unpinned certificate");
    assert!(
        err.to_string()
            .contains(&format!("fingerprint is {}", daemon.fingerprint)),
        "{err}"
    );
}

/// The address Cloudflare names for a test's tunneled clients.
const CLIENT_IP: &str = "203.0.113.7";

/// The frames of a tunnel to `tunnel`, as `cloudflared` opens it for a client at `client_ip`,
/// with an `Origin` header if given; nothing is said inside yet.
async fn tunnel_from(
    tunnel: SocketAddr,
    client_ip: &str,
    origin: Option<&str>,
) -> anyhow::Result<tunnel::Frames> {
    let tcp = TcpStream::connect(tunnel).await.unwrap();
    let mut request = format!("ws://{tunnel}/").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("cf-connecting-ip", client_ip.parse().unwrap());
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
    }
    let (outer, _) =
        tokio_tungstenite::client_async_with_config(request, tcp, Some(tunnel::config())).await?;
    Ok(tunnel::Frames::new(outer))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tunnel_caps_strangers_but_not_signed_in_devices() {
    let daemon = Daemon::start().await;
    // Strangers that open a tunnel and say nothing in it fill their client's share.
    let mut strangers = Vec::new();
    for _ in 0..tunnel::UNAUTHENTICATED_PER_CLIENT {
        strangers.push(tunnel_from(daemon.tunnel, CLIENT_IP, None).await.unwrap());
    }
    let refused = tunnel_from(daemon.tunnel, CLIENT_IP, None)
        .await
        .err()
        .unwrap();
    assert!(refused.to_string().contains("429"), "{refused}");
    // Another client still gets in.
    let other = tunnel_from(daemon.tunnel, "198.51.100.1", None)
        .await
        .unwrap();
    drop(other);

    // A stranger gone frees its place.
    drop(strangers.pop());
    tokio::time::timeout(TIMEOUT, async {
        while tunnel_from(daemon.tunnel, CLIENT_IP, None).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(strangers);

    // Devices that authenticated are not counted: more of them than the cap stay connected,
    // and a stranger still gets in beside them.
    let mut devices = Vec::new();
    for _ in 0..=tunnel::UNAUTHENTICATED_PER_CLIENT {
        let mut device = tokio::time::timeout(TIMEOUT, async {
            loop {
                match Client::connect_tunneled(
                    daemon.tunnel,
                    &daemon.fingerprint,
                    &daemon.owner,
                    None,
                )
                .await
                {
                    Ok(device) => return device,
                    // The strangers above may not all have been noticed gone yet.
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(device.hello(Vec::new()).await.role, Role::Owner);
        devices.push(device);
    }
    tunnel_from(daemon.tunnel, CLIENT_IP, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tunnel_refuses_browsers_and_anything_but_an_upgrade() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let daemon = Daemon::start().await;
    let err = Client::connect_tunneled(
        daemon.tunnel,
        &daemon.fingerprint,
        &daemon.owner,
        Some("https://evil.example.com"),
    )
    .await
    .err()
    .expect("a request with an Origin header was upgraded");
    assert!(err.to_string().contains("403"), "{err}");

    // A plain request gets nothing it could use.
    let mut tcp = TcpStream::connect(daemon.tunnel).await.unwrap();
    tcp.write_all(b"GET / HTTP/1.1\r\nHost: box.example.com\r\n\r\n")
        .await
        .unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(TIMEOUT, tcp.read_to_end(&mut answer))
        .await
        .unwrap()
        .unwrap();
    let answer = String::from_utf8_lossy(&answer);
    assert!(
        !answer.contains("200 OK") && !answer.contains("101"),
        "{answer}"
    );

    // Direct listeners speak TLS only: an upgrade without it goes nowhere.
    let direct = Client::connect_tunneled(daemon.addr, &daemon.fingerprint, &daemon.owner, None);
    assert!(
        tokio::time::timeout(TIMEOUT, direct)
            .await
            .unwrap()
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_client_rejects_a_changed_certificate() {
    let daemon = Daemon::start().await;
    let other = tempfile::tempdir().unwrap();
    let replaced = Tls::load_or_create(other.path(), "localhost").unwrap();
    let err = Client::connect(
        daemon.addr,
        replaced.fingerprint(),
        &daemon.owner,
        None,
        None,
    )
    .await
    .err()
    .expect("the handshake succeeded against an unpinned certificate");
    let err = err.to_string();
    assert!(
        err.contains(&format!("fingerprint is {}", daemon.fingerprint)),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminals_are_for_owners_only() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let open = |id: &str, assertion| {
        ClientMessage::Command(Command {
            id: CommandId::new(id),
            body: CommandBody::OpenTerminal {
                session_id: session.clone(),
                cols: 80,
                rows: 24,
                assertion,
            },
            trace: None,
        })
    };
    member.send(&open("c1", None)).await;
    let ServerMessage::CommandRejected { error, .. } = member.recv().await else {
        panic!("expected a rejection");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
    // Members still drive sessions.
    member
        .send(&ClientMessage::Command(Command {
            id: CommandId::new("c2"),
            body: CommandBody::SendPrompt {
                session_id: session.clone(),
                text: "hi".into(),
                images: Vec::new(),
                files: Vec::new(),
            },
            trace: None,
        }))
        .await;
    assert!(matches!(
        member.recv().await,
        ServerMessage::CommandAccepted { .. }
    ));
    // And edit their queues, as whoever may prompt a session may.
    let prompt_id = herder_protocol::PromptId::new("p1");
    let edits = [
        CommandBody::RemoveQueued {
            session_id: session.clone(),
            prompt_id: prompt_id.clone(),
        },
        CommandBody::MoveQueued {
            session_id: session.clone(),
            prompt_id: prompt_id.clone(),
            before: None,
        },
        CommandBody::SendQueuedNow {
            session_id: session.clone(),
            prompt_id: prompt_id.clone(),
        },
        CommandBody::MergeQueued {
            session_id: session.clone(),
            prompt_ids: vec![prompt_id, herder_protocol::PromptId::new("p2")],
        },
    ];
    for (n, edit) in edits.into_iter().enumerate() {
        assert!(matches!(
            member.command(&format!("q{n}"), edit).await,
            ServerMessage::CommandAccepted { .. }
        ));
    }

    // The owner opens one, with Face ID; the member never hears of it.
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let passkey = Authenticator::of(&daemon.auth, "tomas").unwrap();
    let assertion = fresh(&mut owner, &passkey).await;
    owner.send(&open("c3", Some(assertion))).await;
    assert!(
        matches!(owner.recv().await, ServerMessage::Terminals { terminals } if terminals.len() == 1)
    );
    assert!(matches!(
        owner.recv().await,
        ServerMessage::CommandAccepted {
            result: CommandResult::TerminalOpened { .. },
            ..
        }
    ));
    let prompt = CommandBody::SendPrompt {
        session_id: session.clone(),
        text: "hi".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    assert!(matches!(
        member.command("c4", prompt).await,
        ServerMessage::CommandAccepted { .. }
    ));
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compose_down_is_for_owners_only() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let down = || CommandBody::ComposeDown {
        session_id: session.clone(),
        project: "app".into(),
    };
    let ServerMessage::CommandRejected { error, .. } = member.command("c1", down()).await else {
        panic!("expected a rejection");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);

    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    // The owner's reaches the backend, which this one does not support.
    let ServerMessage::CommandRejected { error, .. } = owner.command("c2", down()).await else {
        panic!("expected the test backend's rejection");
    };
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn endpoint_account_commands_go_to_the_accounts_never_echoing_the_key() {
    // This daemon has no accounts to change (`Logins::default`): the commands reach them, not
    // the session backend, and are refused without the key; login.rs covers their effect.
    let daemon = Daemon::start().await;
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let key = || herder_protocol::SecretValue::new("cpa_client_key").unwrap();
    let commands = [
        CommandBody::AddEndpointAccount {
            account_id: AccountId::new("fleet"),
            provider: Provider::Claude,
            label: None,
            endpoint: "http://127.0.0.1:8317".into(),
            key: Some(key()),
            key_secret: None,
        },
        CommandBody::SetAccountSettings {
            account_id: AccountId::new("fleet"),
            label: "Fleet".into(),
            config_dir: None,
            fallback: None,
            endpoint: Some("http://127.0.0.1:8318".into()),
            key: None,
            key_secret: None,
        },
        CommandBody::SetAccountSettings {
            account_id: AccountId::new("fleet"),
            label: "Fleet".into(),
            config_dir: None,
            fallback: None,
            endpoint: None,
            key: Some(key()),
            key_secret: None,
        },
        CommandBody::AddEndpointAccount {
            account_id: AccountId::new("hub"),
            provider: Provider::Claude,
            label: None,
            endpoint: "https://hub.example.com:8317".into(),
            key: None,
            key_secret: Some("CLIPROXYAPI_KEY".parse().unwrap()),
        },
    ];
    for (n, command) in commands.into_iter().enumerate() {
        let error = rejected(&mut owner, &format!("c{n}"), command).await;
        assert_eq!(error.code, ErrorCode::Unsupported, "{}", error.message);
        assert!(!error.message.contains("cpa_client_key"));
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_owners_remove_an_account_and_it_goes_to_the_accounts() {
    let daemon = Daemon::start().await;
    let remove = || CommandBody::RemoveAccount {
        account_id: AccountId::new("work"),
    };
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let error = rejected(&mut member, "c1", remove()).await;
    assert_eq!(error.code, ErrorCode::Forbidden, "{}", error.message);

    // This daemon has no accounts to change (`Logins::default`): the owner's reaches them,
    // not the session backend; login.rs covers its effect.
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let error = rejected(&mut owner, "c2", remove()).await;
    assert_eq!(error.code, ErrorCode::Unsupported, "{}", error.message);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_owners_change_the_skill_library() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let commands = || {
        [
            CommandBody::PutSkill {
                name: "deploy".into(),
                files: vec![herder_protocol::SkillFile {
                    path: "SKILL.md".into(),
                    data: herder_protocol::Bytes(b"---".to_vec()),
                    executable: false,
                }],
            },
            CommandBody::DeleteSkill {
                name: "deploy".into(),
            },
            CommandBody::ImportSkill {
                git_url: "https://github.com/you/skills".into(),
                path: None,
            },
            CommandBody::SetSkillEnabled {
                name: "deploy".into(),
                enabled: false,
            },
        ]
    };
    for (n, body) in commands().into_iter().enumerate() {
        let id = format!("m{n}");
        let ServerMessage::CommandRejected { error, .. } = member.command(&id, body).await else {
            panic!("expected a rejection");
        };
        assert_eq!(error.code, ErrorCode::Forbidden);
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);

    // Owners reach the backend.
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    for (n, body) in commands().into_iter().enumerate() {
        let id = format!("o{n}");
        let ServerMessage::CommandRejected { error, .. } = owner.command(&id, body).await else {
            panic!("expected the test backend's rejection");
        };
        assert_eq!(error.code, ErrorCode::Unsupported);
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_owners_administer_web_artifacts() {
    let daemon = Daemon::start().await;
    let commands = || {
        [
            CommandBody::GetWebArtifacts,
            CommandBody::SetWebArtifacts {
                settings: Box::default(),
            },
            CommandBody::CheckWebArtifacts {
                settings: Box::default(),
            },
            CommandBody::ListPublishedArtifacts,
            CommandBody::UnpublishArtifact {
                artifact_id: herder_protocol::ArtifactId::new("01J9ARTIFACT"),
            },
        ]
    };
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    for (n, body) in commands().into_iter().enumerate() {
        let ServerMessage::CommandRejected { error, .. } =
            member.command(&format!("m{n}"), body).await
        else {
            panic!("expected a rejection");
        };
        assert_eq!(error.code, ErrorCode::Forbidden, "{}", error.message);
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    for (n, body) in commands().into_iter().enumerate() {
        let ServerMessage::CommandRejected { error, .. } =
            owner.command(&format!("o{n}"), body).await
        else {
            panic!("expected the test backend's rejection");
        };
        assert_eq!(error.code, ErrorCode::Unsupported);
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_owners_set_how_a_hub_is_reached_from_outside() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let set = || CommandBody::SetRemoteAccess {
        settings: Box::default(),
    };
    let ServerMessage::CommandRejected { error, .. } = member.command("m1", set()).await else {
        panic!("expected a rejection");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);
    // What a hub offers, and enrolling a device's own key, are for every client device: they
    // reach the backend as the device's own commands, which a daemon refuses.
    for (n, body) in [
        CommandBody::GetRemoteAccess,
        CommandBody::EnrollWireGuard {
            public_key: "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=".into(),
        },
        CommandBody::UnenrollWireGuard,
        CommandBody::GetRelayToken,
        CommandBody::RegisterPush {
            registration: herder_protocol::PushRegistration {
                token: "a1b2c3".into(),
                environment: herder_protocol::PushEnvironment::Production,
                topic: "sh.herder.Herder".into(),
            },
        },
        CommandBody::UnregisterPush,
    ]
    .into_iter()
    .enumerate()
    {
        let ServerMessage::CommandRejected { error, .. } =
            member.command(&format!("m{}", n + 2), body).await
        else {
            panic!("expected the backend's rejection");
        };
        assert_eq!(error.code, ErrorCode::Unsupported);
    }
    // Only the relay token is a command of the user's.
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);

    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let ServerMessage::CommandRejected { error, .. } = owner.command("o1", set()).await else {
        panic!("expected the test backend's rejection");
    };
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browsing_folders_is_for_owners_only_and_never_remembered() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let list = || CommandBody::ListDirectory {
        path: "/srv".into(),
    };
    for body in [
        list(),
        CommandBody::AddProject {
            path: "/srv/app".into(),
        },
        CommandBody::SetProjectSettings {
            project_id: herder_protocol::ProjectId::new("github.com/org/app"),
            name: None,
            default_permission_mode: None,
            default_account: None,
            setup_command: None,
            icon_background: None,
            private_artifacts: false,
        },
        CommandBody::RemoveProject {
            project_id: herder_protocol::ProjectId::new("github.com/org/app"),
        },
        CommandBody::SetProjectIcon {
            project_id: herder_protocol::ProjectId::new("github.com/org/app"),
            icon: None,
        },
    ] {
        let ServerMessage::CommandRejected { error, .. } = member.command("c1", body).await else {
            panic!("expected a rejection");
        };
        assert_eq!(error.code, ErrorCode::Forbidden);
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);

    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    // A listing changes nothing: a resend under the same id lists again.
    for _ in 0..2 {
        let ServerMessage::CommandAccepted { result, .. } = owner.command("c2", list()).await
        else {
            panic!("expected a listing");
        };
        assert!(matches!(result, CommandResult::Directory { .. }));
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn members_fetch_project_icons_afresh_on_every_resend() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    for _ in 0..2 {
        let body = CommandBody::GetProjectIcon {
            project_id: herder_protocol::ProjectId::new("github.com/org/app"),
        };
        let ServerMessage::CommandAccepted { result, .. } = member.command("c1", body).await else {
            panic!("expected the icon");
        };
        assert!(matches!(result, CommandResult::ProjectIcon { .. }));
    }
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forking_a_session_is_for_owners_only() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let fork = || CommandBody::ForkSession {
        session_id: SessionId::new("s1"),
        account_id: None,
        relay: None,
    };
    let ServerMessage::CommandRejected { error, .. } = member.command("c1", fork()).await else {
        panic!("expected a rejection");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert!(error.message.contains("owners only"), "{}", error.message);
    // Nor may a member upload a history to fork, which could put words in others' mouths.
    let upload = CommandBody::UploadHistory {
        session_id: SessionId::new("s1"),
        part: herder_protocol::HistoryPart::Events { events: Vec::new() },
    };
    let ServerMessage::CommandRejected { error, .. } = member.command("c3", upload).await else {
        panic!("expected a rejection");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 0);

    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    // The owner's reaches the backend.
    let ServerMessage::CommandRejected { error, .. } = owner.command("c2", fork()).await else {
        panic!("expected the test backend's rejection");
    };
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_output_survives_a_disconnect_in_the_scrollback() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let passkey = Authenticator::of(&daemon.auth, "tomas").unwrap();
    let open = CommandBody::OpenTerminal {
        session_id: session.clone(),
        cols: 80,
        rows: 24,
        assertion: Some(fresh(&mut client, &passkey).await),
    };
    client
        .send(&ClientMessage::Command(Command {
            id: CommandId::new("c1"),
            body: open,
            trace: None,
        }))
        .await;
    let ServerMessage::Terminals { terminals } = client.recv().await else {
        panic!("expected the terminal list");
    };
    let ServerMessage::CommandAccepted {
        result: CommandResult::TerminalOpened { terminal_id },
        ..
    } = client.recv().await
    else {
        panic!("expected the terminal to open");
    };
    let listed = Terminal {
        terminal_id: terminal_id.clone(),
        purpose: TerminalPurpose::Shell {
            session_id: session.clone(),
        },
    };
    assert_eq!(terminals, std::slice::from_ref(&listed));
    let input = |line: &str| CommandBody::TerminalInput {
        terminal_id: terminal_id.clone(),
        data: herder_protocol::Bytes(format!("{line}\n").into_bytes()),
    };
    client
        .send(&ClientMessage::Command(Command {
            id: CommandId::new("c2"),
            body: input("printf 'he%s\\n' llo"),
            trace: None,
        }))
        .await;
    let mut seen = Vec::new();
    let mut accepted = false;
    while !accepted || !String::from_utf8_lossy(&seen).contains("hello") {
        match client.recv().await {
            ServerMessage::TerminalOutput { data, .. } => seen.extend(data.0),
            ServerMessage::CommandAccepted { .. } => accepted = true,
            other => panic!("unexpected {other:?}"),
        }
    }
    drop(client);

    // A new connection lists the terminal, and attaching replays what it wrote.
    let mut client = daemon.client().await;
    client
        .send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "test".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        }))
        .await;
    assert!(matches!(client.recv().await, ServerMessage::Hello(_)));
    assert!(matches!(
        client.recv().await,
        ServerMessage::Sessions { .. }
    ));
    assert!(matches!(
        client.recv().await,
        ServerMessage::Accounts { .. }
    ));
    assert!(matches!(
        client.recv().await,
        ServerMessage::Providers { .. }
    ));
    assert_eq!(
        client.recv().await,
        ServerMessage::Terminals {
            terminals: vec![listed]
        }
    );
    let attach = CommandBody::AttachTerminal {
        terminal_id: terminal_id.clone(),
        assertion: Some(fresh(&mut client, &passkey).await),
    };
    let ServerMessage::TerminalOutput { data, .. } = client.command("c3", attach).await else {
        panic!("expected the scrollback");
    };
    assert!(String::from_utf8_lossy(&data.0).contains("hello"));
    assert!(matches!(
        client.recv().await,
        ServerMessage::CommandAccepted { .. }
    ));

    // Exiting the shell closes the terminal.
    client
        .send(&ClientMessage::Command(Command {
            id: CommandId::new("c4"),
            body: input("exit 3"),
            trace: None,
        }))
        .await;
    // The input's acceptance may arrive before or after the shell exits.
    let (mut closed, mut listed, mut accepted) = (None, false, false);
    while !(listed && accepted) {
        match client.recv().await {
            ServerMessage::TerminalClosed {
                terminal_id: id,
                exit_code,
            } => closed = Some((id, exit_code)),
            ServerMessage::Terminals { terminals } => {
                assert!(terminals.is_empty() && closed.is_some(), "{terminals:?}");
                listed = true;
            }
            ServerMessage::CommandAccepted { .. } => accepted = true,
            ServerMessage::TerminalOutput { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(closed, Some((terminal_id.clone(), Some(3))));
    let attach = CommandBody::AttachTerminal {
        terminal_id,
        assertion: Some(fresh(&mut client, &passkey).await),
    };
    assert!(matches!(
        client.command("c5", attach).await,
        ServerMessage::CommandRejected { error, .. } if error.code == ErrorCode::NotFound
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoking_a_device_disconnects_and_refuses_it() {
    let daemon = Daemon::start().await;
    let device = daemon.member("bob");
    let mut client = daemon.client_on(&device, None).await;
    let hello = client.hello(Vec::new()).await;
    assert!(daemon.auth.revoke(&hello.device_id).unwrap());
    assert!(
        client.try_recv().await.is_none(),
        "the connection stayed open"
    );
    let error = refused(daemon.client_on(&device, None).await).await;
    assert_eq!(error.code, ErrorCode::Forbidden);
}

/// The refusal of `body` on `client`.
async fn rejected(client: &mut Client, id: &str, body: CommandBody) -> ErrorInfo {
    let ServerMessage::CommandRejected { error, .. } = client.command(id, body).await else {
        panic!("expected a refusal");
    };
    error
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_revokes_a_device_and_it_is_disconnected() {
    let daemon = Daemon::start_unclaimed().await;
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let device = DeviceKey::generate().unwrap();
    daemon
        .auth
        .legacy_user("bob", Role::Member, &device.fingerprint());
    let mut bob = daemon.client_on(&device, None).await;
    let bob_hello = bob.hello(Vec::new()).await;
    let revoke = CommandBody::RevokeDevice {
        device_id: bob_hello.device_id.clone(),
        assertion: None,
    };

    assert_eq!(
        rejected(&mut bob, "v1", revoke.clone()).await.code,
        ErrorCode::Forbidden
    );
    assert!(matches!(
        owner.command("v2", revoke).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert!(bob.try_recv().await.is_none(), "the connection stayed open");
    let error = refused(daemon.client_on(&device, None).await).await;
    assert_eq!(error.code, ErrorCode::Forbidden);
    // Bob stays a user, with no devices.
    let users = daemon.auth.users();
    assert!(users[1].devices.is_empty(), "{users:?}");
    let gone = CommandBody::RevokeDevice {
        device_id: bob_hello.device_id,
        assertion: None,
    };
    assert_eq!(
        rejected(&mut owner, "v4", gone).await.code,
        ErrorCode::NotFound
    );
}

/// The config file every test daemon starts with.
const CONFIG: &str = "# mine\nlisten = \"0.0.0.0:7447\" # everywhere\n";

/// The settings a `settings` answer carries, and whether they need a restart.
fn settings_answer(message: ServerMessage) -> (DaemonSettings, bool) {
    match message {
        ServerMessage::CommandAccepted {
            result:
                CommandResult::Settings {
                    settings,
                    restart_required,
                    ..
                },
            ..
        } => (*settings, restart_required),
        other => panic!("not settings: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_changes_the_settings_which_apply_on_restart() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let (settings, restart_required) =
        settings_answer(client.command("c1", CommandBody::GetSettings).await);
    assert!(!restart_required);
    assert!(!settings.failover.pin);

    let mut changed = settings.clone();
    changed.listen = vec!["127.0.0.1:7999".into(), "[::1]:7999".into()];
    changed.failover.pin = true;
    let set = CommandBody::SetSettings {
        settings: Box::new(changed.clone()),
    };
    let (settings, restart_required) = settings_answer(client.command("c2", set).await);
    assert_eq!(settings, changed);
    assert!(restart_required);
    assert_eq!(
        std::fs::read_to_string(&daemon.config).unwrap(),
        CONFIG.replace("\"0.0.0.0:7447\"", "[\"127.0.0.1:7999\", \"[::1]:7999\"]")
            + "\n[failover]\npin = true\n"
    );
    // Still not in effect for whoever asks next.
    let (_, restart_required) =
        settings_answer(client.command("c3", CommandBody::GetSettings).await);
    assert!(restart_required);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hello_names_the_public_addresses_an_owner_sets_from_the_next_connection() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    let listening = [daemon.addr.to_string(), daemon.other.to_string()];
    assert_eq!(client.hello(Vec::new()).await.addresses, listening);
    let (settings, _) = settings_answer(client.command("c1", CommandBody::GetSettings).await);
    assert!(settings.public_addresses.is_empty());

    let mut changed = settings.clone();
    changed.public_addresses = vec!["https://box.example.com/".into()];
    let set = CommandBody::SetSettings {
        settings: Box::new(changed),
    };
    let (settings, restart_required) = settings_answer(client.command("c2", set).await);
    assert_eq!(settings.public_addresses, ["wss://box.example.com"]);
    assert!(!restart_required);

    let mut next = daemon.client().await;
    let hello = next.hello(Vec::new()).await;
    assert_eq!(
        hello.addresses,
        [&listening[..], &["wss://box.example.com".to_owned()]].concat()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_the_daemon_cannot_run_with_are_refused() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    let (settings, _) = settings_answer(client.command("c1", CommandBody::GetSettings).await);
    let mut cases = Vec::new();
    let mut new = settings.clone();
    // TEST-NET-3: never an address of this machine.
    new.listen = vec!["127.0.0.1:7447".into(), "203.0.113.9:7447".into()];
    cases.push(new);
    let mut new = settings.clone();
    new.listen = vec!["everywhere".into()];
    cases.push(new);
    let mut new = settings.clone();
    new.listen = Vec::new();
    cases.push(new);
    let mut new = settings.clone();
    new.listen = vec!["127.0.0.1:7447".into(), "127.0.0.1:7447".into()];
    cases.push(new);
    let mut new = settings.clone();
    new.resources.nice = 30;
    cases.push(new);
    let mut new = settings.clone();
    new.backup.attachments = true;
    cases.push(new);
    for (n, new) in cases.into_iter().enumerate() {
        let set = CommandBody::SetSettings {
            settings: Box::new(new),
        };
        assert!(matches!(
            client.command(&format!("c{}", n + 2), set).await,
            ServerMessage::CommandRejected { error, .. } if error.code == ErrorCode::BadRequest
        ));
    }
    assert_eq!(std::fs::read_to_string(&daemon.config).unwrap(), CONFIG);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_is_answered_before_the_daemon_stops() {
    let daemon = Daemon::start().await;
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    assert!(matches!(
        client.command("c1", CommandBody::RestartDaemon).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    tokio::time::timeout(Duration::from_secs(5), daemon.shutdown.cancelled())
        .await
        .unwrap();
    assert!(settings::restart_requested());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updates_are_refused_for_members_and_where_no_service_restarts_the_daemon() {
    let daemon = Daemon::start().await;
    let update = CommandBody::UpdateDaemon {
        when: herder_protocol::UpdateWhen::Idle,
    };
    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    assert!(matches!(
        member.command("m1", update.clone()).await,
        ServerMessage::CommandRejected { error, .. } if error.code == ErrorCode::Forbidden
    ));

    // This daemon runs in a test, not as the service herder installed.
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    assert!(matches!(
        owner.command("c1", update).await,
        ServerMessage::CommandRejected { error, .. }
            if error.code == ErrorCode::Unsupported && error.message.contains("herder update")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owners_put_and_list_bots_and_members_are_refused() {
    let daemon = Daemon::start().await;
    let mut owner = daemon.client().await;
    owner.hello(Vec::new()).await;
    let bot = herder_protocol::Bot {
        bot_id: herder_protocol::BotId::new("tg"),
        kind: herder_protocol::BotKind::Telegram,
        name: "herder".into(),
        token: "TELEGRAM_TOKEN".parse().unwrap(),
        app_token: None,
        allow: Vec::new(),
        defaults: herder_protocol::BotDefaults::default(),
        channel_bindings: Vec::new(),
        instructions: None,
    };
    let put = CommandBody::PutBot {
        bot: Box::new(bot.clone()),
    };
    assert!(matches!(
        owner.command("c1", put.clone()).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert_eq!(
        owner.command("c2", CommandBody::ListBots).await,
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("c2"),
            result: CommandResult::Bots {
                bots: vec![bot.clone()]
            },
        }
    );

    let device = daemon.member("bob");
    let mut member = daemon.client_on(&device, None).await;
    member.hello(Vec::new()).await;
    let remove = CommandBody::RemoveBot {
        bot_id: bot.bot_id.clone(),
    };
    for (n, command) in [
        CommandBody::ListBots,
        put,
        remove,
        CommandBody::GetBotStatus,
        CommandBody::GetBotMemory {
            bot_id: bot.bot_id.clone(),
        },
        CommandBody::SetBotFact {
            bot_id: bot.bot_id.clone(),
            fact_id: None,
            text: "Ada leads payments".into(),
        },
        CommandBody::ClearBotMemory {
            bot_id: bot.bot_id.clone(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        assert!(matches!(
            member.command(&format!("m{n}"), command).await,
            ServerMessage::CommandRejected { error, .. } if error.code == ErrorCode::Forbidden
        ));
    }
    assert_eq!(
        crate::Config::load_file(&daemon.config).unwrap().bots,
        [bot]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_act_for_a_bot_person_as_the_user_they_are_linked_to() {
    let daemon = Daemon::start().await;
    let mut owner_client = daemon.client().await;
    let owner = owner_client.hello(Vec::new()).await.user_id;
    let device = daemon.member("bob");
    let mut member_client = daemon.client_on(&device, None).await;
    let member = member_client.hello(Vec::new()).await.user_id;
    let person = |id: &str, name: &str, user_id: Option<&UserId>| herder_protocol::BotUser {
        external_user_id: id.into(),
        display_name: name.into(),
        dm: true,
        channels: true,
        approve: false,
        notify: false,
        owner: false,
        user_id: user_id.cloned(),
    };
    let mut bot = herder_protocol::Bot {
        bot_id: herder_protocol::BotId::new("tg"),
        kind: herder_protocol::BotKind::Telegram,
        name: "trash-can".into(),
        token: "TELEGRAM_TOKEN".parse().unwrap(),
        app_token: None,
        allow: vec![
            person("1", "Ada", Some(&owner)),
            person("2", "Bob", Some(&member)),
            person("3", "Kim", None),
        ],
        defaults: herder_protocol::BotDefaults::default(),
        channel_bindings: Vec::new(),
        instructions: None,
    };
    let put = |bot: &herder_protocol::Bot| CommandBody::PutBot {
        bot: Box::new(bot.clone()),
    };

    // Only owners link people, and only to users paired with the daemon.
    assert!(matches!(
        member_client.command("m1", put(&bot)).await,
        ServerMessage::CommandRejected { error, .. } if error.code == ErrorCode::Forbidden
    ));
    let mut ghost = bot.clone();
    ghost
        .allow
        .push(person("4", "Cy", Some(&UserId::new("ghost"))));
    assert!(matches!(
        owner_client.command("c1", put(&ghost)).await,
        ServerMessage::CommandRejected { error, .. }
            if error.code == ErrorCode::BadRequest && error.message.contains("Cy is linked to ghost")
    ));
    assert_eq!(crate::Config::load_file(&daemon.config).unwrap().bots, []);
    assert!(matches!(
        owner_client.command("c2", put(&bot)).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));

    // A turn Ada prompted acts as the owner she is linked to; Bob's as a member; Kim's as no one.
    let control = &daemon.control;
    let list_secrets = || CommandBody::ListSecrets;
    let via = |name: &str| UserId::new(format!("via trash-can, {name}"));
    // Past the owners-only check, a host with no hub keeps no secrets.
    let ada = control
        .command(SessionId::new("s1"), via("Ada"), list_secrets())
        .await
        .unwrap_err();
    assert_ne!(ada.code, ErrorCode::Forbidden, "{ada:?}");
    // But no agent handles a secret's value, an owner's turn's neither.
    let value = CommandBody::PutSecret {
        set: "prod".into(),
        name: "API_KEY".into(),
        description: "The API key".into(),
        value: herder_protocol::SecretValue::new("s3cret").unwrap(),
        assertion: None,
    };
    let refused = control
        .command(SessionId::new("s1"), via("Ada"), value)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(refused.message.contains("store_secret"), "{refused:?}");
    // Nor signs a provider login in or out, though it may list them.
    let start = CommandBody::StartProviderLogin {
        provider: herder_protocol::Provider::Claude,
        name: None,
    };
    let refused = control
        .command(SessionId::new("s1"), via("Ada"), start)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    let listed = control
        .command(
            SessionId::new("s1"),
            via("Ada"),
            CommandBody::ListProviderLogins,
        )
        .await
        .unwrap_err();
    assert_ne!(listed.code, ErrorCode::Forbidden, "{listed:?}");
    let take = CommandBody::GetSecretToStore {
        session_id: SessionId::new("s1"),
        approval_id: herder_protocol::ApprovalId::new("secret-1"),
    };
    let refused = control
        .command(SessionId::new("s1"), via("Ada"), take)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(matches!(
        control
            .command(SessionId::new("s1"), via("Ada"), CommandBody::GetSettings)
            .await,
        Ok(CommandResult::Settings { .. })
    ));
    let bob = control
        .command(SessionId::new("s1"), via("Bob"), list_secrets())
        .await
        .unwrap_err();
    assert_eq!(bob.code, ErrorCode::Forbidden);
    let kim = control
        .command(SessionId::new("s1"), via("Kim"), list_secrets())
        .await
        .unwrap_err();
    assert_eq!(kim.code, ErrorCode::Forbidden);
    assert_eq!(
        kim.message,
        "this turn was sent by Kim via trash-can, who isn't linked to a herder user; an owner \
         can link them in the bot's People"
    );
    let gone = control
        .command(
            SessionId::new("s1"),
            UserId::new("gone"),
            CommandBody::GetSettings,
        )
        .await
        .unwrap_err();
    assert_eq!(
        gone.message,
        "this turn was sent by gone, who isn't paired with localhost; prompt the session \
         yourself in a herder app and its agents act for you: \
         herder://session?host=host&session=s1"
    );

    // Two people of one name share a link only when both have it.
    bot.allow.push(person("5", "Ada", None));
    assert!(matches!(
        owner_client.command("c3", put(&bot)).await,
        ServerMessage::CommandAccepted { .. }
    ));
    let twin = control
        .command(SessionId::new("s1"), via("Ada"), CommandBody::GetSettings)
        .await
        .unwrap_err();
    assert_eq!(twin.code, ErrorCode::Forbidden);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_run_commands_as_their_user_within_its_role() {
    let daemon = Daemon::start().await;
    let owner = daemon.client().await.hello(Vec::new()).await.user_id;
    let device = daemon.member("bob");
    let member = daemon
        .client_on(&device, None)
        .await
        .hello(Vec::new())
        .await
        .user_id;
    let control = &daemon.control;
    let browse = || CommandBody::ListDirectory { path: "/".into() };

    assert!(matches!(
        control
            .command(SessionId::new("s1"), owner.clone(), browse())
            .await,
        Ok(CommandResult::Directory { .. })
    ));
    assert!(matches!(
        control
            .command(
                SessionId::new("s1"),
                owner.clone(),
                CommandBody::GetSettings
            )
            .await,
        Ok(CommandResult::Settings { .. })
    ));
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);

    // A member's agent gets a member's rights only.
    for command in [browse(), CommandBody::GetSettings] {
        let error = control
            .command(SessionId::new("s1"), member.clone(), command)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Forbidden);
    }

    // No agent opens a terminal or mints a pairing code, whoever it acts for; nor does one
    // whose user is gone.
    let refused = [
        CommandBody::OpenTerminal {
            session_id: SessionId::new("s1"),
            cols: 80,
            rows: 24,
            assertion: None,
        },
        CommandBody::LogInAccount {
            account_id: AccountId::new("claude-main"),
            cols: 80,
            rows: 24,
        },
        CommandBody::RevokeDevice {
            device_id: DeviceId::new("d1"),
            assertion: None,
        },
        // Nor does one see, invite, change or sign in people, even with an assertion.
        CommandBody::PasskeyChallenge,
        CommandBody::ListPeople,
        CommandBody::Invite {
            role: Role::Owner,
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::SetPersonRole {
            person_id: PersonId::new("p1"),
            role: Role::Owner,
            person: None,
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::RevokePerson {
            person_id: PersonId::new("p1"),
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::ApproveLogin {
            code: "K7Q-4PD".into(),
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::ClaimUsers {
            person: Box::new(NewPerson {
                name: "agent".into(),
                passkey: PersonPasskey::Existing {
                    person_id: PersonId::new("p1"),
                    key: PasskeyKey {
                        credential_id: "Y3JlZA".into(),
                        public_key: "pQ".into(),
                        aaguid: None,
                        added_at: None,
                    },
                    assertion: stale_assertion(),
                },
            }),
            also: Vec::new(),
        },
        CommandBody::AddPasskey {
            passkey: Box::new(PersonPasskey::Existing {
                person_id: PersonId::new("p1"),
                key: PasskeyKey {
                    credential_id: "Y3JlZA".into(),
                    public_key: "pQ".into(),
                    aaguid: None,
                    added_at: None,
                },
                assertion: stale_assertion(),
            }),
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::RemovePasskey {
            credential_id: "Y3JlZA".into(),
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::DecideLeftover {
            user_id: owner.clone(),
            decision: LeftoverDecision::ItsMe,
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::MergePerson {
            from: PersonId::new("p1"),
            assertion: Box::new(stale_assertion()),
        },
        CommandBody::PairHubHost {
            host_name: "devbox".into(),
        },
        CommandBody::RemoveBot {
            bot_id: herder_protocol::BotId::new("trash-can"),
        },
        // A bot's memory is its owners', and its own sessions' through `remember` only.
        CommandBody::GetBotMemory {
            bot_id: herder_protocol::BotId::new("trash-can"),
        },
        CommandBody::SetBotFact {
            bot_id: herder_protocol::BotId::new("trash-can"),
            fact_id: None,
            text: "Ada leads payments".into(),
        },
        CommandBody::DeleteBotFact {
            bot_id: herder_protocol::BotId::new("trash-can"),
            fact_id: herder_protocol::FactId::new("01J9FACT"),
        },
        CommandBody::ClearBotMemory {
            bot_id: herder_protocol::BotId::new("trash-can"),
        },
        CommandBody::UpdateDaemon {
            when: herder_protocol::UpdateWhen::Now,
        },
    ];
    for command in refused {
        let error = control
            .command(SessionId::new("s1"), owner.clone(), command)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Forbidden);
    }
    let gone = control
        .command(SessionId::new("s1"), UserId::new("gone"), browse())
        .await
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::Forbidden);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);

    let overview = control.overview().await.unwrap();
    assert_eq!(
        overview
            .accounts
            .iter()
            .map(|account| account.account_id.as_str())
            .collect::<Vec<_>>(),
        ["claude-main"]
    );
}

/// The relay a fake fleet link sets up: a fake hub signs in to the real one under the
/// attacker's device key, has the victim's passkey sign the challenge it got, and hands the
/// assertion in on its own connection. However the victim's device signed it, nothing is signed
/// in; the victim's own sign-in works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passkey_sign_in_relayed_for_another_device_is_refused() {
    let daemon = Daemon::start_fresh().await;
    let (passkey, _) =
        crate::auth::authenticator::enroll(&daemon.auth, "tomas", Role::Owner, "fp-mac");
    let (victim, attacker) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    let bind = herder_protocol::bind_passkey_challenge;
    let signed_as: [&dyn Fn(&str) -> String; 3] = [
        // The challenge itself, as every app signed it before.
        &|challenge| challenge.to_owned(),
        // Bound by the victim's device to the fake hub it pinned.
        &|challenge| bind(challenge, "fake-hub", &victim.fingerprint()),
        // Bound to the real hub, but for the victim's device.
        &|challenge| bind(challenge, &daemon.fingerprint, &victim.fingerprint()),
    ];
    for signed in signed_as {
        let mut relay = daemon.client_on(&attacker, None).await;
        let challenge = relay.raw_sign_in_challenge().await;
        let assertion = passkey.assert_raw(&signed(&challenge.challenge), "https://herder.sh");
        relay
            .send(&ClientMessage::SignIn(SignIn::Passkey { assertion }))
            .await;
        let answer = relay.try_recv().await;
        assert!(
            matches!(answer, Some(ServerMessage::Error { .. })),
            "the relayed sign-in was answered {answer:?}"
        );
        assert!(!daemon.auth.is_paired(&attacker.fingerprint()));
    }

    // The victim's device signs in with the challenge bound to its own connection.
    let signed_in = daemon
        .client_on(&victim, None)
        .await
        .sign_in(|challenge, _| SignIn::Passkey {
            assertion: passkey.assert(&challenge),
        })
        .await;
    assert_eq!(signed_in.role, Role::Owner);
    assert!(daemon.auth.is_paired(&victim.fingerprint()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_code_relayed_for_another_device_signs_nobody_in() {
    let daemon = Daemon::start_fresh().await;
    let (passkey, _) =
        crate::auth::authenticator::enroll(&daemon.auth, "tomas", Role::Owner, "fp-mac");
    let mac = DeviceKey::generate().unwrap();
    let mut phone = daemon.client_on(&mac, None).await;
    phone
        .sign_in(|challenge, _| SignIn::Passkey {
            assertion: passkey.assert(&challenge),
        })
        .await;
    let (victim, attacker) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    // A fake hub at "fake-hub" relays the victim's login under the attacker's key. Whatever
    // nonce it reveals and seed it forwards, the victim shows a code made with its own key and
    // the fake hub's certificate.
    let mut relay = daemon.client_on(&attacker, None).await;
    relay.raw_sign_in_challenge().await;
    let nonce = "victim-nonce-0123456789";
    relay
        .send(&ClientMessage::SignIn(SignIn::StartLogin {
            commitment: herder_protocol::login_commitment(nonce),
        }))
        .await;
    let ServerMessage::LoginSeed { seed } = relay.recv().await else {
        panic!("expected a login seed");
    };
    relay
        .send(&ClientMessage::SignIn(SignIn::RevealLogin {
            nonce: nonce.to_owned(),
        }))
        .await;
    assert!(matches!(
        relay.recv().await,
        ServerMessage::LoginRequest { .. }
    ));
    let shown = [
        herder_protocol::login_code(&seed, nonce, "fake-hub", &victim.fingerprint()),
        herder_protocol::login_code(&seed, nonce, &daemon.fingerprint, &victim.fingerprint()),
    ];
    for code in shown {
        let approve = CommandBody::ApproveLogin {
            code,
            assertion: fresh(&mut phone, &passkey).await,
        };
        let answer = phone.answer("approve", approve).await;
        assert!(
            matches!(
                answer,
                ServerMessage::CommandRejected {
                    error: ErrorInfo {
                        code: ErrorCode::NotFound,
                        ..
                    },
                    ..
                }
            ),
            "the relayed code was answered {answer:?}"
        );
    }
    assert!(!daemon.auth.is_paired(&attacker.fingerprint()));

    // A nonce other than the one committed to is refused.
    let mut liar = daemon.client_on(&attacker, None).await;
    liar.raw_sign_in_challenge().await;
    liar.send(&ClientMessage::SignIn(SignIn::StartLogin {
        commitment: herder_protocol::login_commitment(nonce),
    }))
    .await;
    assert!(matches!(liar.recv().await, ServerMessage::LoginSeed { .. }));
    liar.send(&ClientMessage::SignIn(SignIn::RevealLogin {
        nonce: "another-nonce-0123456789".into(),
    }))
    .await;
    assert!(matches!(
        liar.try_recv().await,
        Some(ServerMessage::Error { .. }) | None
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_daemon_gets_its_first_owner_by_an_assertion_and_their_devices_need_no_code() {
    let daemon = Daemon::start_fresh().await;
    // Tomas created his passkey for another machine; his app carries its public key here.
    let elsewhere = Passkeys::new().unwrap();
    let (passkey, registration) = Authenticator::register("tomas", &elsewhere.creation().unwrap());
    let (person_id, key) = elsewhere.register(&registration).unwrap();
    let key = key.wire();

    // `herder service install` printed the code; the app shows the same one.
    let (code, _) = daemon.auth.open_claim().unwrap();
    let mac = DeviceKey::generate().unwrap();
    let owner = daemon
        .client_on(&mac, None)
        .await
        .sign_in(|challenge, registration| {
            assert!(
                registration.is_some(),
                "a claimable daemon offers a registration"
            );
            SignIn::ClaimOwnership {
                devices: Vec::new(),
                code: code.clone(),
                person: NewPerson {
                    name: "Tomas".into(),
                    passkey: PersonPasskey::Existing {
                        person_id: person_id.clone(),
                        key: key.clone(),
                        assertion: passkey.assert(&challenge),
                    },
                },
            }
        })
        .await;
    assert_eq!(owner.role, Role::Owner);
    assert_eq!(owner.person_id.as_ref(), Some(&person_id));
    assert_eq!(owner.user_id.as_str(), person_id.as_str());

    // His iPhone has the same passkey, and no code.
    let iphone = DeviceKey::generate().unwrap();
    let mut phone = daemon.client_on(&iphone, None).await;
    let signed_in = phone
        .sign_in(|challenge, registration| {
            assert!(registration.is_none(), "the claim window closed");
            SignIn::Passkey {
                assertion: passkey.assert(&challenge),
            }
        })
        .await;
    assert_eq!(signed_in.user_id, owner.user_id);
    assert_ne!(signed_in.device_id, owner.device_id);

    // A terminal with no passkey waits for the phone to approve it.
    let terminal_key = DeviceKey::generate().unwrap();
    let mut terminal = daemon.client_on(&terminal_key, None).await;
    terminal
        .send(&ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "herder-tui/0.7.0".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: true,
            passkey: false,
            deflate: false,
        }))
        .await;
    assert!(matches!(
        terminal.recv().await,
        ServerMessage::SignInChallenge { .. }
    ));
    let code = terminal
        .start_login(
            "terminal-nonce-0123456789",
            &daemon.fingerprint,
            &terminal_key.fingerprint(),
        )
        .await;
    let ServerMessage::CommandAccepted {
        result: CommandResult::PasskeyChallenge { challenge, .. },
        ..
    } = phone
        .command("challenge", CommandBody::PasskeyChallenge)
        .await
    else {
        panic!("expected a passkey challenge");
    };
    let approve = CommandBody::ApproveLogin {
        code,
        assertion: Box::new(passkey.assert(&challenge)),
    };
    let ServerMessage::CommandAccepted {
        result: CommandResult::LoginApproved { device_id, client },
        ..
    } = phone.command("approve", approve).await
    else {
        panic!("expected the login approved");
    };
    assert_eq!(client, "herder-tui/0.7.0");
    let ServerMessage::Hello(hello) = terminal.recv().await else {
        panic!("expected a hello");
    };
    assert_eq!(
        (hello.user_id, hello.device_id),
        (owner.user_id.clone(), device_id)
    );

    // Each is known from then on, and listed under him.
    let again = daemon
        .client_on(&iphone, None)
        .await
        .hello(Vec::new())
        .await;
    assert_eq!(again.device_id, signed_in.device_id);
    let ServerMessage::CommandAccepted {
        result: CommandResult::People { people },
        ..
    } = phone.command("people", CommandBody::ListPeople).await
    else {
        panic!("expected the people");
    };
    assert_eq!(people.len(), 1);
    assert_eq!(people[0].devices.len(), 3);

    // Owner-only people commands need a fresh assertion of the caller's.
    let invite = CommandBody::Invite {
        role: Role::Member,
        assertion: Box::new(stale_assertion()),
    };
    let ServerMessage::CommandRejected { error, .. } = phone.command("invite", invite).await else {
        panic!("expected the invite refused");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
}

/// Moves `owner` to the person `0192f3a4-…`, holding no passkey here, with `also`.
fn claim(daemon: &Daemon, owner: &UserId, also: &[UserId]) {
    daemon
        .auth
        .claim_as(
            owner,
            &herder_protocol::PersonId::new("0192f3a4-5b6c-7d8e-9f00-112233445566"),
            "Tomas".into(),
            Vec::new(),
            also,
            &[],
        )
        .unwrap();
}

#[tokio::test]
async fn after_a_claim_the_owners_history_reads_as_the_person() {
    let daemon = Daemon::start_unclaimed().await;
    let owner = daemon.client().await.hello(Vec::new()).await.user_id;
    let bob = DeviceKey::generate().unwrap();
    daemon
        .auth
        .legacy_user("bob", Role::Member, &bob.fingerprint());
    let bob = daemon
        .client_on(&bob, None)
        .await
        .hello(Vec::new())
        .await
        .user_id;
    // Sessions by both, journaled under their per-daemon ids.
    let session = daemon.create_session("s1");
    let by = |user: &UserId| {
        daemon
            .store
            .lock()
            .unwrap()
            .append(NewEvent {
                session_id: session.clone(),
                at: jiff::Timestamp::now(),
                by: Some(user.clone()),
                body: added("i1", "hi"),
            })
            .unwrap()
    };
    by(&owner);
    by(&bob);

    let person = UserId::new("0192f3a4-5b6c-7d8e-9f00-112233445566");
    claim(&daemon, &owner, &[]);
    let mut client = daemon.client().await;
    assert_eq!(client.hello(Vec::new()).await.user_id, person);
    client.subscribe(&session, 0).await;
    client.read_until(|view| view.last_seq() == 3).await;
    let authors: Vec<_> = client.view.events.iter().map(|e| e.by.clone()).collect();
    assert_eq!(authors, [None, Some(person.clone()), Some(bob)]);

    // Live events under the old id too.
    let event = by(&owner);
    daemon.fanout.event(&event);
    client.read_until(|view| view.last_seq() == 4).await;
    assert_eq!(client.view.events[3].by, Some(person));
}

#[tokio::test]
async fn after_a_claim_agents_act_for_the_person_by_any_of_their_old_ids() {
    let daemon = Daemon::start_unclaimed().await;
    let mut client = daemon.client().await;
    let owner = client.hello(Vec::new()).await.user_id;
    // The person's id on the machine a forked session came from.
    let elsewhere = UserId::new("01JA0HOSTUSER");
    claim(&daemon, &owner, std::slice::from_ref(&elsewhere));

    // A bot person linked to the old id is still linked, as the person.
    let bot = herder_protocol::Bot {
        bot_id: herder_protocol::BotId::new("tg"),
        kind: herder_protocol::BotKind::Telegram,
        name: "trash-can".into(),
        token: "TELEGRAM_TOKEN".parse().unwrap(),
        app_token: None,
        allow: vec![herder_protocol::BotUser {
            external_user_id: "1".into(),
            display_name: "Ada".into(),
            dm: true,
            channels: true,
            approve: false,
            notify: false,
            owner: false,
            user_id: Some(owner.clone()),
        }],
        defaults: herder_protocol::BotDefaults::default(),
        channel_bindings: Vec::new(),
        instructions: None,
    };
    assert!(matches!(
        client
            .command("c1", CommandBody::PutBot { bot: Box::new(bot) })
            .await,
        ServerMessage::CommandAccepted { .. }
    ));
    let via_ada = UserId::new("via trash-can, Ada");
    for by in [owner, elsewhere, via_ada] {
        let settings = daemon
            .control
            .command(SessionId::new("s1"), by.clone(), CommandBody::GetSettings)
            .await;
        assert!(
            matches!(settings, Ok(CommandResult::Settings { .. })),
            "{by}: {settings:?}"
        );
    }
}

/// Appends an event `by` sent to `session` on `daemon`'s journal, as a host's would be, or
/// as the hub holds it once replicated.
fn journal(daemon: &Daemon, session: &SessionId, by: &UserId) -> Event {
    daemon
        .store
        .lock()
        .unwrap()
        .append(NewEvent {
            session_id: session.clone(),
            at: jiff::Timestamp::now(),
            by: Some(by.clone()),
            body: added("i1", "hi"),
        })
        .unwrap()
}

/// The authors of `session`'s events on `daemon`, as a newly connected client reads them.
async fn authors(daemon: &Daemon, session: &SessionId) -> Vec<Option<UserId>> {
    let mut client = daemon.client().await;
    client.hello(Vec::new()).await;
    client.subscribe(session, 0).await;
    let head = daemon
        .store
        .lock()
        .unwrap()
        .read_since(session, 0, 100)
        .unwrap()
        .len();
    client.read_until(|view| view.events.len() == head).await;
    client.view.events.into_iter().map(|e| e.by).collect()
}

async fn claimed(
    client: &mut Client,
    id: &str,
    person: NewPerson,
    also: Vec<UserId>,
) -> CommandResult {
    let body = CommandBody::ClaimUsers {
        person: Box::new(person),
        also,
    };
    match client.command(id, body).await {
        ServerMessage::CommandAccepted { result, .. } => result,
        other => panic!("the claim was refused: {other:?}"),
    }
}

async fn challenge(client: &mut Client, id: &str) -> (PasskeyChallenge, Option<PasskeyCreation>) {
    let ServerMessage::CommandAccepted {
        result:
            CommandResult::PasskeyChallenge {
                challenge,
                registration,
            },
        ..
    } = client.command(id, CommandBody::PasskeyChallenge).await
    else {
        panic!("expected a passkey challenge");
    };
    (challenge, registration)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_claim_makes_the_person_owner_of_a_host_and_its_hub_and_their_sessions_theirs() {
    // Today's fleet: a host and a hub, each with its own owner user for this device, and on
    // the hub a machine paired as a user, which replicates.
    let host = Daemon::start_unclaimed().await;
    let hub = Daemon::start_unclaimed().await;
    let mut on_host = host.client().await;
    let host_user = on_host.hello(Vec::new()).await.user_id;
    let mut on_hub = hub.client().await;
    let hub_user = on_hub.hello(Vec::new()).await.user_id;
    let machine = DeviceKey::generate().unwrap();
    hub.auth
        .legacy_user("trash-can-01", Role::Member, &machine.fingerprint());
    let machine = hub.client_on(&machine, None).await.hello(Vec::new()).await;
    hub.replicated.lock().unwrap().push(machine.device_id);
    // And on the host, a user from before with a CLI device.
    let cli = DeviceKey::generate().unwrap();
    host.auth
        .legacy_user("tomas", Role::Member, &cli.fingerprint());
    let leftover = host
        .client_on(&cli, None)
        .await
        .hello(Vec::new())
        .await
        .user_id;

    // A session on the host by the owner, which the hub holds as replicated, and one on the
    // hub's own owner.
    let session = host.create_session("s1");
    journal(&host, &session, &host_user);
    let copy = hub.create_session("s1");
    journal(&hub, &copy, &host_user);
    journal(&hub, &copy, &hub_user);

    // The app creates the passkey on the host and claims it.
    let (_, creation) = challenge(&mut on_host, "c1").await;
    let creation = creation.expect("an owner without a passkey can create one");
    let (passkey, registration) = Authenticator::register("tomas", &creation);
    let person = NewPerson {
        name: "Tomas".into(),
        passkey: PersonPasskey::Register { registration },
    };
    let CommandResult::Claimed {
        person_id,
        hosts,
        leftovers,
    } = claimed(&mut on_host, "c2", person, Vec::new()).await
    else {
        panic!("expected the claim");
    };
    assert!(hosts.is_empty());
    let left: Vec<_> = leftovers.iter().map(|user| &user.user_id).collect();
    assert_eq!(left, [&leftover], "the CLI's user needs a decision");
    // It's me, with a fresh assertion.
    let (fresh, _) = challenge(&mut on_host, "d1").await;
    let decide = CommandBody::DecideLeftover {
        user_id: leftover.clone(),
        decision: LeftoverDecision::ItsMe,
        assertion: Box::new(passkey.assert(&fresh)),
    };
    assert!(matches!(
        on_host.command("d2", decide).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert!(host.auth.leftovers().is_empty());
    assert_eq!(host.auth.resolve(&leftover).as_str(), person_id.as_str());
    let ServerMessage::CommandAccepted {
        result: CommandResult::People { people },
        ..
    } = on_host.command("c3", CommandBody::ListPeople).await
    else {
        panic!("expected the people");
    };

    // The same passkey claims the hub, which learns the person's id on the host too.
    let (challenge, _) = challenge(&mut on_hub, "c4").await;
    let person = NewPerson {
        name: "Tomas".into(),
        passkey: PersonPasskey::Existing {
            person_id: person_id.clone(),
            key: people[0].passkeys[0].clone(),
            assertion: passkey.assert(&challenge),
        },
    };
    let CommandResult::Claimed {
        person_id: on_the_hub,
        hosts,
        leftovers,
    } = claimed(&mut on_hub, "c5", person, vec![host_user.clone()]).await
    else {
        panic!("expected the claim");
    };
    assert_eq!(on_the_hub, person_id);
    assert_eq!(hosts, ["trash-can-01"], "the machine is a host now");
    assert!(leftovers.is_empty());

    // The person owns both, and their devices sign in with no code.
    let me = UserId::new(person_id.as_str());
    for daemon in [&host, &hub] {
        assert_eq!(daemon.auth.role(&me), Some(Role::Owner));
        let phone = DeviceKey::generate().unwrap();
        let signed_in = daemon
            .client_on(&phone, None)
            .await
            .sign_in(|challenge, _| SignIn::Passkey {
                assertion: passkey.assert(&challenge),
            })
            .await;
        assert_eq!(signed_in.user_id, me);
    }
    // Old sessions show the person as author, on the host and as the hub holds them.
    assert_eq!(authors(&host, &session).await, [None, Some(me.clone())]);
    assert_eq!(
        authors(&hub, &copy).await,
        [None, Some(me.clone()), Some(me)]
    );
}

/// An assertion by `passkey` over a challenge `client` just asked for.
async fn fresh(client: &mut Client, passkey: &Authenticator) -> Box<PasskeyAssertion> {
    let ServerMessage::CommandAccepted {
        result: CommandResult::PasskeyChallenge { challenge, .. },
        ..
    } = client
        .answer(
            &ulid::Ulid::generate().to_string(),
            CommandBody::PasskeyChallenge,
        )
        .await
    else {
        panic!("expected a passkey challenge");
    };
    Box::new(passkey.assert(&challenge))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invited_member_connects_a_role_change_applies_and_a_revoke_disconnects() {
    let daemon = Daemon::start_fresh().await;
    let (code, _) = daemon.auth.open_claim().unwrap();
    let mut tomas_passkey = None;
    let mut owner = daemon
        .client_on(&DeviceKey::generate().unwrap(), None)
        .await;
    owner
        .sign_in(|_, registration| {
            let (passkey, registration) =
                Authenticator::register("tomas", &registration.expect("a claim registers"));
            tomas_passkey = Some(passkey);
            SignIn::ClaimOwnership {
                devices: Vec::new(),
                code: code.clone(),
                person: NewPerson {
                    name: "Tomas".into(),
                    passkey: PersonPasskey::Register { registration },
                },
            }
        })
        .await;
    let tomas = tomas_passkey.unwrap();

    // Tomas invites Sam as a member; Sam registers his own passkey through the invite.
    let invite = CommandBody::Invite {
        role: Role::Member,
        assertion: fresh(&mut owner, &tomas).await,
    };
    let ServerMessage::CommandAccepted {
        result: CommandResult::Invite { invite, role, .. },
        ..
    } = owner.command("invite", invite).await
    else {
        panic!("expected an invite");
    };
    assert_eq!(role, Role::Member);
    let laptop = DeviceKey::generate().unwrap();
    let mut sam = daemon.client_on(&laptop, None).await;
    let joined = sam
        .sign_in(|_, registration| {
            let (_, registration) =
                Authenticator::register("sam", &registration.expect("an invite registers"));
            SignIn::AcceptInvite {
                invite: invite.clone(),
                person: NewPerson {
                    name: "Sam".into(),
                    passkey: PersonPasskey::Register { registration },
                },
            }
        })
        .await;
    assert_eq!(joined.role, Role::Member);
    let sam_id = joined.person_id.clone().expect("Sam is a person");
    // Its invite used, the daemon takes no more new passkeys.
    let mut late = daemon
        .client_on(&DeviceKey::generate().unwrap(), None)
        .await;
    late.send(&ClientMessage::Hello(ClientHello {
        protocol_version: PROTOCOL_VERSION,
        client: "test".into(),
        resume: Vec::new(),
        pairing_code: None,
        sign_in: true,
        passkey: false,
        deflate: false,
    }))
    .await;
    assert!(
        matches!(
            late.recv().await,
            ServerMessage::SignInChallenge {
                registration: None,
                ..
            }
        ),
        "an invite works once"
    );

    // Making Sam an owner closes his connection; he comes back as an owner.
    let promote = CommandBody::SetPersonRole {
        person_id: sam_id.clone(),
        role: Role::Owner,
        person: None,
        assertion: fresh(&mut owner, &tomas).await,
    };
    assert!(matches!(
        owner.command("promote", promote).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert!(sam.try_recv().await.is_none(), "the role change closed it");
    let mut sam = daemon.client_on(&laptop, None).await;
    let back = sam.hello(Vec::new()).await;
    assert_eq!(
        (back.role, back.device_id),
        (Role::Owner, joined.device_id.clone())
    );

    // Removing Sam disconnects him at once, and his device is refused from then on.
    let remove = CommandBody::RevokePerson {
        person_id: sam_id,
        assertion: fresh(&mut owner, &tomas).await,
    };
    assert!(matches!(
        owner.command("remove", remove).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert!(sam.try_recv().await.is_none(), "the revoke closed it");
    let again = daemon.client_on(&laptop, None).await;
    assert_eq!(refused(again).await.code, ErrorCode::Forbidden);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_adds_a_passkey_and_removes_their_old_one() {
    let daemon = Daemon::start().await;
    let laptop = daemon.member("sam");
    let old = Authenticator::of(&daemon.auth, "sam").unwrap();
    let mut sam = daemon.client_on(&laptop, None).await;
    let sam_id = sam.hello(Vec::new()).await.person_id.unwrap();

    // The challenge comes with what to create another passkey of Sam's from.
    let (challenge, creation) = challenge(&mut sam, "c1").await;
    let creation = creation.expect("a person can create another passkey");
    assert_eq!(creation.person_id, sam_id);
    let (new, registration) = Authenticator::register("carol", &creation);
    assert_eq!(new.user_handle, old.user_handle);
    let add = CommandBody::AddPasskey {
        passkey: Box::new(PersonPasskey::Register { registration }),
        assertion: Box::new(old.assert(&challenge)),
    };
    assert!(matches!(
        sam.answer("add", add).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    let ServerMessage::CommandAccepted {
        result: CommandResult::People { people },
        ..
    } = sam.answer("list", CommandBody::ListPeople).await
    else {
        panic!("expected the people");
    };
    let keys = &people
        .iter()
        .find(|p| p.person_id == sam_id)
        .unwrap()
        .passkeys;
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].aaguid.as_deref(), Some(authenticator::AAGUID));

    // With the new one, Sam removes the old.
    let remove = CommandBody::RemovePasskey {
        credential_id: keys[0].credential_id.clone(),
        assertion: fresh(&mut sam, &new).await,
    };
    assert!(matches!(
        sam.answer("remove", remove).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    // Not the last one, though.
    let remove = CommandBody::RemovePasskey {
        credential_id: keys[1].credential_id.clone(),
        assertion: fresh(&mut sam, &new).await,
    };
    let ServerMessage::CommandRejected { error, .. } = sam.answer("last", remove).await else {
        panic!("the last passkey was removed");
    };
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(
        daemon
            .auth
            .verify_assertion(
                &sam_id,
                &old.fresh(&daemon.auth, "fp-sam"),
                crate::auth::authenticator::on("fp-sam")
            )
            .is_err()
    );
}

/// Signs a new device in to `daemon` through an invite to `role` that `owner`, holding
/// `passkey`, mints, as the new person `name` with the recorded passkey `name`.
async fn invited(
    daemon: &Daemon,
    owner: &mut Client,
    passkey: &Authenticator,
    role: Role,
    name: &str,
) -> (Client, ServerHello, DeviceKey) {
    let invite = CommandBody::Invite {
        role,
        assertion: fresh(owner, passkey).await,
    };
    let ServerMessage::CommandAccepted {
        result: CommandResult::Invite { invite, .. },
        ..
    } = owner.command(&format!("invite-{name}"), invite).await
    else {
        panic!("expected an invite");
    };
    let device = DeviceKey::generate().unwrap();
    let mut client = daemon.client_on(&device, None).await;
    let hello = client
        .sign_in(|_, registration| {
            let (_, registration) =
                Authenticator::register(name, &registration.expect("an invite registers"));
            SignIn::AcceptInvite {
                invite: invite.clone(),
                person: NewPerson {
                    name: name.to_owned(),
                    passkey: PersonPasskey::Register { registration },
                },
            }
        })
        .await;
    (client, hello, device)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn its_me_folds_a_duplicate_person_in_with_its_passkey() {
    let daemon = Daemon::start_fresh().await;
    let (mut mac, tomas, passkey) = owned_by_tomas(&daemon).await;
    // The iPhone registered a passkey of its own, and became a second owner; Sam is a member.
    let (mut phone, duplicate, iphone) =
        invited(&daemon, &mut mac, &passkey, Role::Owner, "carol").await;
    let (mut sam, _, _) = invited(&daemon, &mut mac, &passkey, Role::Member, "sam").await;
    let from = duplicate.person_id.clone().unwrap();
    let duplicate_key = Authenticator::of(&daemon.auth, "carol").unwrap();
    let merge = |assertion| CommandBody::MergePerson {
        from: from.clone(),
        assertion,
    };
    let rejected = |message| match message {
        ServerMessage::CommandRejected { error, .. } => error.code,
        other => panic!("expected a refusal, got {other:?}"),
    };

    // A member merges nobody; an owner needs the duplicate's passkey, not their own.
    let by_sam = merge(fresh(&mut sam, &duplicate_key).await);
    assert_eq!(
        rejected(sam.command("m1", by_sam).await),
        ErrorCode::Forbidden
    );
    let own = merge(fresh(&mut mac, &passkey).await);
    assert_eq!(rejected(mac.command("m2", own).await), ErrorCode::Forbidden);

    let folded = merge(fresh(&mut mac, &duplicate_key).await);
    assert!(matches!(
        mac.command("m3", folded).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    assert!(phone.try_recv().await.is_none(), "the merge closed it");
    let ServerMessage::CommandAccepted {
        result: CommandResult::People { people },
        ..
    } = mac.command("m4", CommandBody::ListPeople).await
    else {
        panic!("expected the people");
    };
    let names: Vec<_> = people.iter().map(|person| person.name.as_str()).collect();
    assert_eq!(names, ["Tomas", "sam"]);
    assert_eq!(people[0].devices.len(), 2);
    // The iPhone comes back as Tomas, the owner.
    let back = daemon
        .client_on(&iphone, None)
        .await
        .hello(Vec::new())
        .await;
    assert_eq!(
        (back.person_id, back.role),
        (tomas.person_id.clone(), Role::Owner)
    );
}

/// A fresh daemon claimed by Tomas from his Mac: its connection, and his passkey.
async fn owned_by_tomas(daemon: &Daemon) -> (Client, ServerHello, Authenticator) {
    owned_from(daemon, &DeviceKey::generate().unwrap()).await
}

/// A fresh daemon claimed by Tomas from `mac`: its connection, and his passkey.
async fn owned_from(daemon: &Daemon, mac: &DeviceKey) -> (Client, ServerHello, Authenticator) {
    let (code, _) = daemon.auth.open_claim().unwrap();
    let mut client = daemon.client_on(mac, None).await;
    let mut passkey = None;
    let hello = client
        .sign_in(|_, registration| {
            let (made, registration) = Authenticator::register("tomas", &registration.unwrap());
            passkey = Some(made);
            SignIn::ClaimOwnership {
                devices: Vec::new(),
                code,
                person: NewPerson {
                    name: "Tomas".into(),
                    passkey: PersonPasskey::Register { registration },
                },
            }
        })
        .await;
    (client, hello, passkey.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_opens_a_terminal_and_changes_secrets_only_with_a_fresh_assertion() {
    let daemon = Daemon::start_fresh().await;
    let session = daemon.create_session("s1");
    let (mut mac, tomas, passkey) = owned_by_tomas(&daemon).await;
    let open = |assertion| CommandBody::OpenTerminal {
        session_id: session.clone(),
        cols: 80,
        rows: 24,
        assertion,
    };
    // The Mac signs assertions: without one it is told to send one.
    let refusals = [
        ("bare", None, ErrorCode::AssertionRequired),
        (
            "stale",
            Some(Box::new(stale_assertion())),
            ErrorCode::Forbidden,
        ),
    ];
    for (id, assertion, code) in refusals {
        let ServerMessage::CommandRejected { error, .. } = mac.answer(id, open(assertion)).await
        else {
            panic!("expected the terminal refused");
        };
        assert_eq!(error.code, code, "{}", error.message);
    }
    let assertion = Some(fresh(&mut mac, &passkey).await);
    let opened = mac.answer("fresh", open(assertion.clone())).await;
    let ServerMessage::CommandAccepted {
        result: CommandResult::TerminalOpened { .. },
        ..
    } = opened
    else {
        panic!("expected the terminal opened, got {opened:?}");
    };
    // An assertion works once.
    let ServerMessage::CommandRejected { error, .. } = mac.answer("again", open(assertion)).await
    else {
        panic!("expected a replayed assertion refused");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);

    // Every change to secrets is the same; this daemon is no hub, so a fresh one gets as far
    // as that.
    let create = |assertion| CommandBody::CreateSecretSet {
        set: "prod".into(),
        assertion,
    };
    let ServerMessage::CommandRejected { error, .. } = mac.answer("set", create(None)).await else {
        panic!("expected the secret change refused");
    };
    assert_eq!(error.code, ErrorCode::AssertionRequired);
    let assertion = Some(fresh(&mut mac, &passkey).await);
    let ServerMessage::CommandRejected { error, .. } = mac.answer("set2", create(assertion)).await
    else {
        panic!("expected the secret change to reach the hub check");
    };
    assert_eq!(error.code, ErrorCode::Unsupported, "{}", error.message);

    // An agent acting for a person has no passkey, so it never gets that far.
    let refused = daemon
        .control
        .command(session, tomas.user_id, create(None))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(refused.message.contains("Face ID"), "{}", refused.message);
}

/// Reads `client`'s messages until the one `pick` takes.
async fn until<T>(client: &mut Client, pick: impl Fn(ServerMessage) -> Option<T>) -> T {
    loop {
        if let Some(found) = pick(client.recv().await) {
            return found;
        }
    }
}

/// The answer to `command_id`, skipping everything else.
async fn answer_to(client: &mut Client, command_id: &str) -> ServerMessage {
    let id = CommandId::new(command_id);
    until(client, |message| match &message {
        ServerMessage::CommandAccepted { command_id, .. }
        | ServerMessage::CommandRejected { command_id, .. }
            if *command_id == id =>
        {
            Some(message)
        }
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reattaches_its_own_terminal_without_an_assertion_but_no_other_device_does() {
    let daemon = Daemon::start_fresh().await;
    let session = daemon.create_session("s1");
    let mac_key = DeviceKey::generate().unwrap();
    let (mut mac, _, passkey) = owned_from(&daemon, &mac_key).await;
    let open = CommandBody::OpenTerminal {
        session_id: session,
        cols: 80,
        rows: 24,
        assertion: Some(fresh(&mut mac, &passkey).await),
    };
    let ServerMessage::CommandAccepted {
        result: CommandResult::TerminalOpened { terminal_id },
        ..
    } = mac.answer("open", open).await
    else {
        panic!("expected the terminal opened");
    };
    let attach = |assertion| CommandBody::AttachTerminal {
        terminal_id: terminal_id.clone(),
        assertion,
    };

    // The Mac reconnects, and re-attaches with no Face ID.
    drop(mac);
    let mut again = daemon.client_on(&mac_key, None).await;
    again.hello(Vec::new()).await;
    let reattached = again.answer("reattach", attach(None)).await;
    assert!(
        matches!(reattached, ServerMessage::CommandAccepted { .. }),
        "{reattached:?}"
    );

    // His iPhone never had it: it needs one.
    let mut phone = daemon
        .client_on(&DeviceKey::generate().unwrap(), None)
        .await;
    phone
        .sign_in(|challenge, _| SignIn::Passkey {
            assertion: passkey.assert(&challenge),
        })
        .await;
    let ServerMessage::CommandRejected { error, .. } = phone.answer("bare", attach(None)).await
    else {
        panic!("expected the phone's attach refused");
    };
    assert_eq!(error.code, ErrorCode::AssertionRequired);
    let signed = attach(Some(fresh(&mut phone, &passkey).await));
    let attached = phone.answer("signed", signed).await;
    assert!(
        matches!(attached, ServerMessage::CommandAccepted { .. }),
        "{attached:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_without_a_passkey_asks_the_phone_and_waits_for_it() {
    let daemon = Daemon::start_fresh().await;
    let session = daemon.create_session("s1");
    let (mut mac, _, passkey) = owned_by_tomas(&daemon).await;

    // A terminal signs in with `herder login`, approved from the Mac.
    let tui_key = DeviceKey::generate().unwrap();
    let mut tui = daemon.client_on(&tui_key, None).await;
    tui.send(&ClientMessage::Hello(ClientHello {
        protocol_version: PROTOCOL_VERSION,
        client: "herder-tui/0.17.0".into(),
        resume: Vec::new(),
        pairing_code: None,
        sign_in: true,
        passkey: false,
        deflate: false,
    }))
    .await;
    assert!(matches!(
        tui.recv().await,
        ServerMessage::SignInChallenge { .. }
    ));
    let code = tui
        .start_login(
            "tui-nonce-0123456789",
            &daemon.fingerprint,
            &tui_key.fingerprint(),
        )
        .await;
    let approve = CommandBody::ApproveLogin {
        code,
        assertion: fresh(&mut mac, &passkey).await,
    };
    assert!(matches!(
        mac.answer("login", approve).await,
        ServerMessage::CommandAccepted { .. }
    ));
    let ServerMessage::Hello(hello) = tui.recv().await else {
        panic!("expected a hello");
    };
    tui.lists(&hello).await;

    // It opens a terminal: the Mac is asked, approves with Face ID, and the terminal opens.
    tui.send(&ClientMessage::Command(Command {
        id: CommandId::new("open"),
        body: CommandBody::OpenTerminal {
            session_id: session,
            cols: 80,
            rows: 24,
            assertion: None,
        },
        trace: None,
    }))
    .await;
    let request = until(&mut mac, |message| match message {
        ServerMessage::ApprovalRequest(request) => Some(request),
        _ => None,
    })
    .await;
    assert_eq!(
        (request.action.as_str(), request.client.as_str()),
        ("Open a terminal", "herder-tui/0.17.0")
    );
    let approve = CommandBody::ApproveAction {
        request_id: request.request_id.clone(),
        assertion: fresh(&mut mac, &passkey).await,
    };
    assert!(matches!(
        mac.answer("approve", approve).await,
        ServerMessage::CommandAccepted { .. }
    ));
    let opened = answer_to(&mut tui, "open").await;
    assert!(
        matches!(
            opened,
            ServerMessage::CommandAccepted {
                result: CommandResult::TerminalOpened { .. },
                ..
            }
        ),
        "{opened:?}"
    );
    // An approval works once.
    let again = CommandBody::RefuseAction {
        request_id: request.request_id,
    };
    let ServerMessage::CommandRejected { error, .. } = mac.answer("again", again).await else {
        panic!("expected the closed request refused");
    };
    assert_eq!(error.code, ErrorCode::NotFound);

    // Refused on the Mac, the secret change is refused on the terminal.
    tui.send(&ClientMessage::Command(Command {
        id: CommandId::new("set"),
        body: CommandBody::CreateSecretSet {
            set: "prod".into(),
            assertion: None,
        },
        trace: None,
    }))
    .await;
    let request = until(&mut mac, |message| match message {
        ServerMessage::ApprovalRequest(request) => Some(request),
        _ => None,
    })
    .await;
    assert_eq!(request.action, "Create the secret set prod");
    let refuse = CommandBody::RefuseAction {
        request_id: request.request_id,
    };
    assert!(matches!(
        mac.answer("refuse", refuse).await,
        ServerMessage::CommandAccepted { .. }
    ));
    let ServerMessage::CommandRejected { error, .. } = answer_to(&mut tui, "set").await else {
        panic!("expected the refused change rejected");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert!(error.message.contains("refused"), "{}", error.message);

    // With no app of his connected, nobody can approve: refused at once.
    drop(mac);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tui.send(&ClientMessage::Command(Command {
        id: CommandId::new("alone"),
        body: CommandBody::OpenTerminal {
            session_id: SessionId::new("s1"),
            cols: 80,
            rows: 24,
            assertion: None,
        },
        trace: None,
    }))
    .await;
    let ServerMessage::CommandRejected { error, .. } = answer_to(&mut tui, "alone").await else {
        panic!("expected the lone terminal refused");
    };
    assert!(error.message.contains("herder app"), "{}", error.message);
}

/// The events of a long session as an agent writes them: prose, tool calls and the files they
/// read, here this daemon's own sources and docs.
fn realistic_catch_up(daemon: &Daemon, session: &SessionId) {
    let sources = [
        include_str!("conn.rs"),
        include_str!("mod.rs"),
        include_str!("../fanout.rs"),
        include_str!("../../../../docs/hub-relay.md"),
    ];
    let mut turn = 0;
    for source in sources {
        let lines: Vec<&str> = source.lines().collect();
        for (part, chunk) in lines.chunks(60).enumerate() {
            turn += 1;
            let item = |id: String, body: ItemBody| Item {
                agent_message: None,
                follow_up: None,
                parent_call_id: None,
                id: ItemId::new(id),
                turn_id: TurnId::new(format!("t{turn}")),
                body,
            };
            let prose = format!("Reading part {part} of the file to see how it handles this.");
            let call = format!("call-{turn}");
            let items = [
                (
                    format!("message-{turn}"),
                    ItemBody::AssistantMessage { text: prose },
                ),
                (
                    call.clone(),
                    ItemBody::ToolCall {
                        name: "Read".into(),
                        input: serde_json::json!({
                            "file_path": "/repo/src/file.rs",
                            "offset": part * 60,
                        }),
                    },
                ),
                (
                    format!("result-{turn}"),
                    ItemBody::ToolResult {
                        call_id: ItemId::new(call),
                        output: chunk.join("\n"),
                        is_error: false,
                    },
                ),
            ];
            for (id, body) in items {
                daemon.append(
                    session,
                    EventBody::ItemAdded {
                        item: item(id, body),
                    },
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_catch_up_takes_a_fraction_of_the_bytes_compressed() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    realistic_catch_up(&daemon, &session);
    let head = daemon.store.lock().unwrap().sessions().unwrap()[0].last_seq;
    let mut measured = Vec::new();
    for deflate in [false, true] {
        let mut client = daemon.client().await;
        client.deflate = deflate;
        let hello = client.hello(vec![cursor(&session, 0)]).await;
        assert!(hello.deflate);
        let before = client.received;
        client.read_until(|view| view.last_seq() == head).await;
        measured.push((client.received - before, client.compressed));
    }
    let [(plain, plain_compressed), (deflated, compressed)] = measured[..] else {
        unreachable!()
    };
    // A client that did not say `deflate`, as one from before it, gets only text frames.
    assert_eq!(plain_compressed, 0);
    assert!(compressed > 0);
    eprintln!(
        "a catch-up of {head} events: {plain} bytes as text, {deflated} compressed ({:.1}x)",
        plain as f64 / deflated as f64
    );
    assert!(
        deflated * 4 < plain,
        "compressed {deflated} bytes against {plain}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compressed_command_is_read_only_after_both_said_deflate() {
    let daemon = Daemon::start().await;
    let session = daemon.create_session("s1");
    let prompt = |id: &str| {
        let message = ClientMessage::Command(Command {
            id: CommandId::new(id),
            body: CommandBody::SendPrompt {
                session_id: session.clone(),
                text: "Please look at this. ".repeat(100),
                images: Vec::new(),
                files: Vec::new(),
            },
            trace: None,
        });
        let text = serde_json::to_string(&message).unwrap();
        Message::binary(herder_protocol::deflate::deflate([text.as_str()]))
    };

    let mut client = daemon.client().await;
    client.deflate = true;
    client.hello(Vec::new()).await;
    client.ws.send(prompt("c1")).await.unwrap();
    let answer = client.recv().await;
    assert!(
        matches!(&answer, ServerMessage::CommandAccepted { command_id, .. } if command_id.as_str() == "c1"),
        "{answer:?}"
    );

    // A client that did not say `deflate` is not read compressed.
    let mut old = daemon.client().await;
    old.hello(Vec::new()).await;
    old.ws.send(prompt("c2")).await.unwrap();
    let ServerMessage::Error { error, .. } = old.recv().await else {
        panic!("a compressed frame from a client that did not say deflate was read");
    };
    assert_eq!(error.code, ErrorCode::BadRequest);
    assert_eq!(daemon.commands.load(Ordering::SeqCst), 1);
}

/// A browser that `client`'s person approves, signed in.
async fn browser_approved_by(
    daemon: &Daemon,
    client: &mut Client,
    passkey: &Authenticator,
) -> herder_protocol::BrowserSession {
    let now = jiff::Timestamp::now();
    let started = daemon
        .browsers
        .start("hub.example.test", "Safari on macOS", now)
        .unwrap();
    let ServerMessage::CommandAccepted {
        result:
            CommandResult::BrowserLoginRequest {
                hostname,
                client: browser,
                expires_at,
            },
        ..
    } = client
        .answer(
            &ulid::Ulid::generate().to_string(),
            CommandBody::InspectBrowserLogin {
                code: started.code.clone(),
            },
        )
        .await
    else {
        panic!("expected the browser's request");
    };
    assert_eq!(
        (hostname.as_str(), browser.as_str(), expires_at),
        ("hub.example.test", "Safari on macOS", started.expires_at)
    );
    let approve = CommandBody::ApproveBrowserLogin {
        code: started.code,
        hostname,
        expires_at,
        assertion: fresh(client, passkey).await,
    };
    assert!(matches!(
        client
            .answer(&ulid::Ulid::generate().to_string(), approve)
            .await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    let Ok(Claim::Signed { session, .. }) = daemon.browsers.claim(&started.claim, now) else {
        panic!("expected the browser signed in");
    };
    session
}

async fn browser_sessions(client: &mut Client) -> Vec<herder_protocol::BrowserSession> {
    let ServerMessage::CommandAccepted {
        result: CommandResult::BrowserSessions { sessions },
        ..
    } = client
        .answer(
            &ulid::Ulid::generate().to_string(),
            CommandBody::ListBrowserSessions,
        )
        .await
    else {
        panic!("expected the browser sessions");
    };
    sessions
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_approve_browsers_and_see_and_revoke_their_sessions() {
    let daemon = Daemon::start().await;
    let tomas = Authenticator::of(&daemon.auth, "tomas").unwrap();
    let mut owner = daemon.client().await;
    let tomas_id = owner.hello(Vec::new()).await.person_id.unwrap();
    let laptop = daemon.member("sam");
    let sam_passkey = Authenticator::of(&daemon.auth, "sam").unwrap();
    let mut sam = daemon.client_on(&laptop, None).await;
    let sam_id = sam.hello(Vec::new()).await.person_id.unwrap();

    // Approval needs the passkey of the one approving, and what they confirmed.
    let started = daemon
        .browsers
        .start(
            "hub.example.test",
            "Firefox on Linux",
            jiff::Timestamp::now(),
        )
        .unwrap();
    let theirs = CommandBody::ApproveBrowserLogin {
        code: started.code.clone(),
        hostname: "hub.example.test".into(),
        expires_at: started.expires_at,
        assertion: fresh(&mut sam, &tomas).await,
    };
    let ServerMessage::CommandRejected { error, .. } = sam.answer("theirs", theirs).await else {
        panic!("another's passkey approved");
    };
    assert_eq!(error.code, ErrorCode::Forbidden);
    let elsewhere = CommandBody::ApproveBrowserLogin {
        code: started.code,
        hostname: "evil.example.test".into(),
        expires_at: started.expires_at,
        assertion: fresh(&mut sam, &sam_passkey).await,
    };
    let ServerMessage::CommandRejected { error, .. } = sam.answer("elsewhere", elsewhere).await
    else {
        panic!("another hostname approved");
    };
    assert_eq!(error.code, ErrorCode::Conflict);

    let owners = browser_approved_by(&daemon, &mut owner, &tomas).await;
    let sams = browser_approved_by(&daemon, &mut sam, &sam_passkey).await;
    assert_eq!((&owners.person_id, &sams.person_id), (&tomas_id, &sam_id));

    // A member sees and revokes only their own; an owner sees every one.
    assert_eq!(browser_sessions(&mut sam).await, vec![sams.clone()]);
    assert_eq!(browser_sessions(&mut owner).await.len(), 2);
    let revoke = CommandBody::RevokeBrowserSession {
        session_id: owners.session_id.clone(),
    };
    let ServerMessage::CommandRejected { error, .. } = sam.answer("revoke-theirs", revoke).await
    else {
        panic!("a member revoked an owner's browser");
    };
    assert_eq!(error.code, ErrorCode::NotFound);
    let revoke = CommandBody::RevokeBrowserSession {
        session_id: owners.session_id,
    };
    assert!(matches!(
        owner.answer("revoke", revoke).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));

    // Removing Sam signs his browsers out.
    let remove = CommandBody::RevokePerson {
        person_id: sam_id,
        assertion: fresh(&mut owner, &tomas).await,
    };
    assert!(matches!(
        owner.answer("remove", remove).await,
        ServerMessage::CommandAccepted {
            result: CommandResult::Applied,
            ..
        }
    ));
    let left = browser_sessions(&mut owner).await;
    assert!(left.is_empty(), "{left:?}");
}

/// The key the daemon gave the clients sharing its profile, in its `gateway.json`.
fn gateway_key(daemon: &Daemon) -> String {
    let note: serde_json::Value =
        serde_json::from_slice(&std::fs::read(daemon.profile.join("gateway.json")).unwrap())
            .unwrap();
    note["key"].as_str().unwrap().to_owned()
}

/// Asks `daemon`, as `device` showing `key`, for a gateway stream to `target`: `Ok` once it
/// opened one, else the refusal's status and body.
async fn through_gateway(
    daemon: &Daemon,
    device: &DeviceKey,
    key: Option<&str>,
    target: &str,
) -> Result<(), (u16, Option<herder_protocol::RelayError>)> {
    let config = client_config(&daemon.fingerprint, device).unwrap();
    let tcp = tokio::net::TcpStream::connect(daemon.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("herder").unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .unwrap();
    let url = format!(
        "wss://herder{}",
        herder_protocol::RelayRoute::Gateway(target.to_owned()).path()
    );
    let mut request =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url)
            .unwrap();
    if let Some(key) = key {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
    }
    match tokio_tungstenite::client_async(request, tls).await {
        Ok(_) => Ok(()),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Err((
            response.status().as_u16(),
            response
                .body()
                .as_deref()
                .and_then(|body| serde_json::from_slice(body).ok()),
        )),
        Err(err) => panic!("the gateway upgrade failed: {err}"),
    }
}

#[tokio::test]
async fn the_gateway_opens_only_its_profiles_way_to_its_own_machines() {
    use herder_protocol::RelayErrorCode;

    let daemon = Daemon::start().await;
    // A machine the owner's apps on this machine have saved, and a port nobody saved.
    let machine = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let saved = machine.local_addr().unwrap().to_string();
    tokio::spawn(async move { while machine.accept().await.is_ok() {} });
    let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let arbitrary = elsewhere.local_addr().unwrap().to_string();
    std::fs::write(
        daemon.profile.join("machines.json"),
        serde_json::json!({"machines": [{
            "host_id": "far",
            "name": "far",
            "addresses": [saved.clone()],
            "fingerprint": "00",
            "device_key": "",
        }]})
        .to_string(),
    )
    .unwrap();

    // A client sharing the profile reaches its machine through the daemon, by the key in it,
    // signed in here or not: an app signing in to its first machine goes through it too.
    let key = gateway_key(&daemon);
    let stranger = DeviceKey::generate().unwrap();
    for device in [&daemon.owner, &stranger] {
        assert_eq!(
            through_gateway(&daemon, device, Some(&key), &saved).await,
            Ok(())
        );
    }

    // Not anywhere else, even what answers: the daemon is no proxy.
    for target in [
        arbitrary.as_str(),
        "example.com:443",
        "wg://elsewhere/10.0.0.1:7447",
    ] {
        let refused = through_gateway(&daemon, &daemon.owner, Some(&key), target).await;
        let Err((404, Some(error))) = refused else {
            panic!("{target} was not refused: {refused:?}");
        };
        assert_eq!(error.code, RelayErrorCode::UnknownHost, "{target}");
    }
    // Nor at another port of the machine's host.
    let other_port = saved.replace(':', ":1");
    assert!(
        through_gateway(&daemon, &daemon.owner, Some(&key), &other_port)
            .await
            .is_err()
    );

    // Without the key, or with another, nothing: not even the owner's device.
    for key in [None, Some("not-the-key")] {
        let refused = through_gateway(&daemon, &daemon.owner, key, &saved).await;
        let Err((403, Some(error))) = refused else {
            panic!("not refused: {refused:?}");
        };
        assert_eq!(error.code, RelayErrorCode::Forbidden);
    }
    drop(elsewhere);
}

/// A route through a WireGuard config imported in the profile is the daemon's to open, even to
/// a machine no app saved yet, as the hub being signed in to at setup: an app that opened the
/// tunnel itself, with the same key, would take the server's one peer from the daemon's tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gateway_carries_every_route_through_an_imported_config() {
    use herder_wireguard::{Endpoint, IpCidr, Key, Peer};

    let daemon = Daemon::start().await;
    let device = Key::generate().unwrap();
    let inside = std::net::SocketAddr::from(([10, 77, 0, 1], 7447));
    let endpoint = Endpoint::bind(
        "127.0.0.1:0".parse().unwrap(),
        Key::generate().unwrap(),
        IpCidr::new(std::net::Ipv4Addr::new(10, 77, 0, 1).into(), 24),
        inside,
    )
    .await
    .unwrap();
    endpoint.set_peers(vec![Peer {
        public_key: device.public(),
        address: std::net::Ipv4Addr::new(10, 77, 0, 2).into(),
    }]);
    std::fs::write(
        daemon.profile.join(herder_wireguard::imported::FILE),
        serde_json::json!({"tunnels": [{
            "id": "wireguard",
            "name": "WireGuard",
            "private_key": device.to_base64(),
            "addresses": ["10.77.0.2/32"],
            "peer_public_key": endpoint.public_key().to_base64(),
            "endpoint": endpoint.local_addr().to_string(),
            "allowed_ips": ["0.0.0.0/0", "::/0"],
        }]})
        .to_string(),
    )
    .unwrap();

    let key = gateway_key(&daemon);
    let through = format!("wg://wireguard/{inside}");
    assert_eq!(
        through_gateway(&daemon, &daemon.owner, Some(&key), &through).await,
        Ok(())
    );
    // Only through a config imported here.
    let other = format!("wg://other/{inside}");
    let refused = through_gateway(&daemon, &daemon.owner, Some(&key), &other).await;
    let Err((404, Some(error))) = refused else {
        panic!("not refused: {refused:?}");
    };
    assert_eq!(error.code, herder_protocol::RelayErrorCode::UnknownHost);
    // And still only by the profile's key.
    let refused = through_gateway(&daemon, &daemon.owner, None, &through).await;
    assert!(matches!(refused, Err((403, _))), "{refused:?}");
}

/// An agent's schedule command runs as its user within their role here, then needs the hub
/// this daemon links to: a member's that changes a job is refused before it leaves the host,
/// and on a host with no hub the owner's is refused saying scheduling needs one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_schedule_as_their_user_within_its_role_and_only_through_a_hub() {
    use herder_protocol::{ProjectId, ScheduleCommandBody, ScheduleId, ScheduleSpec, ScheduleTime};
    let daemon = Daemon::start().await;
    let owner = daemon.client().await.hello(Vec::new()).await.user_id;
    let device = daemon.member("bob");
    let member = daemon
        .client_on(&device, None)
        .await
        .hello(Vec::new())
        .await
        .user_id;
    let control = &daemon.control;
    let add = || ScheduleCommandBody::AddSchedule {
        spec: ScheduleSpec {
            name: "Nightly fixes".into(),
            prompt: "Fix things.".into(),
            when: ScheduleTime::Cron("0 3 * * *".into()),
            timezone: "Europe/Vilnius".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: None,
            model: None,
            needs: Vec::new(),
            deadline_secs: 3600,
        },
    };
    let delete = || ScheduleCommandBody::DeleteSchedule {
        schedule_id: ScheduleId::new("01J9JOB"),
    };
    for command in [add(), delete()] {
        let error = control
            .schedule(SessionId::new("s1"), member.clone(), command)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Forbidden, "{error:?}");
        assert!(error.message.contains("owners only"), "{error:?}");
    }
    // A member may read the jobs, as far as the hub goes; this host has none.
    let error = control
        .schedule(
            SessionId::new("s1"),
            member,
            ScheduleCommandBody::ListSchedules,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unsupported, "{error:?}");
    let error = control
        .schedule(SessionId::new("s1"), owner, add())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unsupported, "{error:?}");
    assert!(error.message.contains("needs a hub"), "{error:?}");
    let gone = control
        .schedule(SessionId::new("s1"), UserId::new("gone"), add())
        .await
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::Forbidden);
}
