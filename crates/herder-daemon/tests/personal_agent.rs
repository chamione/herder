//! The personal agent runs (`docs/specs/personal-agent.md`, Decided in P39.6): a hub and two
//! daemons, each with a scripted fake provider, a clone of one project, its own WebSocket
//! server driving its agents' commands, and a link to the hub. The hub starts alice's agent on
//! one of them; the test drives the agent's tools as its CLI would, over MCP. Big work runs in
//! a visible session whose question and finished turn reach the agent as notes; small work
//! runs in a hidden helper the agent promotes; and when the agent's machine goes away, the
//! hub starts it on the other, carrying on from its ledger, memory and recent conversation. A
//! member's agent never gets a terminal. Bots reach each sender's agent, and what the hub
//! keeps for them survives its restart (P39.8, P39.10).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use herder_adapters::{
    Adapter, AdapterCommand, AdapterEvent, AdapterSession, Capabilities, StartFuture, StartRequest,
};
use herder_client_core::Client as HubClient;
use herder_daemon::Fanout;
use herder_daemon::auth::{Auth, PAIRING_TTL, authenticator};
use herder_daemon::bots::Bots;
use herder_daemon::bots::bridge::{Activity, Inbound, Message, Place, Post, Stopped};
use herder_daemon::bots::fake::{FakeBridge, Sent};
use herder_daemon::bots::runner::{self, Runner};
use herder_daemon::config::{Config, HubConfig, HubWorkConfig, Retention};
use herder_daemon::hub::{HubStore, LIVENESS_TIMEOUT, Link, LinkSetup, Server, WakeOnEvent};
use herder_daemon::login::Logins;
use herder_daemon::mcp;
use herder_daemon::session::hub_work::{HubWork, Platform};
use herder_daemon::session::{
    AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup, ulid_turn_ids,
};
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountId, Bot, BotDefaults, BotId, BotKind, BotUser, CommandBody, CommandResult, Event,
    EventBody, HostId, HubWorkSettings, Item, ItemBody, ItemId, PermissionMode, PersonId, Project,
    ProjectId, Provider, QuestionId, Role, SessionHead, SessionId, SessionStatus, TurnId, UserId,
};
use herder_store::Store;
use herder_tasktools::CallToolResult;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The pull request the scripted agent opens once its question is answered.
const PR: &str = "https://github.com/org/app/pull/7";

/// A provider whose agent asks "A or B?" on a prompt of `Ask.`, then answers with the pull
/// request it opened; works on a prompt of `Hang.` until stopped; and answers any other prompt
/// `Done: <prompt>`.
struct Scripted;

fn reply(turn_id: TurnId, text: String) -> Vec<AdapterEvent> {
    let item = Item {
        agent_message: None,
        follow_up: None,
        parent_call_id: None,
        id: ItemId::new(format!("item-{turn_id}")),
        turn_id: turn_id.clone(),
        body: ItemBody::AssistantMessage { text },
    };
    vec![
        AdapterEvent::ItemCompleted { item },
        AdapterEvent::TurnCompleted {
            turn_id,
            usage: None,
        },
    ]
}

