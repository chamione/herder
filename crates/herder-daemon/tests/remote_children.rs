//! Children on other machines (`docs/specs/scheduled-jobs.md`, Agents place their own work):
//! a hub, a Linux daemon and a macOS daemon, each with the fake echo provider and a clone of
//! one project whose `origin` is a bare repository they share. A primary on the Linux daemon
//! spawns a child that needs macOS: the hub places it on the macOS daemon, from a checkpoint
//! of the primary's worktree, and `wait_for`, `status`, `answer`, `escalate` and `send` work
//! on it through the hub. A spawn no machine can take is refused with a reason the agent can
//! act on, and one this machine meets runs here.

use std::net::SocketAddr;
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
use herder_daemon::hub::{HubStore, LIVENESS_TIMEOUT, Replicator, Server, WakeOnEvent};
use herder_daemon::mcp;
use herder_daemon::session::hub_work::{HubWork, Platform};
use herder_daemon::session::{
    AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup, ulid_turn_ids,
};
use herder_daemon::worktree::{Worktrees, checkpoint};
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, Event, EventBody, HostId, Item, ItemBody, ItemId,
    PermissionMode, Project, ProjectId, Provider, QuestionId, Role, SessionId, SessionStatus,
    TurnId, UserId,
};
use herder_store::Store;
use herder_tasktools::CallToolResult;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A provider whose agent answers every prompt `Done: <prompt>`, and on `Ask.` asks a
/// question with choices A and B, answering it `Answered: <answer>`.
struct Echo;

