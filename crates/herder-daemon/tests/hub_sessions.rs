//! Every session through the hub (`docs/specs/personal-agent.md`, Decided in P39.4): a hub
//! and two daemons, a Linux box and a Mac, each with the fake echo provider. An agent on one
//! lists the other's sessions with `overview` and messages one with `send_session`, as the
//! person who prompted it, with that person's role on each machine. Without a hub both tools
//! work as before.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use herder_adapters::{
    Adapter, AdapterCommand, AdapterEvent, AdapterSession, Capabilities, StartFuture, StartRequest,
};
use herder_client_core::Client as HubClient;
use herder_daemon::auth::{Auth, PAIRING_TTL, authenticator};
use herder_daemon::config::{HubConfig, HubWorkConfig, Retention};
use herder_daemon::hub::route::HubRoute;
use herder_daemon::hub::{
    HostSecrets, HubStore, LIVENESS_TIMEOUT, Replicator, Server, WakeOnEvent,
};
use herder_daemon::mcp;
use herder_daemon::session::hub_work::{HubWork, Platform};
use herder_daemon::session::{
    AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup, ulid_turn_ids,
};
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, Event, EventBody, HostId, Item, ItemBody, ItemId,
    PermissionMode, Project, ProjectId, Provider, Role, SessionId, UserId,
};
use herder_store::Store;
use herder_tasktools::CallToolResult;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A provider whose agent answers every prompt `Done: <prompt>`.
struct Echo;

impl Adapter for Echo {
    fn start(&self, _request: StartRequest) -> StartFuture {
        Box::pin(async move {
            let (commands, mut received) = mpsc::unbounded_channel();
            let (events, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                while let Some(command) = received.recv().await {
                    match command {
                        AdapterCommand::SendPrompt { turn_id, text, .. } => {
                            let item = Item {
                                agent_message: None,
                                follow_up: None,
                                parent_call_id: None,
                                id: ItemId::new(format!("item-{turn_id}")),
                                turn_id: turn_id.clone(),
                                body: ItemBody::AssistantMessage {
                                    text: format!("Done: {text}"),
                                },
                            };
                            let out = [
                                AdapterEvent::TurnStarted {
                                    turn_id: turn_id.clone(),
                                },
                                AdapterEvent::ItemCompleted { item },
                                AdapterEvent::TurnCompleted {
                                    turn_id,
                                    usage: None,
                                },
                            ];
                            for event in out {
                                let _ = events.send(event).await;
                            }
                        }
                        AdapterCommand::Shutdown => break,
                        _ => {}
                    }
                }
                let _ = events.send(AdapterEvent::Exited { error: None }).await;
            });
            Ok(AdapterSession {
                capabilities: Capabilities {
                    native_model_switch: true,
                    native_permission_mode_switch: true,
                    reports_usage: false,
                    native_resume: false,
                },
                commands,
                events: rx,
            })
        })
    }
}

fn echo() -> Provider {
    Provider::Other("echo".into())
}