impl Adapter for Scripted {
    fn start(&self, _request: StartRequest) -> StartFuture {
        Box::pin(async move {
            let (commands, mut received) = mpsc::unbounded_channel();
            let (events, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut blocked = None;
                while let Some(command) = received.recv().await {
                    let mut out = Vec::new();
                    match command {
                        AdapterCommand::SendPrompt { turn_id, text, .. } => {
                            out.push(AdapterEvent::TurnStarted {
                                turn_id: turn_id.clone(),
                            });
                            if text == "Ask." {
                                out.push(AdapterEvent::QuestionAsked {
                                    question_id: QuestionId::new(format!("q-{turn_id}")),
                                    turn_id: turn_id.clone(),
                                    text: "A or B?".into(),
                                    choices: vec!["A".into(), "B".into()],
                                    multi_select: false,
                                });
                                blocked = Some(turn_id);
                            } else if text == "Hang." {
                                blocked = Some(turn_id);
                            } else {
                                let text: String = text.chars().take(200).collect();
                                out.extend(reply(turn_id, format!("Done: {text}")));
                            }
                        }
                        AdapterCommand::AnswerQuestion { answer, .. } => {
                            if let Some(turn_id) = blocked.take() {
                                let answer = serde_json::to_string(&answer).unwrap();
                                let text = format!("Answered {answer}. Opened {PR}");
                                out.extend(reply(turn_id, text));
                            }
                        }
                        AdapterCommand::Interrupt => {
                            if let Some(turn_id) = blocked.take() {
                                out.push(AdapterEvent::TurnInterrupted { turn_id });
                            }
                        }
                        AdapterCommand::Shutdown => break,
                        _ => {}
                    }
                    for event in out {
                        let _ = events.send(event).await;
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

fn scripted() -> Provider {
    Provider::Other("scripted".into())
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

/// A hub on its own runtime, so stopping it drops every task at once, as a killed process
/// would.
struct Runtime(Option<tokio::runtime::Runtime>);

impl Runtime {
    fn new() -> Self {
        Self(Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        ))
    }

    async fn run<T: Send + 'static>(&self, task: impl Future<Output = T> + Send + 'static) -> T {
        self.0.as_ref().unwrap().spawn(task).await.unwrap()
    }

    async fn kill(mut self) {
        let runtime = self.0.take().unwrap();
        tokio::task::spawn_blocking(move || runtime.shutdown_timeout(TIMEOUT))
            .await
            .unwrap();
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

struct Hub {
    runtime: Runtime,
    dir: PathBuf,
    addr: std::net::SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    client: HubClient,
}

impl Hub {
    /// A hub on `dir`, with alice its owner and `members` its members, that moves an agent
    /// whose machine is gone for two seconds.
    async fn start(dir: &Path, members: &[&str]) -> Self {
        Self::start_on(dir, 0, members).await
    }

    /// [`Hub::start`], listening on `port` (0 for any).
    async fn start_on(dir: &Path, port: u16, members: &[&str]) -> Self {
        let runtime = Runtime::new();
        let data = dir.to_owned();
        let (addr, fingerprint, auth) = runtime
            .run(async move {
                std::fs::create_dir_all(data.join("tls")).unwrap();
                let tls = Tls::load_or_create(&data.join("tls"), "hub").unwrap();
                let auth = Arc::new(Auth::open(&data).unwrap());
                let store = HubStore::open(data.join("hub.db")).unwrap();
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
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
                server.personal_agent_grace(Duration::from_secs(2));
                tokio::spawn(server.run(vec![listener], CancellationToken::new()));
                (addr, fingerprint, auth)
            })
            .await;
        if auth.owner().is_none() {
            authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-phone");
            for member in members {
                authenticator::enroll_known(&auth, member, Role::Member, &format!("fp-{member}"));
            }
        }
        let client = HubClient::open(
            dir.join(format!("client-{}", ulid::Ulid::generate()))
                .display()
                .to_string(),
            "test".into(),
        )
        .unwrap();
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
            runtime,
            dir: dir.to_owned(),
            addr,
            fingerprint,
            auth,
            client,
        }
    }

    /// Stops this hub, as a killed process, and starts it again where it was.
    async fn restart(self) -> Self {
        let Self {
            runtime, dir, addr, ..
        } = self;
        runtime.kill().await;
        Self::start_on(&dir, addr.port(), &[]).await
    }

    /// Where a host replicates to, pairing as the host-only device `host`.
    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig::new(
            self.addr.to_string(),
            self.fingerprint.clone(),
            Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        )
    }

    /// The person `name` is on the hub.
    fn person(&self, name: &str) -> PersonId {
        self.auth
            .people()
            .into_iter()
            .find(|person| person.name == name)
            .map(|person| person.person_id)
            .unwrap_or_else(|| panic!("{name} is not on the hub"))
    }

    /// Turns the Personal agent integration on or off.
    async fn agents(&self, enabled: bool) {
        let command = CommandBody::SetPersonalAgentEnabled { enabled };
        let result = self.client.send(HostId::new("hub"), command).await.unwrap();
        assert!(
            matches!(&result, CommandResult::PersonalAgent { agent } if agent.enabled == enabled),
            "{result:?}"
        );
    }

    /// Turns the Scheduled jobs integration on.
    async fn jobs(&self) {
        let command = CommandBody::SetScheduledJobs { enabled: true };
        let result = self.client.send(HostId::new("hub"), command).await.unwrap();
        assert!(
            matches!(result, CommandResult::ScheduledJobs { .. }),
            "{result:?}"
        );
    }

    /// alice's agent once `done` holds of it.
    async fn agent_until(
        &self,
        done: impl Fn(&herder_protocol::PersonalAgent) -> bool,
    ) -> herder_protocol::PersonalAgent {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let agent = self.agent().await;
            if done(&agent) {
                return agent;
            }
            assert!(tokio::time::Instant::now() < deadline, "{agent:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// alice's agent as the hub tells her of it.
    async fn agent(&self) -> herder_protocol::PersonalAgent {
        let result = self
            .client
            .send(HostId::new("hub"), CommandBody::GetPersonalAgent)
            .await
            .unwrap();
        let CommandResult::PersonalAgent { agent } = result else {
            panic!("expected the personal agent, got {result:?}");
        };
        agent
    }

    /// The ledger of alice's agent.
    async fn ledger(&self) -> Vec<herder_protocol::LedgerEntry> {
        let result = self
            .client
            .send(HostId::new("hub"), CommandBody::ListLedger)
            .await
            .unwrap();
        let CommandResult::Ledger { entries } = result else {
            panic!("expected the ledger, got {result:?}");
        };
        entries
    }
}

/// A daemon whose owner is alice and whose members are `members`, as `herder daemon` puts
/// one together: the scripted provider, a clone of the project, the task tools over MCP, hub
/// work, its link to the hub, and its WebSocket server, which runs its agents' commands.
struct Daemon {
    sessions: SessionManager,
    data_dir: PathBuf,
    shutdown: CancellationToken,
}

impl Daemon {
    /// A daemon marked 24/7, with the project.
    async fn start(dir: &Path, host: &str, members: &[&str], hub: HubConfig) -> Self {
        Self::start_with(dir, host, members, hub, true, true).await
    }

    /// A daemon marked 24/7 or not, with the project or without.
    async fn start_with(
        dir: &Path,
        host: &str,
        members: &[&str],
        hub: HubConfig,
        always_on: bool,
        with_project: bool,
    ) -> Self {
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
        adapters.register(scripted(), Arc::new(Scripted));
        let mut accounts = Accounts::new();
        accounts.insert(
            AccountId::new("main"),
            AccountConfig {
                provider: scripted(),
                label: "Main".into(),
                config_dir: None,
                fallback: false,
                endpoint: None,
            },
        );
        let changed = Arc::new(Notify::new());
        let fanout = Arc::new(Fanout::default());
        let sink = Arc::new(WakeOnEvent {
            next: Arc::clone(&fanout) as Arc<dyn EventSink>,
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
        let projects = [Project {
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
        }];
        let projects = if with_project { &projects[..] } else { &[] };
        sessions.set_projects(projects).await;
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
                HubWorkConfig {
                    always_on,
                    ..HubWorkConfig::default()
                },
                platform,
            )))
            .unwrap();
        let me = Host {
            id: HostId::new(host),
            name: host.to_owned(),
        };
        let link = Link::start(
            LinkSetup {
                config_file: dir.join("daemon.toml"),
                host: me.clone(),
                sessions: sessions.clone(),
                changed,
                data_dir: dir.to_owned(),
                own_vpn: None,
                shutdown: shutdown.clone(),
                secrets: Arc::default(),
                local: None,
            },
            Some(hub),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("tls")).unwrap();
        let tls = Tls::load_or_create(&dir.join("tls"), host).unwrap();
        let terminals = Terminals::new(Arc::clone(&fanout), PathBuf::from("/bin/sh"));
        let server = herder_daemon::ws::Server::new(
            tls,
            auth,
            fanout,
            sessions.clone(),
            terminals,
            Logins::default(),
            me,
        );
        server.link_hub(Arc::new(link)).unwrap();
        sessions.serve_control(server.control()).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        tokio::spawn(server.run(vec![listener], shutdown.clone()));
        Self {
            sessions,
            data_dir,
            shutdown,
        }
    }

    /// Marks this machine 24/7 or not, as its owner `by` does on its page.
    async fn mark(&self, by: &PersonId, always_on: bool) {
        let settings = HubWorkSettings {
            always_on,
            ..HubWorkSettings::from(HubWorkConfig::default())
        };
        let command = CommandBody::SetHubWork { settings };
        self.sessions
            .handle(UserId::new(by.as_str()), command)
            .await
            .unwrap();
    }

    async fn heads(&self) -> Vec<SessionHead> {
        self.sessions.sessions().await.unwrap()
    }

    async fn head(&self, session_id: &SessionId) -> SessionHead {
        self.heads()
            .await
            .into_iter()
            .find(|head| head.session_id == *session_id)
            .expect("no such session")
    }

    async fn journal(&self, session_id: &SessionId) -> Vec<Event> {
        self.sessions.read_since(session_id, 0, 1000).await.unwrap()
    }

    /// The first event of `session_id`'s journal that `matching` takes, once there is one.
    async fn until<T>(&self, session_id: &SessionId, matching: impl Fn(&Event) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if let Some(found) = self.journal(session_id).await.iter().find_map(&matching) {
                return found;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting on a session's journal"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// `person`'s agent here, once it runs and its first turn ended, so its CLI holds an MCP
    /// token.
    async fn agent(&self, person: &PersonId) -> SessionId {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        let agent = loop {
            let found = self.heads().await.into_iter().find(|head| {
                head.personal_agent.as_ref() == Some(person)
                    && head.status != SessionStatus::Archived
            });
            if let Some(head) = found {
                break head.session_id;
            }
            assert!(tokio::time::Instant::now() < deadline, "no agent started");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        self.until(&agent, |event| {
            matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
        })
        .await;
        agent
    }

    /// A session of the project that `by` created here, not prompted yet.
    async fn create(&self, by: &PersonId) -> SessionId {
        let create = CommandBody::CreateSession {
            repo: None,
            project_id: Some(project()),
            branch: None,
            account_id: None,
            provider: Some(scripted()),
            model: None,
            permission_mode: Some(PermissionMode::AutoEdit),
            failover_pin: None,
            chat: false,
        };
        let CommandResult::SessionCreated { session_id } = self
            .sessions
            .handle(UserId::new(by.as_str()), create)
            .await
            .unwrap()
        else {
            panic!("expected a created session");
        };
        session_id
    }

    /// Sends `text` to `session_id` as `by`.
    async fn prompt(&self, by: &PersonId, session_id: &SessionId, text: &str) {
        let prompt = CommandBody::SendPrompt {
            session_id: session_id.clone(),
            text: text.into(),
            images: Vec::new(),
            files: Vec::new(),
        };
        self.sessions
            .handle(UserId::new(by.as_str()), prompt)
            .await
            .unwrap();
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
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut line = request.to_string();
        line.push('\n');
        self.input.write_all(line.as_bytes()).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(3 * TIMEOUT, self.output.read_line(&mut line))
            .await
            .expect("no answer in time")
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    async fn call(&mut self, name: &str, arguments: Value) -> CallToolResult {
        let params = json!({ "name": name, "arguments": arguments });
        let response = self.request("tools/call", params).await;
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

/// The text of a prompt `event` is, from a person or as an agent's message.
fn prompt(event: &Event) -> Option<String> {
    match &event.body {
        EventBody::ItemAdded { item } => match &item.body {
            ItemBody::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// A note from herder about `session` in an agent's journal, containing `text`.
fn note(event: &Event, session: &SessionId, text: &str) -> Option<String> {
    let EventBody::ItemAdded { item } = &event.body else {
        return None;
    };
    let message = item.agent_message.as_ref()?;
    let ItemBody::UserMessage { text: note, .. } = &item.body else {
        return None;
    };
    (message.sender_session_id == *session && note.contains(text)).then(|| note.clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_runs_big_and_small_work_and_moves_to_another_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let alice = hub.person("alice");
    let mut daemons = vec![
        (
            "linux",
            Daemon::start(
                &tmp.path().join("linux"),
                "linux",
                &[],
                hub.host_config("linux"),
            )
            .await,
        ),
        (
            "mac",
            Daemon::start(&tmp.path().join("mac"), "mac", &[], hub.host_config("mac")).await,
        ),
    ];
    hub.agents(true).await;
    hub.jobs().await;

    // The hub starts alice's agent on one machine, and says where.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let placed = loop {
        if let Some(session) = hub.agent().await.session {
            break session;
        }
        assert!(tokio::time::Instant::now() < deadline, "no agent placed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let at = daemons
        .iter()
        .position(|(host, _)| *host == placed.host_id.as_str())
        .unwrap();
    let daemon = &daemons[at].1;
    let agent = daemon.agent(&alice).await;
    assert_eq!(agent, placed.session_id);
    let head = daemon.head(&agent).await;
    assert!(head.chat);
    let mode = daemon
        .until(&agent, |event| match &event.body {
            EventBody::SessionCreated {
                permission_mode, ..
            } => Some(*permission_mode),
            _ => None,
        })
        .await;
    assert_eq!(mode, PermissionMode::ReadOnly, "it never edits code");
    let first = daemon.until(&agent, prompt).await;
    assert!(first.contains("You are Collie"), "{first}");

    // Its CLI is told it is a personal agent, and gets the agent's tools.
    let mut tools = daemon.connect(&agent);
    let init = tools
        .request("initialize", json!({ "protocolVersion": "2025-06-18" }))
        .await;
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("personal agent"), "{instructions}");
    assert!(
        instructions.contains("Your name is Collie."),
        "{instructions}"
    );
    let list = tools.request("tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for tool in [
        "ledger",
        "memory",
        "search_history",
        "start_session",
        "promote",
    ] {
        assert!(names.contains(&tool), "{names:?}");
    }
    assert!(
        !names.contains(&"remember"),
        "a bot's tools are not the agent's"
    );

    // It learns something about alice.
    let memory = tools
        .ok(
            "memory",
            json!({ "action": "remember", "text": "Prefers small PRs" }),
        )
        .await;
    assert_eq!(memory["facts"][0]["text"], "Prefers small PRs");

    // Big work: a visible session of alice's, which the agent watches through its ledger.
    let started = tools
        .ok(
            "start_session",
            json!({ "project_id": project(), "goal": "Dark mode", "prompt": "Ask." }),
        )
        .await;
    let big = SessionId::new(started["session_id"].as_str().unwrap());
    assert_eq!(started["host_id"], placed.host_id.as_str());
    let head = daemon.head(&big).await;
    assert_eq!(head.parent, None, "it is visible, of its own");
    assert_eq!(head.personal_agent, None);
    let ledger = hub.ledger().await;
    assert_eq!(ledger[0].spec.goal, "Dark mode");
    assert_eq!(ledger[0].spec.session.as_ref().unwrap().session_id, big);

    // Its question reaches the agent, which answers it.
    let question = daemon
        .until(&big, |event| match &event.body {
            EventBody::QuestionAsked { question_id, .. } => Some(question_id.clone()),
            _ => None,
        })
        .await;
    let asked = daemon
        .until(&agent, |event| note(event, &big, "A or B?"))
        .await;
    assert!(asked.contains(question.as_str()), "{asked}");
    let answer = json!({
        "command": {
            "type": "answer_question",
            "session_id": big,
            "question_id": question,
            "answer": { "type": "choice", "index": 1 },
        }
    });
    tools.ok("command", answer).await;

    // Its finished turn reaches the agent with the pull request it opened.
    let finished = daemon
        .until(&agent, |event| note(event, &big, "finished a turn"))
        .await;
    assert!(finished.contains(PR), "{finished}");

    // alice writes to the session herself: the agent hears of it.
    let direct = CommandBody::SendPrompt {
        session_id: big.clone(),
        text: "Make it blue too.".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    daemon
        .sessions
        .handle(UserId::new(alice.as_str()), direct)
        .await
        .unwrap();
    let wrote = daemon
        .until(&agent, |event| note(event, &big, "Your person wrote to"))
        .await;
    assert!(wrote.contains("Make it blue too."), "{wrote}");

    // Small work: a hidden helper of the agent's, on the project, which it promotes.
    let spawned = tools
        .ok(
            "spawn",
            json!({ "task": "Fix the typo", "prompt": "Fix the typo.", "project_id": project() }),
        )
        .await;
    let helper = SessionId::new(spawned["child"].as_str().unwrap());
    let head = daemon.head(&helper).await;
    assert_eq!(
        head.parent.as_ref(),
        Some(&agent),
        "a helper is the agent's child"
    );
    assert!(!head.chat, "a helper works on its project");
    daemon
        .until(&helper, |event| {
            matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
        })
        .await;
    daemon
        .until(&agent, |event| note(event, &helper, "Your helper"))
        .await;
    let promoted = tools.ok("promote", json!({ "child": helper })).await;
    assert_eq!(promoted["session_id"], helper.as_str());
    assert_eq!(daemon.head(&helper).await.parent, None, "promoted");
    daemon
        .until(&helper, |event| {
            matches!(event.body, EventBody::SessionPromoted { .. }).then_some(())
        })
        .await;
    let ledger = hub.ledger().await;
    assert!(
        ledger.iter().any(|entry| entry.spec.goal == "Fix the typo"
            && entry.spec.session.as_ref().unwrap().session_id == helper),
        "{ledger:?}"
    );

    // Its past conversation is searchable.
    let found = tools
        .ok("search_history", json!({ "query": "collie start" }))
        .await;
    let who: Vec<&str> = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| found["who"].as_str().unwrap())
        .collect();
    assert_eq!(who, ["you", "person"], "newest first: {found}");

    // A scheduled job it creates reports its runs to it.
    let created = tools
        .ok(
            "schedule",
            json!({
                "action": "create",
                "name": "Nightly",
                "prompt": "Tidy.",
                "cron": "0 3 * * *",
                "timezone": "UTC",
                "project_id": project(),
            }),
        )
        .await;
    let job = created["schedule"]["schedule_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tools
        .ok("schedule", json!({ "action": "run", "schedule_id": job }))
        .await;
    let report = daemon
        .until(&agent, |event| {
            prompt(event).filter(|text| text.contains("scheduled job \"Nightly\""))
        })
        .await;
    assert!(report.contains("finished"), "{report}");

    // The agent's machine goes away: the hub starts it on the other, carrying on.
    drop(tools);
    let (gone, _) = daemons.remove(at);
    let other = &daemons[0].1;
    let moved = other.agent(&alice).await;
    let seed = other.until(&moved, prompt).await;
    assert!(seed.contains("carry on here"), "{seed}");
    assert!(seed.contains("[active] Dark mode"), "{seed}");
    assert!(seed.contains("Fix the typo"), "{seed}");
    assert!(seed.contains("Prefers small PRs"), "{seed}");
    assert!(seed.contains("Your recent conversation"), "{seed}");
    assert!(seed.contains("you: Done:"), "{seed}");
    let now = hub.agent().await;
    assert_eq!(
        now.session
            .map(|session| session.host_id.as_str().to_owned()),
        Some(daemons[0].0.to_owned()),
        "moved off {gone}"
    );
}

/// The sessions `overview` lists for the machine `host`, once it lists `session` there.
async fn listed_on(tools: &mut Client, host: &str, session: &SessionId) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let overview = tools.ok("overview", json!({})).await;
        let sessions: Vec<Value> = overview["machines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|machine| machine["host_id"] == host)
            .flat_map(|machine| machine["sessions"].as_array().unwrap().clone())
            .collect();
        if sessions
            .iter()
            .any(|listed| listed["session_id"] == session.as_str())
        {
            return sessions;
        }
        assert!(tokio::time::Instant::now() < deadline, "{overview}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_acts_on_sessions_on_the_other_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let alice = hub.person("alice");
    let daemons = [
        (
            "linux",
            Daemon::start(
                &tmp.path().join("linux"),
                "linux",
                &[],
                hub.host_config("linux"),
            )
            .await,
        ),
        (
            "mac",
            Daemon::start(&tmp.path().join("mac"), "mac", &[], hub.host_config("mac")).await,
        ),
    ];
    hub.agents(true).await;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let placed = loop {
        if let Some(session) = hub.agent().await.session {
            break session;
        }
        assert!(tokio::time::Instant::now() < deadline, "no agent placed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let (here, there) = if placed.host_id.as_str() == daemons[0].0 {
        (&daemons[0].1, &daemons[1])
    } else {
        (&daemons[1].1, &daemons[0])
    };
    let (there_host, there) = (there.0, &there.1);
    let agent = here.agent(&alice).await;
    let mut tools = here.connect(&agent);

    // A session of alice's on the other machine, which the agent watches through its ledger.
    let watched = there.create(&alice).await;
    let entry = json!({
        "goal": "Dark mode",
        "session": { "session_id": watched, "host_id": there_host },
        "status": "active",
    });
    tools
        .ok("ledger", json!({ "action": "put", "entry": entry }))
        .await;
    there.prompt(&alice, &watched, "Ask.").await;

    // Its question reaches the agent, which answers it there through the hub.
    let question = there
        .until(&watched, |event| match &event.body {
            EventBody::QuestionAsked { question_id, .. } => Some(question_id.clone()),
            _ => None,
        })
        .await;
    let asked = here
        .until(&agent, |event| note(event, &watched, "A or B?"))
        .await;
    assert!(asked.contains(question.as_str()), "{asked}");
    let answer = json!({
        "command": {
            "type": "answer_question",
            "session_id": watched,
            "question_id": question,
            "answer": { "type": "choice", "index": 1 },
        }
    });
    tools.ok("command", answer).await;
    let answered_by = there
        .until(&watched, |event| match &event.body {
            EventBody::QuestionAnswered { .. } => Some(event.by.clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        answered_by,
        Some(UserId::new(alice.as_str())),
        "answered as alice"
    );
    let finished = there
        .until(&watched, |event| match &event.body {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::AssistantMessage { text } if text.starts_with("Answered") => {
                    Some(text.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .await;
    assert!(finished.contains(PR), "{finished}");

    // A child another session runs there gets orders from its parent only.
    let parent = there.create(&alice).await;
    there.prompt(&alice, &parent, "Plan.").await;
    there
        .until(&parent, |event| {
            matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
        })
        .await;
    let spawned = there
        .connect(&parent)
        .ok("spawn", json!({ "task": "Fix A", "prompt": "Do A." }))
        .await;
    let child = SessionId::new(spawned["child"].as_str().unwrap());
    let listed = listed_on(&mut tools, there_host, &child).await;
    let summary = listed
        .iter()
        .find(|listed| listed["session_id"] == child.as_str())
        .unwrap();
    assert_eq!(summary["parent"], parent.as_str(), "{summary}");
    let refused = tools
        .fails(
            "send_session",
            json!({ "session_id": child, "text": "Stop.", "message_id": "stop-1" }),
        )
        .await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains(parent.as_str()),
        "names the parent: {refused}"
    );
    assert!(
        !there
            .journal(&child)
            .await
            .iter()
            .any(|event| { prompt(event).is_some_and(|text| text == "Stop.") }),
        "the child never got it"
    );
    tools
        .ok(
            "send_session",
            json!({ "session_id": parent, "text": "Stop A.", "message_id": "stop-2" }),
        )
        .await;
    there
        .until(&parent, |event| {
            prompt(event).filter(|text| text == "Stop A.")
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_members_agent_never_gets_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &["bob"]).await;
    let bob = hub.person("bob");
    let daemon = Daemon::start(
        &tmp.path().join("linux"),
        "linux",
        &["bob"],
        hub.host_config("linux"),
    )
    .await;
    hub.agents(true).await;
    let agent = daemon.agent(&bob).await;
    let mut tools = daemon.connect(&agent);
    let refused = tools
        .fails(
            "command",
            json!({
                "command": { "type": "open_terminal", "session_id": agent, "cols": 80, "rows": 24 }
            }),
        )
        .await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");
    assert!(
        refused["message"].as_str().unwrap().contains("terminal"),
        "{refused}"
    );
}

/// A bot on a daemon, driven over the fake bridge: what it sends is on `bridge`.
struct ChatBot {
    bridge: Arc<FakeBridge>,
    inbound: mpsc::Sender<Inbound>,
    /// Kept so the runner runs: with a hub it reads no session events.
    _events: broadcast::Sender<Event>,
}

impl ChatBot {
    /// Runs `bot` on `daemon`, the host `host`, as `herder daemon` runs it once connected.
    fn start(daemon: &Daemon, host: &str, dir: &Path, bot: Bot) -> Self {
        let config = dir.join(format!("{}.toml", bot.bot_id));
        std::fs::write(&config, "").unwrap();
        let bots = Bots::new(&Config::load_file(&config).unwrap());
        let bridge = Arc::new(FakeBridge::new(HashMap::new()));
        let runner = Runner::new(
            bot.clone(),
            Arc::clone(&bridge) as _,
            runner::Host {
                host_id: HostId::new(host),
                sessions: daemon.sessions.clone(),
                names: Arc::new(|_| None),
            },
            bots.bindings(&bot.bot_id),
        );
        let (inbound, received) = mpsc::channel(16);
        let (events, _) = broadcast::channel(16);
        tokio::spawn(runner.run(received, events.subscribe(), daemon.shutdown.clone()));
        Self {
            bridge,
            inbound,
            _events: events,
        }
    }

    /// `user` writes `text` as the first message of the thread `thread` of `channel`: a
    /// mention, or a direct message when `direct`.
    async fn say(&self, channel: &str, thread: &str, user: &str, direct: bool, text: &str) {
        self.write(channel, thread, thread, user, direct, text)
            .await;
    }

    /// `user` writes `text` as the message `id` of the thread `thread` of `channel`.
    async fn write(
        &self,
        channel: &str,
        thread: &str,
        id: &str,
        user: &str,
        direct: bool,
        text: &str,
    ) {
        let message = Message {
            place: place(channel, thread),
            message_id: id.into(),
            user_id: user.into(),
            direct,
            mentioned: !direct,
            text: text.into(),
            files: Vec::new(),
        };
        self.inbound.send(Inbound::Message(message)).await.unwrap();
    }

    /// Waits until the bot posted `text` in `channel`'s `thread`.
    async fn posted(&self, channel: &str, thread: &str, text: &str) {
        let at = place(channel, thread);
        self.bridge
            .until(|sent| {
                sent.iter().any(|sent| {
                    matches!(sent, Sent::Post { place, post: Post::Text(posted), .. }
                        if *place == at && posted.contains(text))
                })
            })
            .await;
    }

    /// Waits until the bot shows `channel`'s `thread` working on a personal agent's turn, with
    /// a Stop; the message's id.
    async fn working(&self, channel: &str, thread: &str) -> String {
        let at = place(channel, thread);
        let find = |sent: &[Sent]| {
            sent.iter().find_map(|sent| match sent {
                Sent::Post {
                    place,
                    id,
                    post: Post::AgentWorking { .. },
                } if *place == at => Some(id.clone()),
                _ => None,
            })
        };
        find(&self.bridge.until(|sent| find(sent).is_some()).await).unwrap()
    }

    /// Waits until the bot deleted its message `id`.
    async fn deleted(&self, id: &str) {
        self.bridge
            .until(|sent| {
                sent.iter()
                    .any(|sent| matches!(sent, Sent::Delete { id: deleted, .. } if deleted == id))
            })
            .await;
    }

    /// Waits until the bot told `user` only, in `channel`'s `thread`, something with `text`.
    async fn noted(&self, channel: &str, thread: &str, user: &str, text: &str) {
        let at = place(channel, thread);
        self.bridge
            .until(|sent| {
                sent.iter().any(|sent| {
                    matches!(sent, Sent::Ephemeral { place, user_id, text: noted }
                        if *place == at && user_id == user && noted.contains(text))
                })
            })
            .await;
    }
}

fn place(channel: &str, thread: &str) -> Place {
    Place {
        channel_id: channel.into(),
        thread_id: thread.into(),
    }
}

/// Someone a bot takes messages from everywhere, linked to `person` on the hub.
fn sender(id: &str, name: &str, person: Option<&PersonId>) -> BotUser {
    BotUser {
        external_user_id: id.into(),
        display_name: name.into(),
        dm: true,
        channels: true,
        approve: true,
        notify: true,
        owner: false,
        user_id: person.map(|person| UserId::new(person.as_str())),
    }
}

fn bot(id: &str, kind: BotKind, allow: Vec<BotUser>) -> Bot {
    Bot {
        bot_id: BotId::new(id),
        kind,
        name: id.into(),
        token: "BOT_TOKEN".parse().unwrap(),
        app_token: None,
        allow,
        defaults: BotDefaults::default(),
        channel_bindings: Vec::new(),
        instructions: None,
    }
}

/// The prompt `text` in an agent's journal, as its person wrote it: by them, not as an agent's
/// message.
fn from_person(event: &Event, text: &str) -> Option<Option<UserId>> {
    let EventBody::ItemAdded { item } = &event.body else {
        return None;
    };
    match &item.body {
        ItemBody::UserMessage { text: prompt, .. }
            if prompt == text && item.agent_message.is_none() =>
        {
            Some(event.by.clone())
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bots_talk_to_each_senders_personal_agent_on_another_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &["bob"]).await;
    let (alice, bob) = (hub.person("alice"), hub.person("bob"));
    let mac = Daemon::start(
        &tmp.path().join("mac"),
        "mac",
        &["bob"],
        hub.host_config("mac"),
    )
    .await;
    let linux = Daemon::start_with(
        &tmp.path().join("linux"),
        "linux",
        &["bob"],
        hub.host_config("linux"),
        false,
        true,
    )
    .await;
    // The agents run on the mac, the one marked 24/7; the bots on the linux machine.
    hub.agents(true).await;
    let alices = mac.agent(&alice).await;
    let bobs = mac.agent(&bob).await;
    let slack = ChatBot::start(
        &linux,
        "linux",
        tmp.path(),
        bot(
            "slack",
            BotKind::Slack,
            vec![
                sender("U1", "Ada", Some(&alice)),
                sender("U2", "Bo", Some(&bob)),
                sender("U3", "Cy", None),
            ],
        ),
    );
    let telegram = ChatBot::start(
        &linux,
        "linux",
        tmp.path(),
        bot(
            "telegram",
            BotKind::Telegram,
            vec![sender("7", "Ada", Some(&alice))],
        ),
    );

    // alice and bob each start a thread in one Slack channel: each reaches their own agent,
    // as a message from them, and each agent answers in its thread.
    slack.say("C1", "1.1", "U1", false, "Fix the padding").await;
    slack
        .say("C1", "1.2", "U2", false, "Ship the colours")
        .await;
    slack
        .posted("C1", "1.1", "For Ada: Done: Fix the padding")
        .await;
    slack
        .posted("C1", "1.2", "For Bo: Done: Ship the colours")
        .await;
    let by = mac
        .until(&alices, |event| from_person(event, "Fix the padding"))
        .await;
    assert_eq!(
        by,
        Some(UserId::new(alice.as_str())),
        "the same conversation as in the app"
    );
    let by = mac
        .until(&bobs, |event| from_person(event, "Ship the colours"))
        .await;
    assert_eq!(by, Some(UserId::new(bob.as_str())));
    let journal = mac.journal(&alices).await;
    assert!(
        !journal
            .iter()
            .any(|event| from_person(event, "Ship the colours").is_some()),
        "bob's message never reaches alice's agent"
    );
    // No session per thread: the bots' machine starts none.
    assert!(linux.heads().await.is_empty(), "{:?}", linux.heads().await);

    // A Telegram message reaches the same agent; a direct message's answer names nobody.
    telegram.say("42", "9", "7", true, "What runs now?").await;
    telegram.posted("42", "9", "Done: What runs now?").await;
    mac.until(&alices, |event| from_person(event, "What runs now?"))
        .await;

    // Someone linked to no person on the hub reaches no agent, and is told so.
    slack.say("C1", "1.3", "U3", false, "Hello?").await;
    slack
        .bridge
        .until(|sent| {
            sent.iter().any(|sent| {
                matches!(sent, Sent::Ephemeral { user_id, text, .. }
                    if user_id == "U3" && text.contains("You reach no personal agent"))
            })
        })
        .await;

    // Work alice starts from a thread reports there, even after she wrote in another.
    slack.say("C1", "2.1", "U1", false, "Ask.").await;
    let question = mac
        .until(&alices, |event| match &event.body {
            EventBody::QuestionAsked { question_id, .. } => Some(question_id.clone()),
            _ => None,
        })
        .await;
    slack.say("C1", "3.1", "U1", false, "Status?").await;
    slack.working("C1", "3.1").await;
    // Let the hub read the agent's running turn before the agent starts work in it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut tools = mac.connect(&alices);
    let started = tools
        .ok(
            "start_session",
            json!({ "project_id": project(), "goal": "Dark mode", "prompt": "Build it." }),
        )
        .await;
    let big = SessionId::new(started["session_id"].as_str().unwrap());
    mac.until(&big, |event| {
        matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
    })
    .await;
    let answer = CommandBody::AnswerQuestion {
        session_id: alices.clone(),
        question_id: question,
        answer: herder_protocol::Answer::Choice { index: 0 },
        images: Vec::new(),
        files: Vec::new(),
    };
    mac.sessions
        .handle(UserId::new(alice.as_str()), answer)
        .await
        .unwrap();
    slack.posted("C1", "2.1", "For Ada: Answered").await;
    slack.posted("C1", "3.1", "For Ada: Done: Status?").await;
    slack
        .posted("C1", "2.1", "For Ada: Done: [herder] Session")
        .await;
    let in_other = slack.bridge.sent().iter().any(|sent| {
        matches!(sent, Sent::Post { place, post: Post::Text(text), .. }
            if place.thread_id == "3.1" && text.contains("[herder]"))
    });
    assert!(!in_other, "the work's report goes to its own thread");

    // With the personal agent off, the bot says why no agent answers.
    hub.agents(false).await;
    slack.say("C1", "4.1", "U1", false, "Anyone there?").await;
    slack
        .posted("C1", "4.1", "the personal agent is off on this hub")
        .await;
}

/// The question `session` asks after `after` events of its journal.
async fn question_after(daemon: &Daemon, session: &SessionId, after: usize) -> QuestionId {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let journal = daemon.journal(session).await;
        let asked = journal
            .iter()
            .skip(after)
            .find_map(|event| match &event.body {
                EventBody::QuestionAsked { question_id, .. } => Some(question_id.clone()),
                _ => None,
            });
        if let Some(question) = asked {
            return question;
        }
        assert!(tokio::time::Instant::now() < deadline, "no question asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// alice answers `question` of `session` on `daemon` with its choice `index`.
async fn choose(
    daemon: &Daemon,
    alice: &PersonId,
    session: &SessionId,
    question: QuestionId,
    index: u32,
) {
    let answer = CommandBody::AnswerQuestion {
        session_id: session.clone(),
        question_id: question,
        answer: herder_protocol::Answer::Choice { index },
        images: Vec::new(),
        files: Vec::new(),
    };
    daemon
        .sessions
        .handle(UserId::new(alice.as_str()), answer)
        .await
        .unwrap();
}

/// alice writes `text` to `session` on `daemon`, as in the app.
async fn write(daemon: &Daemon, alice: &PersonId, session: &SessionId, text: &str) {
    let prompt = CommandBody::SendPrompt {
        session_id: session.clone(),
        text: text.into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    daemon
        .sessions
        .handle(UserId::new(alice.as_str()), prompt)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_and_bot_threads_survive_restarts_and_prompts_match_by_id() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let alice = hub.person("alice");
    let mac = Daemon::start(&tmp.path().join("mac"), "mac", &[], hub.host_config("mac")).await;
    let linux = Daemon::start_with(
        &tmp.path().join("linux"),
        "linux",
        &[],
        hub.host_config("linux"),
        false,
        true,
    )
    .await;
    // The agent runs on the mac, the one marked 24/7; the bot on the linux machine.
    hub.agents(true).await;
    let agent = mac.agent(&alice).await;
    let slack = ChatBot::start(
        &linux,
        "linux",
        tmp.path(),
        bot(
            "slack",
            BotKind::Slack,
            vec![sender("U1", "Ada", Some(&alice))],
        ),
    );

    // alice types in the app what she also writes in a thread, while the agent is busy: the
    // thread's prompt is answered there, matched by id, and the app's is not.
    let before = mac.journal(&agent).await.len();
    write(&mac, &alice, &agent, "Ask.").await;
    let busy = question_after(&mac, &agent, before).await;
    write(&mac, &alice, &agent, "Ask.").await;
    slack.say("C1", "1.1", "U1", false, "Ask.").await;
    slack.working("C1", "1.1").await;
    let before = mac.journal(&agent).await.len();
    choose(&mac, &alice, &agent, busy, 0).await;
    let from_app = question_after(&mac, &agent, before).await;
    let before = mac.journal(&agent).await.len();
    choose(&mac, &alice, &agent, from_app, 0).await;
    let from_thread = question_after(&mac, &agent, before).await;
    choose(&mac, &alice, &agent, from_thread, 1).await;
    slack
        .posted("C1", "1.1", r#"Answered {"type":"choice","index":1}"#)
        .await;
    let answered_app = slack.bridge.sent().iter().any(|sent| {
        matches!(sent, Sent::Post { post: Post::Text(text), .. } if text.contains(r#""index":0"#))
    });
    assert!(
        !answered_app,
        "the app's prompt is not answered in the thread"
    );

    // Work alice starts from a thread is put in the ledger; then she writes in another.
    let before = mac.journal(&agent).await.len();
    slack.say("C1", "2.1", "U1", false, "Ask.").await;
    let question = question_after(&mac, &agent, before).await;
    // Let the hub read the agent's running turn before the agent starts work in it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut tools = mac.connect(&agent);
    let started = tools
        .ok(
            "start_session",
            json!({ "project_id": project(), "goal": "Dark mode", "prompt": "Build it." }),
        )
        .await;
    drop(tools);
    let big = SessionId::new(started["session_id"].as_str().unwrap());
    mac.until(&big, |event| {
        matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
    })
    .await;
    choose(&mac, &alice, &agent, question, 0).await;
    slack.posted("C1", "2.1", "For Ada: Answered").await;
    slack.say("C1", "3.1", "U1", false, "Status?").await;
    slack.posted("C1", "3.1", "For Ada: Done: Status?").await;

    // The hub restarts; the work's report still goes to the thread it was started from.
    let hub = hub.restart().await;
    write(&mac, &alice, &big, "Make it blue too.").await;
    slack
        .posted("C1", "2.1", "For Ada: Done: [herder] Your person wrote to")
        .await;
    let in_other = slack.bridge.sent().iter().any(|sent| {
        matches!(sent, Sent::Post { place, post: Post::Text(text), .. }
            if place.thread_id == "3.1" && text.contains("[herder]"))
    });
    assert!(!in_other, "the work's report goes to its own thread");

    // Work on the linux machine, in alice's ledger.
    let created = linux
        .sessions
        .handle(
            UserId::new(alice.as_str()),
            CommandBody::CreateSession {
                repo: None,
                project_id: Some(project()),
                chat: false,
                branch: None,
                account_id: None,
                provider: None,
                model: None,
                permission_mode: None,
                failover_pin: None,
            },
        )
        .await
        .unwrap();
    let CommandResult::SessionCreated { session_id: work } = created else {
        panic!("no session: {created:?}");
    };
    write(&linux, &alice, &work, "Start.").await;
    linux
        .until(&work, |event| {
            matches!(event.body, EventBody::TurnCompleted { .. }).then_some(())
        })
        .await;
    let entry = CommandBody::PutLedgerEntry {
        entry_id: None,
        entry: herder_protocol::LedgerEntrySpec {
            goal: "Linux work".into(),
            session: Some(herder_protocol::LedgerSession {
                session_id: work.clone(),
                host_id: HostId::new("linux"),
            }),
            status: herder_protocol::LedgerStatus::Active,
            decisions: Vec::new(),
            prs: Vec::new(),
            open_questions: Vec::new(),
        },
    };
    hub.client.send(HostId::new("hub"), entry).await.unwrap();

    // The agent's machine goes away and no other may run it: a note raised meanwhile waits,
    // and reaches the agent once it is placed again.
    drop(mac);
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while hub.agent().await.waiting.is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the agent never moved"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    write(&linux, &alice, &work, "Later.").await;
    linux
        .until(&work, |event| {
            prompt(event).filter(|text| text == "Later.").map(|_| ())
        })
        .await;
    // Let the hub read the finished turn while no agent runs.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let done = linux
            .journal(&work)
            .await
            .iter()
            .filter(|event| matches!(event.body, EventBody::TurnCompleted { .. }))
            .count();
        if done == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the work never finished"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    linux.mark(&alice, true).await;
    let moved = linux.agent(&alice).await;
    // The first turn may have a note too, if the hub read its end only after the ledger entry.
    let finished = "finished a turn. Its final message: Done: Later.";
    linux
        .until(&moved, |event| note(event, &work, finished))
        .await;
}

/// The agent's answer to the question `question` in its journal, and who gave it.
fn answer_to(
    event: &Event,
    question: &QuestionId,
) -> Option<(herder_protocol::Answer, Option<UserId>)> {
    match &event.body {
        EventBody::QuestionAnswered {
            question_id,
            answer,
            ..
        } if question_id == question => Some((answer.clone(), event.by.clone())),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_answers_the_agents_question_and_stops_its_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let alice = hub.person("alice");
    let mac = Daemon::start(&tmp.path().join("mac"), "mac", &[], hub.host_config("mac")).await;
    let linux = Daemon::start_with(
        &tmp.path().join("linux"),
        "linux",
        &[],
        hub.host_config("linux"),
        false,
        true,
    )
    .await;
    // The agent runs on the mac, the one marked 24/7; the bots on the linux machine.
    hub.agents(true).await;
    let alices = mac.agent(&alice).await;
    let slack = ChatBot::start(
        &linux,
        "linux",
        tmp.path(),
        bot(
            "slack",
            BotKind::Slack,
            vec![sender("U1", "Ada", Some(&alice))],
        ),
    );
    let telegram = ChatBot::start(
        &linux,
        "linux",
        tmp.path(),
        bot(
            "telegram",
            BotKind::Telegram,
            vec![sender("7", "Ada", Some(&alice))],
        ),
    );

    // The agent's question shows in the thread its turn answers in, with its choices; the
    // thread stops showing the agent working while it waits for alice.
    slack.say("C1", "1.1", "U1", false, "Ask.").await;
    let working = slack.working("C1", "1.1").await;
    slack
        .posted("C1", "1.1", "For Ada: A or B?\n\n• A\n• B")
        .await;
    slack.posted("C1", "1.1", "Reply here to answer.").await;
    slack.deleted(&working).await;
    let question = mac
        .until(&alices, |event| match &event.body {
            EventBody::QuestionAsked { question_id, .. } => Some(question_id.clone()),
            _ => None,
        })
        .await;

    // A message in another thread meanwhile is no answer: it waits as a prompt.
    slack.say("C1", "2.1", "U1", false, "Status?").await;
    slack.working("C1", "2.1").await;

    // alice's reply in the question's thread answers it, as her; the turn goes on and answers
    // there, then the other thread's prompt runs.
    slack
        .write("C1", "1.1", "1.2", "U1", false, "B, the blue one")
        .await;
    let (answer, by) = mac
        .until(&alices, |event| answer_to(event, &question))
        .await;
    assert_eq!(
        answer,
        herder_protocol::Answer::Text {
            text: "B, the blue one".into()
        }
    );
    assert_eq!(by, Some(UserId::new(alice.as_str())));
    slack
        .posted(
            "C1",
            "1.1",
            "For Ada: Answered {\"type\":\"text\",\"text\":\"B, the blue one\"}",
        )
        .await;
    slack.posted("C1", "2.1", "For Ada: Done: Status?").await;
    let journal = mac.journal(&alices).await;
    assert!(
        !journal
            .iter()
            .any(|event| from_person(event, "B, the blue one").is_some()),
        "an answer is not a prompt"
    );

    // Telegram's Stop button, on the message that shows the agent working, stops its turn.
    telegram.say("42", "9", "7", true, "Hang.").await;
    let working = telegram.working("42", "9").await;
    mac.until(&alices, |event| from_person(event, "Hang."))
        .await;
    let stop = herder_daemon::bots::bridge::Press {
        place: place("42", "9"),
        user_id: "7".into(),
        direct: true,
        action: herder_daemon::bots::bridge::Action::StopAgent,
    };
    telegram
        .inbound
        .send(Inbound::Press(stop.clone()))
        .await
        .unwrap();
    telegram.posted("42", "9", "Stopped.").await;
    telegram.deleted(&working).await;
    mac.until(&alices, |event| {
        matches!(event.body, EventBody::TurnInterrupted { .. }).then_some(())
    })
    .await;

    // With nothing running, Stop says so to the presser only.
    telegram.inbound.send(Inbound::Press(stop)).await.unwrap();
    telegram
        .noted("42", "9", "7", "not working on anything")
        .await;

    // Slack's own Stop, on a chat that shows the agent working itself, does the same.
    slack.bridge.agent();
    slack.say("C2", "5.1", "U1", false, "Hang.").await;
    slack
        .bridge
        .until(|sent| {
            sent.iter().any(|sent| {
                matches!(sent, Sent::Activity { place: at, activity: Activity::Working, .. }
                    if *at == place("C2", "5.1"))
            })
        })
        .await;
    let stopped = Stopped {
        place: place("C2", "5.1"),
        user_id: "U1".into(),
        direct: false,
    };
    slack.inbound.send(Inbound::Stopped(stopped)).await.unwrap();
    slack.posted("C2", "5.1", "For Ada: Stopped.").await;
    slack
        .bridge
        .until(|sent| {
            sent.iter().any(|sent| {
                matches!(sent, Sent::Activity { place: at, activity: Activity::Ready, .. }
                    if *at == place("C2", "5.1"))
            })
        })
        .await;
}

/// The personal agent is an integration of its own: off, no agent runs; on, it runs only on a
/// machine marked 24/7, while Best machine and the agent's `start_session` place sessions on
/// any machine the person is on, all with Scheduled jobs off.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_runs_on_a_24_7_machine_and_its_sessions_prefer_one() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(&tmp.path().join("hub"), &[]).await;
    let alice = hub.person("alice");
    // Neither is marked 24/7 yet; only the linux machine has the project.
    let mac = Daemon::start_with(
        &tmp.path().join("mac"),
        "mac",
        &[],
        hub.host_config("mac"),
        false,
        false,
    )
    .await;
    let linux = Daemon::start_with(
        &tmp.path().join("linux"),
        "linux",
        &[],
        hub.host_config("linux"),
        false,
        true,
    )
    .await;

    // Off by default: no agent runs, and alice is told why.
    let off = hub
        .agent_until(|agent| agent.waiting.as_deref().is_some_and(|w| w.contains("off")))
        .await;
    assert!(!off.enabled);
    assert_eq!(
        off.waiting.as_deref(),
        Some(
            "the personal agent is off on this hub: an owner turns it on in the herder app, \
             under Integrations"
        )
    );
    // Best machine takes no integration: with every one off, and none of alice's machines
    // marked 24/7, it falls back to any of hers, the linux machine with the project.
    let spec = herder_protocol::PlacementSpec {
        project_id: project(),
        provider: scripted(),
        model: None,
        permission_mode: None,
        needs: Vec::new(),
        prompt: Some("Ask.".into()),
        images: Vec::new(),
        files: Vec::new(),
    };
    let placed = hub
        .client
        .send(HostId::new("hub"), CommandBody::PlaceSession { spec })
        .await
        .unwrap();
    let CommandResult::Placement { placement } = placed else {
        panic!("no placement: {placed:?}");
    };
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let host = loop {
        let listed = hub
            .client
            .send(HostId::new("hub"), CommandBody::ListPlacements)
            .await
            .unwrap();
        let CommandResult::Placements { placements } = listed else {
            panic!("no placements: {listed:?}");
        };
        let state = placements
            .into_iter()
            .find(|listed| listed.placement_id == placement.placement_id)
            .map(|listed| listed.state);
        match state {
            Some(herder_protocol::PlacementState::Placed { host_id, .. }) => break host_id,
            state => assert!(tokio::time::Instant::now() < deadline, "{state:?}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        host,
        HostId::new("linux"),
        "a machine not marked 24/7 takes a Best-machine session"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    for daemon in [&mac, &linux] {
        assert!(
            daemon
                .heads()
                .await
                .iter()
                .all(|head| head.personal_agent.is_none()),
            "no agent runs while the integration is off"
        );
    }

    // On, with no machine marked 24/7: the agent waits, saying to mark one.
    hub.agents(true).await;
    let waiting = hub
        .agent_until(|agent| agent.waiting.as_deref().is_some_and(|w| w.contains("24/7")))
        .await;
    assert!(waiting.enabled);
    assert!(waiting.session.is_none());
    assert!(
        waiting
            .waiting
            .as_deref()
            .unwrap()
            .contains("an owner marks one 24/7 on its page"),
        "{waiting:?}"
    );

    // Marked, the mac runs it, though it has no project.
    mac.mark(&alice, true).await;
    let agent = mac.agent(&alice).await;
    let placed = hub.agent_until(|agent| agent.session.is_some()).await;
    assert_eq!(placed.session.unwrap().host_id, HostId::new("mac"));
    assert!(
        linux
            .heads()
            .await
            .iter()
            .all(|head| head.personal_agent.is_none())
    );

    // With one of alice's machines marked, Best machine takes only those: the mac has no
    // project, so the request waits rather than going to the unmarked linux machine.
    let spec = herder_protocol::PlacementSpec {
        project_id: project(),
        provider: scripted(),
        model: None,
        permission_mode: None,
        needs: Vec::new(),
        prompt: None,
        images: Vec::new(),
        files: Vec::new(),
    };
    let asked = hub
        .client
        .send(HostId::new("hub"), CommandBody::PlaceSession { spec })
        .await
        .unwrap();
    let CommandResult::Placement { placement } = asked else {
        panic!("no placement: {asked:?}");
    };
    assert!(
        matches!(
            &placement.state,
            herder_protocol::PlacementState::Waiting {
                reason: herder_protocol::WaitReason::NotCloned,
                ..
            }
        ),
        "{placement:?}"
    );
    let cancel = CommandBody::CancelPlacement {
        placement_id: placement.placement_id,
    };
    hub.client.send(HostId::new("hub"), cancel).await.unwrap();

    // Marked too, the linux machine takes the agent's `start_session`.
    linux.mark(&alice, true).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut tools = mac.connect(&agent);
    let started = tools
        .ok(
            "start_session",
            json!({
                "project_id": project(),
                "goal": "Dark mode",
                "prompt": "Build it.",
                "provider": scripted(),
            }),
        )
        .await;
    assert_eq!(started["host_id"], "linux", "{started}");
    let big = SessionId::new(started["session_id"].as_str().unwrap());
    assert_eq!(linux.head(&big).await.personal_agent, None);
}