impl Adapter for Echo {
    fn start(&self, _request: StartRequest) -> StartFuture {
        Box::pin(async move {
            let (commands, mut received) = mpsc::unbounded_channel();
            let (events, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let reply = |turn_id: TurnId, text: String| {
                    let item = Item {
                        agent_message: None,
                        follow_up: None,
                        parent_call_id: None,
                        id: ItemId::new(format!("item-{turn_id}")),
                        turn_id: turn_id.clone(),
                        body: ItemBody::AssistantMessage { text },
                    };
                    [
                        AdapterEvent::ItemCompleted { item },
                        AdapterEvent::TurnCompleted {
                            turn_id,
                            usage: None,
                        },
                    ]
                };
                let mut blocked = None;
                let mut asked = 0;
                while let Some(command) = received.recv().await {
                    let mut out = Vec::new();
                    match command {
                        AdapterCommand::SendPrompt { turn_id, text, .. } => {
                            out.push(AdapterEvent::TurnStarted {
                                turn_id: turn_id.clone(),
                            });
                            if text == "Ask." {
                                asked += 1;
                                out.push(AdapterEvent::QuestionAsked {
                                    question_id: QuestionId::new(format!("question-{asked}")),
                                    turn_id: turn_id.clone(),
                                    text: "A or B?".into(),
                                    choices: vec!["A".into(), "B".into()],
                                    multi_select: false,
                                });
                                blocked = Some(turn_id);
                            } else {
                                out.extend(reply(turn_id, format!("Done: {text}")));
                            }
                        }
                        AdapterCommand::AnswerQuestion { answer, .. } => {
                            if let Some(turn_id) = blocked.take() {
                                let answer = serde_json::to_string(&answer).unwrap();
                                out.extend(reply(turn_id, format!("Answered: {answer}")));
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

/// A bare repository at `dir/origin.git` with one commit on `main`.
fn origin(dir: &Path) -> PathBuf {
    let seed = dir.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(seed.join("README.md"), "app\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "--quiet", "-m", "init"]);
    let origin = dir.join("origin.git");
    git(
        dir,
        &[
            "clone",
            "--quiet",
            "--bare",
            seed.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    origin
}

struct Hub {
    addr: SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    client: HubClient,
}

impl Hub {
    /// A hub on `dir`, with alice its owner.
    async fn start(dir: &Path) -> Self {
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

    /// Turns the Scheduled jobs integration on, with `hosts` ticked to run its work.
    async fn enable(&self, hosts: &[&str]) {
        let command = CommandBody::SetScheduledJobs {
            enabled: true,
            hosts: hosts.iter().map(|host| HostId::new(*host)).collect(),
        };
        let result = self.client.send(HostId::new("hub"), command).await.unwrap();
        assert!(
            matches!(result, CommandResult::ScheduledJobs { .. }),
            "{result:?}"
        );
    }

    /// Waits until the hub lists `hosts` online.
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

struct Quiet;

impl EventSink for Quiet {
    fn event(&self, _: &Event) {}
    fn snapshot(&self, _: &SessionId, _: &Item) {}
    fn delta(&self, _: &SessionId, _: &ItemId, _: &str) {}
    fn sessions_changed(&self, _: &[herder_protocol::SessionHead]) {}
    fn accounts_changed(&self, _: &[herder_protocol::Account]) {}
}

/// A host daemon of alice's on `platform`: the echo provider on one account, a clone of the
/// project from `origin`, checkpoints, the task tools over MCP, its hub work as `work` says,
/// and a replicator.
struct Daemon {
    sessions: SessionManager,
    data_dir: PathBuf,
    owner: UserId,
    shutdown: CancellationToken,
}

impl Daemon {
    async fn start(
        dir: &Path,
        host: &str,
        platform: Platform,
        work: HubWorkConfig,
        origin: &Path,
        hub: HubConfig,
    ) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let repo = dir.join("app");
        git(
            dir,
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        );
        let auth = Arc::new(Auth::open(dir).unwrap());
        authenticator::enroll_known(&auth, "alice", Role::Owner, &format!("fp-alice-{host}"));
        let owner = auth.owner().unwrap();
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
        let sink = Arc::new(WakeOnEvent {
            next: Arc::new(Quiet) as Arc<dyn EventSink>,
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
            .checkpoint_turns(checkpoint::Config {
                dir: dir.join("checkpoints"),
                keep: checkpoint::KEEP,
                push_timeout: TIMEOUT,
            })
            .unwrap();
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        sessions
            .serve_mcp(mcp::Config {
                data_dir: data_dir.clone(),
                herder: PathBuf::from("/opt/herder"),
            })
            .unwrap();
        sessions
            .run_hub_work(Arc::new(HubWork::on(
                auth,
                dir.join("daemon.toml"),
                work,
                platform,
            )))
            .unwrap();
        let replicator = Replicator {
            hub,
            device: Replicator::device_key(dir).unwrap(),
            host: Host {
                id: HostId::new(host),
                name: host.to_owned(),
            },
            sessions: sessions.clone(),
            changed,
            secrets: Arc::default(),
            commands: Arc::default(),
            relayed: Arc::default(),
            route: HubRoute::new(dir.to_owned(), None),
        };
        tokio::spawn(replicator.run(shutdown.clone()));
        Self {
            sessions,
            data_dir,
            owner,
            shutdown,
        }
    }

    /// A primary session on the project whose CLI has started, so it holds an MCP token.
    async fn primary(&self) -> SessionId {
        let create = CommandBody::CreateSession {
            repo: None,
            project_id: Some(project()),
            branch: None,
            account_id: None,
            provider: Some(echo()),
            model: None,
            permission_mode: Some(PermissionMode::FullAccess),
            failover_pin: None,
            chat: false,
        };
        let CommandResult::SessionCreated { session_id } = self
            .sessions
            .handle(self.owner.clone(), create)
            .await
            .unwrap()
        else {
            panic!("expected a created session");
        };
        let prompt = CommandBody::SendPrompt {
            session_id: session_id.clone(),
            text: "Plan.".into(),
            images: Vec::new(),
            files: Vec::new(),
        };
        self.sessions
            .handle(self.owner.clone(), prompt)
            .await
            .unwrap();
        self.until(&session_id, |body| {
            matches!(body, EventBody::TurnCompleted { .. })
        })
        .await;
        session_id
    }

    async fn journal(&self, session_id: &SessionId) -> Vec<Event> {
        self.sessions.read_since(session_id, 0, 1000).await.unwrap()
    }

    async fn until(&self, session_id: &SessionId, matching: fn(&EventBody) -> bool) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if self
                .journal(session_id)
                .await
                .iter()
                .any(|event| matching(&event.body))
            {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn sessions(&self) -> Vec<SessionId> {
        self.sessions
            .sessions()
            .await
            .unwrap()
            .into_iter()
            .map(|head| head.session_id)
            .collect()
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

fn linux() -> Platform {
    Platform {
        os: "linux".into(),
        arch: "x86_64".into(),
        xcode: false,
    }
}

fn macos() -> Platform {
    Platform {
        os: "macos".into(),
        arch: "aarch64".into(),
        xcode: true,
    }
}

/// Takes work in full access.
fn on() -> HubWorkConfig {
    HubWorkConfig::default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_that_needs_macos_runs_on_the_mac_and_works_with_every_task_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = origin(tmp.path());
    let hub = Hub::start(&tmp.path().join("hub")).await;
    let devbox = Daemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        linux(),
        on(),
        &origin,
        hub.host_config("devbox"),
    )
    .await;
    let capped = HubWorkConfig {
        max_permission: PermissionMode::AutoEdit,
    };
    let mac = Daemon::start(
        &tmp.path().join("mac"),
        "mac",
        macos(),
        capped,
        &origin,
        hub.host_config("mac"),
    )
    .await;
    hub.online(&["devbox", "mac"]).await;
    hub.enable(&["devbox", "mac"]).await;

    let primary = devbox.primary().await;
    // Work not committed yet goes to the child with the checkpoint.
    let worktree = match &devbox.journal(&primary).await[0].body {
        EventBody::SessionCreated { worktree, .. } => PathBuf::from(worktree),
        other => panic!("expected session_created, got {other:?}"),
    };
    std::fs::write(worktree.join("notes.md"), "the plan\n").unwrap();
    let mut tools = devbox.connect(&primary);
    let spawned = tools
        .ok(
            "spawn",
            json!({ "task": "Build the Mac app", "prompt": "Ask.", "needs": ["macos"] }),
        )
        .await;
    let child = SessionId::new(spawned["child"].as_str().unwrap());
    assert!(spawned["branch"].is_string(), "{spawned}");

    // The child is the Mac's session, named after its parent on the Linux machine.
    assert!(mac.sessions().await.contains(&child));
    assert!(!devbox.sessions().await.contains(&child));
    let created = mac.journal(&child).await;
    let EventBody::SessionCreated {
        parent,
        parent_host,
        permission_mode,
        worktree: child_worktree,
        ..
    } = &created[0].body
    else {
        panic!("expected session_created");
    };
    assert_eq!(parent.as_ref(), Some(&primary));
    assert_eq!(parent_host.as_ref(), Some(&HostId::new("devbox")));
    assert_eq!(
        *permission_mode,
        PermissionMode::AutoEdit,
        "the primary's full access, capped by the Mac"
    );
    assert_eq!(
        std::fs::read_to_string(Path::new(child_worktree).join("notes.md")).unwrap(),
        "the plan\n",
        "the child starts from the primary's worktree"
    );
    let spawned_here = devbox.journal(&primary).await.into_iter().any(|event| {
        matches!(
            event.body,
            EventBody::ChildSpawned { child_session_id, host_id: Some(host), .. }
                if child_session_id == child && host.as_str() == "mac"
        )
    });
    assert!(spawned_here, "the primary's journal names the child's host");

    // Its question reaches the primary through the hub, and the answer goes back.
    let waited = tools
        .ok("wait_for", json!({ "child": child, "timeout_secs": 30 }))
        .await;
    assert_eq!(waited["kind"], "request", "{waited}");
    let question = waited["request"]["question_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = tools.ok("status", json!({})).await;
    let listed = &status["children"][0];
    assert_eq!(listed["child"], child.as_str());
    assert_eq!(listed["task"], "Build the Mac app");
    assert_eq!(
        listed["open_questions"][0]["question_id"],
        question.as_str()
    );
    tools
        .ok(
            "answer",
            json!({ "child": child, "question_id": question, "choice": 1 }),
        )
        .await;
    let report = tools
        .ok("wait_for", json!({ "child": child, "timeout_secs": 30 }))
        .await;
    assert_eq!(report["kind"], "report", "{report}");
    assert!(
        report["summary"].as_str().unwrap().starts_with("Answered:"),
        "{report}"
    );
    devbox
        .until(&primary, |body| {
            matches!(body, EventBody::ChildReported { .. })
        })
        .await;

    // A follow-up runs on the Mac and reports back.
    let sent = tools
        .ok("send", json!({ "child": child, "text": "Build it." }))
        .await;
    assert_eq!(sent["queued"], false);
    let report = tools
        .ok("wait_for", json!({ "child": child, "timeout_secs": 30 }))
        .await;
    assert_eq!(report["summary"], "Done: Build it.", "{report}");

    // A question the primary hands to the user leaves its queue, and the Mac's journal says
    // so.
    tools
        .ok("send", json!({ "child": child, "text": "Ask." }))
        .await;
    let waited = tools
        .ok("wait_for", json!({ "child": child, "timeout_secs": 30 }))
        .await;
    let question = waited["request"]["question_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tools
        .ok(
            "escalate",
            json!({ "child": child, "question_id": question, "note": "Your call." }),
        )
        .await;
    mac.until(&child, |body| {
        matches!(body, EventBody::QuestionEscalated { .. })
    })
    .await;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let status = tools.ok("status", json!({ "children": [child] })).await;
        let child_status = &status["children"][0];
        if child_status["open_questions"]
            .as_array()
            .unwrap()
            .is_empty()
        {
            assert_eq!(child_status["last_report"], "Done: Build it.");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{status}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let answered = tools
        .fails(
            "answer",
            json!({ "child": child, "question_id": question, "choice": 0 }),
        )
        .await;
    assert_eq!(answered["code"], "not_allowed", "{answered}");
    assert_eq!(
        mac.sessions
            .sessions()
            .await
            .unwrap()
            .into_iter()
            .find(|head| head.session_id == child)
            .unwrap()
            .status,
        SessionStatus::NeedsYou,
        "the escalated question waits for the user on the Mac"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_no_machine_can_take_is_refused_with_a_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = origin(tmp.path());
    let hub = Hub::start(&tmp.path().join("hub")).await;
    let devbox = Daemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        linux(),
        on(),
        &origin,
        hub.host_config("devbox"),
    )
    .await;
    let mac = Daemon::start(
        &tmp.path().join("mac"),
        "mac",
        macos(),
        on(),
        &origin,
        hub.host_config("mac"),
    )
    .await;
    hub.online(&["devbox", "mac"]).await;
    let primary = devbox.primary().await;
    let mut tools = devbox.connect(&primary);
    let spawn = json!({ "task": "Build the Mac app", "prompt": "Go.", "needs": ["macos"] });

    // While Scheduled jobs is off, the hub places no child.
    let refused = tools.fails("spawn", spawn.clone()).await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");
    let message = refused["message"].as_str().unwrap();
    assert!(
        message.contains("Scheduled jobs is off on this hub"),
        "{message}"
    );

    // On, but the only Mac is not ticked.
    hub.enable(&["devbox"]).await;
    let refused = tools.fails("spawn", spawn).await;
    assert_eq!(refused["code"], "not_allowed", "{refused}");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("ticked"), "{message}");
    assert!(message.contains("macos"), "{message}");
    assert!(mac.sessions().await.is_empty());

    // What this machine meets runs here, as any child.
    let here = tools
        .ok(
            "spawn",
            json!({ "task": "Run the Linux tests", "prompt": "Go.", "needs": ["linux"] }),
        )
        .await;
    let child = SessionId::new(here["child"].as_str().unwrap());
    assert!(devbox.sessions().await.contains(&child));
    let report = tools
        .ok("wait_for", json!({ "child": child, "timeout_secs": 30 }))
        .await;
    assert_eq!(report["summary"], "Done: Go.", "{report}");
}