fn project() -> ProjectId {
    ProjectId::new("github.com/org/app")
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Hub {
    addr: std::net::SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    client: HubClient,
}

impl Hub {
    /// A hub on `dir`, with alice its owner and `members` its members.
    async fn start(dir: &Path, members: &[&str]) -> Self {
        std::fs::create_dir_all(dir.join("tls")).unwrap();
        let tls = Tls::load_or_create(&dir.join("tls"), "hub").unwrap();
        let auth = Arc::new(Auth::open(dir).unwrap());
        let store = HubStore::open(dir.join("hub.db")).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let fingerprint = tls.fingerprint().to_owned();
        let host = Host {
            id: HostId::new("hub"),
            name: "hub".into(),
        };
        let server = Server::new(
            tls,
            Arc::clone(&auth),
            store,
            host,
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        tokio::spawn(server.run(vec![listener], CancellationToken::new()));
        authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-phone");
        for member in members {
            authenticator::enroll_known(&auth, member, Role::Member, &format!("fp-{member}"));
        }
        let client =
            HubClient::open(dir.join("client").display().to_string(), "test".into()).unwrap();
        authenticator::sign_in(
            &auth,
            &client,
            vec![addr.to_string()],
            &fingerprint,
            "alice",
        )
        .await
        .unwrap();
        Self {
            addr,
            fingerprint,
            auth,
            client,
        }
    }

    /// Where a host replicates to, pairing as the host-only device `host`.
    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig::new(
            self.addr.to_string(),
            self.fingerprint.clone(),
            Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        )
    }

    /// Waits until the hub lists `hosts` online, each with the sessions it has now.
    async fn online(&self, hosts: &[&str]) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let machines = self.client.machines();
            let listed = machines.iter().find(|m| m.host_id.as_str() == "hub");
            let online = |host: &&str| {
                listed.is_some_and(|hub| {
                    hub.hosts
                        .iter()
                        .any(|h| h.host_id.as_str() == *host && h.online)
                })
            };
            if hosts.iter().all(online) {
                // Each reports its facts right after its hello.
                tokio::time::sleep(Duration::from_millis(500)).await;
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{hosts:?} never came online"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

struct Quiet(Arc<tokio::sync::Mutex<()>>);

impl EventSink for Quiet {
    /// Runs under the journal's lock, so whoever holds the mutex holds the journal up, as a
    /// slow disk does.
    fn event(&self, _: &Event) {
        drop(self.0.blocking_lock());
    }
    fn snapshot(&self, _: &SessionId, _: &Item) {}
    fn delta(&self, _: &SessionId, _: &ItemId, _: &str) {}
    fn sessions_changed(&self, _: &[herder_protocol::SessionHead]) {}
    fn accounts_changed(&self, _: &[herder_protocol::Account]) {}
}

/// The daemon as an agent drives it, for `overview`: this host's sessions.
struct Overview(SessionManager);

impl mcp::Control for Overview {
    fn overview(&self) -> mcp::ControlFuture<mcp::Overview> {
        let sessions = self.0.clone();
        Box::pin(async move {
            Ok(mcp::Overview {
                sessions: sessions.sessions().await.unwrap(),
                projects: Vec::new(),
                accounts: Vec::new(),
            })
        })
    }

    fn command(
        &self,
        _: SessionId,
        _: UserId,
        _: CommandBody,
    ) -> mcp::ControlFuture<CommandResult> {
        Box::pin(async { Ok(CommandResult::Applied) })
    }

    fn schedule(
        &self,
        _: SessionId,
        _: UserId,
        _: herder_protocol::ScheduleCommandBody,
    ) -> mcp::ControlFuture<CommandResult> {
        Box::pin(async { Ok(CommandResult::Applied) })
    }
}

/// A daemon whose owner is alice and whose members are `members`: the echo provider, a
/// project, the task tools over MCP, and a replicator when it has a hub.
struct Daemon {
    sessions: SessionManager,
    data_dir: PathBuf,
    auth: Arc<Auth>,
    shutdown: CancellationToken,
    /// Where the host says why its hub connection last failed.
    secrets: Arc<HostSecrets>,
    /// Locked, it blocks the journal from the next event on.
    journal_gate: Arc<tokio::sync::Mutex<()>>,
}

impl Daemon {
    async fn start(dir: &Path, host: &str, members: &[&str], hub: Option<HubConfig>) -> Self {
        let repo = dir.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let auth = Arc::new(Auth::open(dir).unwrap());
        authenticator::enroll_known(&auth, "alice", Role::Owner, &format!("fp-alice-{host}"));
        for member in members {
            let fingerprint = format!("fp-{member}-{host}");
            authenticator::enroll_known(&auth, member, Role::Member, &fingerprint);
        }
        let mut adapters = Adapters::new();
        adapters.register(echo(), Arc::new(Echo));
        let mut accounts = Accounts::new();
        accounts.insert(
            AccountId::new("main"),
            AccountConfig {
                provider: echo(),
                label: "Main".into(),
                config_dir: None,
                fallback: false,
                endpoint: None,
            },
        );
        let changed = Arc::new(Notify::new());
        let journal_gate = Arc::default();
        let secrets = Arc::new(HostSecrets::default());
        let sink = Arc::new(WakeOnEvent {
            next: Arc::new(Quiet(Arc::clone(&journal_gate))) as Arc<dyn EventSink>,
            notify: Arc::clone(&changed),
        });
        let setup = Setup {
            store: Store::open(dir.join("herder.db")).unwrap(),
            adapters,
            accounts,
            sink,
            turn_ids: ulid_turn_ids(),
            worktrees: Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        };
        let shutdown = CancellationToken::new();
        let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
        sessions
            .set_projects(&[Project {
                project_id: project(),
                name: "app".into(),
                paths: vec![repo.to_str().unwrap().to_owned()],
                remote: None,
                default_permission_mode: None,
                default_account: None,
                setup_command: None,
                icon: None,
                icon_uploaded: false,
                icon_background: None,
                private_artifacts: false,
            }])
            .await;
        sessions
            .serve_control(Arc::new(Overview(sessions.clone())))
            .unwrap();
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        sessions
            .serve_mcp(mcp::Config {
                data_dir: data_dir.clone(),
                herder: PathBuf::from("/opt/herder"),
            })
            .unwrap();
        let platform = Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
            xcode: false,
        };
        sessions
            .run_hub_work(Arc::new(HubWork::on(
                Arc::clone(&auth),
                dir.join("daemon.toml"),
                HubWorkConfig::default(),
                platform,
            )))
            .unwrap();
        if let Some(hub) = hub {
            let replicator = Replicator {
                hub,
                device: Replicator::device_key(dir).unwrap(),
                host: Host {
                    id: HostId::new(host),
                    name: host.to_owned(),
                },
                sessions: sessions.clone(),
                changed,
                secrets: Arc::clone(&secrets),
                commands: Arc::default(),
                relayed: Arc::default(),
                route: HubRoute::new(dir.to_owned(), None),
            };
            tokio::spawn(replicator.run(shutdown.clone()));
        }
        Self {
            sessions,
            data_dir,
            auth,
            shutdown,
            secrets,
            journal_gate,
        }
    }

    /// The user `name` is here.
    fn user(&self, name: &str) -> UserId {
        self.auth
            .people()
            .into_iter()
            .find(|person| person.name == name)
            .map(|person| UserId::new(person.person_id.as_str()))
            .unwrap_or_else(|| panic!("{name} is not on this daemon"))
    }

    /// A session in `mode` that `name` created and prompted, once its turn ended, so its CLI
    /// holds an MCP token and it acts for them.
    async fn session(&self, name: &str, mode: PermissionMode) -> SessionId {
        let by = self.user(name);
        let create = CommandBody::CreateSession {
            repo: None,
            project_id: Some(project()),
            branch: None,
            account_id: None,
            provider: Some(echo()),
            model: None,
            permission_mode: Some(mode),
            failover_pin: None,
            chat: false,
        };
        let CommandResult::SessionCreated { session_id } =
            self.sessions.handle(by.clone(), create).await.unwrap()
        else {
            panic!("expected a created session");
        };
        let prompt = CommandBody::SendPrompt {
            session_id: session_id.clone(),
            text: "Plan.".into(),
            images: Vec::new(),
            files: Vec::new(),
        };
        self.sessions.handle(by, prompt).await.unwrap();
        self.until(&session_id, |event| {
            matches!(event.body, EventBody::TurnCompleted { .. })
        })
        .await;
        session_id
    }

    async fn journal(&self, session_id: &SessionId) -> Vec<Event> {
        self.sessions.read_since(session_id, 0, 1000).await.unwrap()
    }

    async fn until(&self, session_id: &SessionId, matching: impl Fn(&Event) -> bool) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if self.journal(session_id).await.iter().any(&matching) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// An MCP client for `session`'s CLI, through the shim.
    fn connect(&self, session: &SessionId) -> Client {
        let (input, shim_input) = tokio::io::duplex(1 << 16);
        let (shim_output, output) = tokio::io::duplex(1 << 16);
        let (dir, session) = (self.data_dir.clone(), session.clone());
        let shim =
            tokio::spawn(async move { mcp::shim(&dir, &session, shim_input, shim_output).await });
        Client {
            input,
            output: BufReader::new(output),
            _shim: shim,
            next_id: 0,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

struct Client {
    input: DuplexStream,
    output: BufReader<DuplexStream>,
    _shim: JoinHandle<anyhow::Result<()>>,
    next_id: u64,
}

impl Client {
    async fn call(&mut self, name: &str, arguments: Value) -> CallToolResult {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        });
        let mut line = request.to_string();
        line.push('\n');
        self.input.write_all(line.as_bytes()).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(2 * TIMEOUT, self.output.read_line(&mut line))
            .await
            .expect("no answer in time")
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id, "{response}");
        serde_json::from_value(response["result"].clone()).unwrap()
    }

    /// A successful call's `structuredContent`.
    async fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert!(!result.is_error, "{name}: {result:?}");
        result.structured_content.unwrap()
    }

    /// A failed call's error.
    async fn fails(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert!(result.is_error, "{name}: {result:?}");
        serde_json::from_str(&result.content[0].text).unwrap()
    }
}

/// The sessions `overview` lists for the machine `host`.
fn listed(overview: &Value, host: &str) -> Vec<String> {
    let machines = overview["machines"].as_array().cloned().unwrap_or_default();
    machines
        .iter()
        .find(|machine| machine["host_id"] == host)
        .map(|machine| {
            machine["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|session| session["session_id"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `event` is the prompt of `text` from the session `from`.
fn message_from(event: &Event, from: &SessionId, text: &str) -> bool {
    matches!(&event.body, EventBody::ItemAdded { item }
        if item.agent_message.as_ref().is_some_and(|m| m.sender_session_id == *from)
            && matches!(&item.body, ItemBody::UserMessage { text: t, .. } if t == text))
}

/// Waits until the hub's index holds `session`, as `overview` from `agent` lists it on `host`.
async fn listed_eventually(tools: &mut Client, host: &str, session: &SessionId) -> Value {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let overview = tools.ok("overview", json!({})).await;
        if listed(&overview, host).contains(&session.to_string()) {
            return overview;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{session} never listed on {host}: {overview}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_lists_and_messages_a_session_on_another_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let devbox = Daemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &[],
        Some(hub.host_config("devbox")),
    )
    .await;
    let mac = Daemon::start(
        &tmp.path().join("mac"),
        "mac",
        &[],
        Some(hub.host_config("mac")),
    )
    .await;
    hub.online(&["devbox", "mac"]).await;

    let padding = mac.session("alice", PermissionMode::AutoEdit).await;
    let agent = devbox.session("alice", PermissionMode::FullAccess).await;
    let mut tools = devbox.connect(&agent);

    // The Mac's session, with its machine; this machine's own are in `sessions` only.
    let overview = listed_eventually(&mut tools, "mac", &padding).await;
    let mac_listing = overview["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|machine| machine["host_id"] == "mac")
        .unwrap()
        .clone();
    assert_eq!(mac_listing["name"], "mac");
    assert_eq!(mac_listing["online"], true);
    let session = &mac_listing["sessions"][0];
    assert_eq!(session["project_id"], "github.com/org/app");
    assert!(session["status"].is_string(), "{session}");
    assert!(session["branch"].is_string(), "{session}");
    assert!(listed(&overview, "devbox").is_empty(), "{overview}");
    assert!(
        overview["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|head| head["session_id"] == agent.as_str()),
        "{overview}"
    );
    assert!(overview.get("machines_unavailable").is_none(), "{overview}");

    // A message to it goes through the hub and prompts it on the Mac.
    let sent = tools
        .ok(
            "send_session",
            json!({ "session_id": padding, "text": "How is the padding?", "message_id": "m1" }),
        )
        .await;
    assert_eq!(sent, json!({ "queued": false, "duplicate": false }));
    mac.until(&padding, |event| {
        message_from(event, &agent, "How is the padding?")
    })
    .await;
    mac.until(&padding, |event| {
        matches!(&event.body, EventBody::ItemAdded { item }
            if matches!(&item.body, ItemBody::AssistantMessage { text } if text == "Done: How is the padding?"))
    })
    .await;
    let relayed = mac
        .journal(&padding)
        .await
        .into_iter()
        .find_map(|event| match event.body {
            EventBody::ItemAdded { item } => item.agent_message,
            _ => None,
        })
        .unwrap();
    assert_eq!(relayed.hop_count, 1);
    assert_eq!(relayed.permission_ceiling, PermissionMode::FullAccess);

    // Sent again with the same key, it is the same delivery; other text under it is refused.
    let again = tools
        .ok(
            "send_session",
            json!({ "session_id": padding, "text": "How is the padding?", "message_id": "m1" }),
        )
        .await;
    assert_eq!(again["duplicate"], true, "{again}");
    let prompts = mac
        .journal(&padding)
        .await
        .iter()
        .filter(|event| message_from(event, &agent, "How is the padding?"))
        .count();
    assert_eq!(prompts, 1);
    let conflict = tools
        .fails(
            "send_session",
            json!({ "session_id": padding, "text": "Something else", "message_id": "m1" }),
        )
        .await;
    assert_eq!(conflict["code"], "not_allowed", "{conflict}");

    // No machine has this one.
    let missing = tools
        .fails(
            "send_session",
            json!({ "session_id": "01JNOSUCHSESSION", "text": "Hi", "message_id": "m2" }),
        )
        .await;
    assert_eq!(missing["code"], "not_found", "{missing}");

    // A sender may not prompt a session with more permissions than its own.
    let careful = devbox.session("alice", PermissionMode::ReadOnly).await;
    let mut careful_tools = devbox.connect(&careful);
    let higher = careful_tools
        .fails(
            "send_session",
            json!({ "session_id": padding, "text": "Edit it", "message_id": "m3" }),
        )
        .await;
    assert_eq!(higher["code"], "not_allowed", "{higher}");
    assert!(
        higher["message"].as_str().unwrap().contains("permissions"),
        "{higher}"
    );

    // A session on the Mac reaches one here back the same way, with no more permissions.
    let mut mac_tools = mac.connect(&padding);
    let back = mac_tools
        .ok(
            "send_session",
            json!({ "session_id": careful, "text": "Nearly done", "message_id": "r1" }),
        )
        .await;
    assert_eq!(back["duplicate"], false, "{back}");
    devbox
        .until(&careful, |event| {
            message_from(event, &padding, "Nearly done")
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_agent_sees_and_reaches_only_what_the_member_may() {
    let tmp = tempfile::tempdir().unwrap();
    // Bob is a member of the hub and of the box, not of the Mac; carol is on the box only.
    let hub = Hub::start(&tmp.path().join("hub"), &["bob"]).await;
    let devbox = Daemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["bob", "carol"],
        Some(hub.host_config("devbox")),
    )
    .await;
    let mac = Daemon::start(
        &tmp.path().join("mac"),
        "mac",
        &[],
        Some(hub.host_config("mac")),
    )
    .await;
    hub.online(&["devbox", "mac"]).await;
    let padding = mac.session("alice", PermissionMode::ReadOnly).await;

    // Bob sees the hub's sessions, as in his own app, but cannot prompt one on the Mac.
    let bobs = devbox.session("bob", PermissionMode::FullAccess).await;
    let mut bob = devbox.connect(&bobs);
    listed_eventually(&mut bob, "mac", &padding).await;
    let refused = bob
        .fails(
            "send_session",
            json!({ "session_id": padding, "text": "Hi", "message_id": "b1" }),
        )
        .await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not on the machine"),
        "{refused}"
    );
    assert!(
        !mac.journal(&padding)
            .await
            .iter()
            .any(|event| message_from(event, &bobs, "Hi")),
    );

    // Carol is not on the hub: her agent sees no other machine and reaches none.
    let carols = devbox.session("carol", PermissionMode::FullAccess).await;
    let mut carol = devbox.connect(&carols);
    let overview = carol.ok("overview", json!({})).await;
    assert!(overview.get("machines").is_none(), "{overview}");
    assert!(
        overview["machines_unavailable"]
            .as_str()
            .unwrap()
            .contains("not on the hub"),
        "{overview}"
    );
    let refused = carol
        .fails(
            "send_session",
            json!({ "session_id": padding, "text": "Hi", "message_id": "c1" }),
        )
        .await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");

    // Alice, an owner everywhere, reaches it.
    let alices = devbox.session("alice", PermissionMode::FullAccess).await;
    let mut alice = devbox.connect(&alices);
    let sent = alice
        .ok(
            "send_session",
            json!({ "session_id": padding, "text": "Hi", "message_id": "a1" }),
        )
        .await;
    assert_eq!(sent["duplicate"], false, "{sent}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_hub_both_tools_stay_on_this_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let alone = Daemon::start(&tmp.path().join("alone"), "alone", &[], None).await;
    let agent = alone.session("alice", PermissionMode::FullAccess).await;
    let other = alone.session("alice", PermissionMode::AutoEdit).await;
    let mut tools = alone.connect(&agent);

    let overview = tools.ok("overview", json!({})).await;
    assert!(overview.get("machines").is_none(), "{overview}");
    assert!(overview.get("machines_unavailable").is_none(), "{overview}");

    let sent = tools
        .ok(
            "send_session",
            json!({ "session_id": other, "text": "Hello", "message_id": "l1" }),
        )
        .await;
    assert_eq!(sent["duplicate"], false, "{sent}");
    alone
        .until(&other, |event| message_from(event, &agent, "Hello"))
        .await;
    let missing = tools
        .fails(
            "send_session",
            json!({ "session_id": "01JNOSUCHSESSION", "text": "Hi", "message_id": "l2" }),
        )
        .await;
    assert_eq!(missing["code"], "not_found", "{missing}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_journal_does_not_drop_the_hub_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let config = hub.host_config("linux-box");
    let linux = Daemon::start(&tmp.path().join("linux"), "linux-box", &[], Some(config)).await;
    let session_id = linux.session("alice", PermissionMode::Ask).await;
    hub.online(&["linux-box"]).await;

    let held = linux.journal_gate.lock().await;
    let (sessions, by) = (linux.sessions.clone(), linux.user("alice"));
    let switch = CommandBody::SetModel {
        session_id,
        model: "other".into(),
    };
    let writing = tokio::spawn(async move { sessions.handle(by, switch).await });
    // The write holds the journal: reads wait.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while tokio::time::timeout(Duration::from_millis(500), linux.sessions.sessions())
        .await
        .is_ok()
    {
        assert!(tokio::time::Instant::now() < deadline, "never held up");
    }
    // Longer than a keepalive and the 15 s of silence after which a host gives the hub up.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(21);
    while tokio::time::Instant::now() < deadline {
        let link = linux.secrets.hub_account_missing("main");
        assert!(
            !link.contains("has not answered"),
            "the host gave up a hub that answers"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(held);
    writing.await.unwrap().unwrap();
}
