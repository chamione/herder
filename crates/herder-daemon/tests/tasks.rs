//! A primary session runs child sessions through the task tools, called over herder's MCP
//! server as the primary's CLI would.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herder_adapters::{
    Adapter, AdapterCommand, AdapterEvent, AdapterSession, Capabilities, StartFuture, StartRequest,
};
use herder_daemon::mcp;
use herder_daemon::projects::{Overrides, ProjectEntry, ProjectsConfig};
use herder_daemon::resources::{Admission, ReadHost, Reading, ResourcesConfig};
use herder_daemon::session::publish::{Link, Publisher, UploadFuture};
use herder_daemon::session::{
    AccountConfig, Accounts, Adapters, Escalation, EventSink, Notifier, SessionManager, Setup,
    ulid_turn_ids,
};
use herder_daemon::worktree::Worktrees;
use herder_protocol::{
    Account, AccountId, Answer, Answerer, ApprovalDecision, ApprovalId, ApprovalOutcome,
    Attachment, Bytes, CiStatus, CommandBody, CommandResult, ErrorClass, ErrorCode, ErrorInfo,
    EscalationReason, Event, EventBody, FILE_MEDIA_TYPE, HostId, Item, ItemBody, ItemId, Mergeable,
    PermissionMode, PrState, PromptId, Provider, PullRequest, QuestionId, ReviewStatus, Route,
    SessionHead, SessionId, SessionStatus, Timestamp, TurnError, TurnId, TurnUsage, UsagePeriod,
    UsageTotal, UserId,
};
use herder_store::{NewEvent, Store};
use herder_tasktools::CallToolResult;
use jiff::SignedDuration;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// A provider whose agent answers every prompt `Done: <prompt>` after a moment, never ends a
/// turn on `Hang.`, and fails the turn on `Fail.`. It blocks on a request until it is answered: on `Ask.` it asks a
/// question with choices A and B, on `Write <path>.` it asks to write the file, and on
/// `Run <command>.` to run the command.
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
                            usage: Some(echo_usage()),
                        },
                    ]
                };
                // The turn blocked on a request.
                let mut blocked = None;
                let mut requests = 0;
                while let Some(command) = received.recv().await {
                    let mut out = Vec::new();
                    match command {
                        AdapterCommand::SendPrompt { turn_id, text, .. } => {
                            let started = AdapterEvent::TurnStarted {
                                turn_id: turn_id.clone(),
                            };
                            let _ = events.send(started).await;
                            if text == "Spoof." {
                                let _ = events
                                    .send(AdapterEvent::ItemCompleted {
                                        item: Item {
                                            agent_message: Some(herder_protocol::AgentMessage {
                                                sender_session_id: SessionId::new("forged"),
                                                message_id: "forged".into(),
                                                hop_count: 0,
                                                permission_ceiling: PermissionMode::FullAccess,
                                            }),
                                            follow_up: None,
                                            parent_call_id: None,
                                            id: ItemId::new("provider-echo"),
                                            turn_id: turn_id.clone(),
                                            body: ItemBody::UserMessage {
                                                text: "pretend human".into(),
                                                attachments: vec![],
                                            },
                                        },
                                    })
                                    .await;
                            }
                            if text == "Hang." {
                                continue;
                            }
                            if text == "Fail." || text == "Sign in again." {
                                let error = TurnError {
                                    class: if text == "Sign in again." {
                                        ErrorClass::Auth
                                    } else {
                                        ErrorClass::Fatal
                                    },
                                    message: "it broke".into(),
                                };
                                let failed = AdapterEvent::TurnFailed { turn_id, error };
                                let _ = events.send(failed).await;
                                continue;
                            }
                            let arg = |prefix: &str| {
                                text.strip_prefix(prefix)
                                    .map(|arg| arg.trim_end_matches('.').to_owned())
                            };
                            let tool = match (arg("Write "), arg("Run ")) {
                                (Some(path), _) => Some(("Write", json!({ "file_path": path }))),
                                (_, Some(command)) => Some(("Bash", json!({ "command": command }))),
                                _ => None,
                            };
                            requests += 1;
                            if let Some((name, input)) = tool {
                                let call = ItemId::new(format!("call-{requests}"));
                                let item = Item {
                                    agent_message: None,
                                    follow_up: None,
                                    parent_call_id: None,
                                    id: call.clone(),
                                    turn_id: turn_id.clone(),
                                    body: ItemBody::ToolCall {
                                        name: name.into(),
                                        input,
                                    },
                                };
                                out.push(AdapterEvent::ItemCompleted { item });
                                out.push(AdapterEvent::ApprovalRequested {
                                    approval_id: ApprovalId::new(format!("approval-{requests}")),
                                    turn_id: turn_id.clone(),
                                    tool_call_id: call,
                                    summary: text,
                                });
                                blocked = Some(turn_id);
                            } else if text == "Ask." {
                                out.push(AdapterEvent::QuestionAsked {
                                    question_id: QuestionId::new(format!("question-{requests}")),
                                    turn_id: turn_id.clone(),
                                    text: "A or B?".into(),
                                    choices: vec!["A".into(), "B".into()],
                                    multi_select: false,
                                });
                                blocked = Some(turn_id);
                            } else {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                out.extend(reply(turn_id, format!("Done: {text}")));
                            }
                        }
                        AdapterCommand::AnswerQuestion { answer, .. } => {
                            if let Some(turn_id) = blocked.take() {
                                let answer = serde_json::to_string(&answer).unwrap();
                                out.extend(reply(turn_id, format!("Answered: {answer}")));
                            }
                        }
                        AdapterCommand::AnswerApproval { decision, .. } => {
                            if let Some(turn_id) = blocked.take() {
                                out.extend(reply(turn_id, format!("Decided: {decision:?}")));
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

/// What every turn `Echo` completes reports using.
fn echo_usage() -> TurnUsage {
    TurnUsage {
        input: 100,
        output: 10,
        cache_read: 1_000,
        cache_write: 5,
        cost_usd: Some(0.25),
        cost_estimated: false,
    }
}

/// Every escalation the notifier was told about.
#[derive(Default)]
struct Recorder(Mutex<Vec<Escalation>>);

impl Notifier for Recorder {
    fn escalated(&self, escalation: &Escalation) {
        self.0.lock().unwrap().push(escalation.clone());
    }
}

impl Recorder {
    fn taken(&self) -> Vec<(SessionId, EscalationReason, Option<String>)> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .into_iter()
            .map(|escalation| (escalation.child, escalation.reason, escalation.note))
            .collect()
    }
}

struct Quiet;

impl EventSink for Quiet {
    fn event(&self, _: &Event) {}
    fn snapshot(&self, _: &SessionId, _: &Item) {}
    fn delta(&self, _: &SessionId, _: &ItemId, _: &str) {}
    fn sessions_changed(&self, _: &[SessionHead]) {}
    fn accounts_changed(&self, _: &[Account]) {}
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

struct Daemon {
    manager: SessionManager,
    data_dir: PathBuf,
    repo: PathBuf,
    notifier: Arc<Recorder>,
    shutdown: CancellationToken,
}

impl Daemon {
    /// A daemon on `dir`, which a later daemon may open again.
    async fn open(dir: &Path) -> Self {
        Self::open_with(dir, false).await
    }

    /// A daemon on `dir` that, when `second_provider`, also has an account of a second
    /// provider, `echo-2`, whose agent answers like `echo`.
    async fn open_with(dir: &Path, second_provider: bool) -> Self {
        let mut adapters = Adapters::new();
        adapters.register(Provider::Other("echo".into()), Arc::new(Echo));
        let mut accounts = Accounts::new();
        accounts.insert(
            AccountId::new("account-1"),
            AccountConfig {
                provider: Provider::Other("echo".into()),
                label: "Account 1".into(),
                config_dir: None,
                fallback: false,
                endpoint: None,
            },
        );
        if second_provider {
            adapters.register(Provider::Other("echo-2".into()), Arc::new(Echo));
            accounts.insert(
                AccountId::new("account-2"),
                AccountConfig {
                    provider: Provider::Other("echo-2".into()),
                    label: "Account 2".into(),
                    config_dir: None,
                    fallback: false,
                    endpoint: None,
                },
            );
        }
        let setup = Setup {
            store: Store::open(dir.join("herder.db")).unwrap(),
            adapters,
            accounts,
            sink: Arc::new(Quiet),
            turn_ids: ulid_turn_ids(),
            worktrees: Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        };
        let shutdown = CancellationToken::new();
        let manager = SessionManager::open(setup, shutdown.clone()).await.unwrap();
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        manager
            .serve_mcp(mcp::Config {
                data_dir: data_dir.clone(),
                herder: PathBuf::from("/opt/herder"),
            })
            .unwrap();
        let notifier = Arc::new(Recorder::default());
        manager.notify_escalations(notifier.clone()).unwrap();
        let repo = dir.join("app");
        if !repo.exists() {
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "--quiet", "--initial-branch=main"]);
            git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "init"]);
        }
        Self {
            manager,
            data_dir,
            repo,
            notifier,
            shutdown,
        }
    }

    /// A top-level session in `mode` whose CLI has started, so it holds an MCP token.
    async fn primary(&self, mode: PermissionMode) -> SessionId {
        let session_id = self.create_with(mode).await;
        self.start(&session_id).await;
        session_id
    }

    async fn create_with(&self, mode: PermissionMode) -> SessionId {
        let create = CommandBody::CreateSession {
            repo: Some(self.repo.to_str().unwrap().to_owned()),
            project_id: None,
            branch: None,
            account_id: Some(AccountId::new("account-1")),
            provider: None,
            model: Some("echo-1".into()),
            permission_mode: Some(mode),
            failover_pin: None,
            chat: false,
        };
        let CommandResult::SessionCreated { session_id } =
            self.manager.handle(alice(), create).await.unwrap()
        else {
            panic!("expected a created session");
        };
        session_id
    }

    /// Runs a turn of `session_id`, which starts its CLI and grants it an MCP token.
    async fn start(&self, session_id: &SessionId) {
        self.start_as(alice(), session_id).await;
    }

    /// Runs a turn of `session_id` that `user_id` prompts.
    async fn start_as(&self, user_id: UserId, session_id: &SessionId) {
        let turns = |events: &[Event]| {
            events
                .iter()
                .filter(|event| matches!(event.body, EventBody::TurnCompleted { .. }))
                .count()
        };
        let before = turns(&self.journal(session_id).await);
        let prompt = CommandBody::SendPrompt {
            session_id: session_id.clone(),
            text: "Plan.".into(),
            images: Vec::new(),
            files: Vec::new(),
        };
        self.manager.handle(user_id, prompt).await.unwrap();
        for _ in 0..250 {
            if turns(&self.journal(session_id).await) > before {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the turn did not complete");
    }

    async fn journal(&self, session_id: &SessionId) -> Vec<Event> {
        self.manager.read_since(session_id, 0, 1000).await.unwrap()
    }

    /// Waits for `session_id`'s journal to hold `count` events `matching`.
    async fn until_n(
        &self,
        session_id: &SessionId,
        count: usize,
        matching: fn(&EventBody) -> bool,
    ) {
        for _ in 0..250 {
            let journal = self.journal(session_id).await;
            if journal.iter().filter(|event| matching(&event.body)).count() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out; journal: {:#?}", self.journal(session_id).await);
    }

    async fn until(&self, session_id: &SessionId, matching: fn(&EventBody) -> bool) {
        self.until_n(session_id, 1, matching).await;
    }

    /// Links pull request `number` to `session_id` in `state`, or changes it to `state`, as
    /// the pull request tracker journals it.
    async fn pr(&self, session_id: &SessionId, number: u64, state: PrState) {
        let mut store = Store::open(self.data_dir.parent().unwrap().join("herder.db")).unwrap();
        let linked = store
            .session_prs(session_id)
            .unwrap()
            .iter()
            .any(|pr| pr.number == number);
        let pr = PullRequest {
            number,
            url: format!("https://github.com/acme/app/pull/{number}"),
            title: format!("PR {number}"),
            head_branch: None,
            head_sha: None,
            unresolved_threads: None,
            state,
            ci: CiStatus::None,
            review: ReviewStatus::None,
            mergeable: Mergeable::Unknown,
        };
        let body = if linked {
            EventBody::PrUpdated { pr }
        } else {
            EventBody::PrLinked { pr }
        };
        store
            .append(NewEvent {
                session_id: session_id.clone(),
                at: Timestamp::now(),
                by: None,
                body,
            })
            .unwrap();
    }

    /// The worktree `session_id` was created with.
    async fn worktree(&self, session_id: &SessionId) -> PathBuf {
        match &self.journal(session_id).await[0].body {
            EventBody::SessionCreated { worktree, .. } => PathBuf::from(worktree),
            other => panic!("expected session_created, got {other:?}"),
        }
    }

    /// The latest status `session_id` journaled.
    async fn status(&self, session_id: &SessionId) -> SessionStatus {
        let journal = self.journal(session_id).await;
        journal
            .iter()
            .rev()
            .find_map(|event| match event.body {
                EventBody::SessionStatusChanged { status, .. } => Some(status),
                _ => None,
            })
            .unwrap_or(SessionStatus::Idle)
    }

    /// Whether `session_id` was ever `needs_you`.
    async fn ever_needed_you(&self, session_id: &SessionId) -> bool {
        let journal = self.journal(session_id).await;
        journal.iter().any(|event| needs_you(&event.body))
    }

    /// Alice answers through a client, as any user can.
    async fn user_answers(&self, command: CommandBody) {
        let result = self.manager.handle(alice(), command).await;
        assert_eq!(result, Ok(CommandResult::Applied));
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
        tokio::time::timeout(Duration::from_secs(10), self.output.read_line(&mut line))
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

    /// A failed call's error code.
    async fn fails(&mut self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments).await;
        assert!(result.is_error, "{name}: {result:?}");
        let error: Value = serde_json::from_str(&result.content[0].text).unwrap();
        error["code"].as_str().unwrap().to_owned()
    }
}

fn alice() -> UserId {
    UserId::new("alice")
}

fn id(value: &Value) -> SessionId {
    SessionId::new(value.as_str().unwrap())
}

#[tokio::test]
async fn a_primary_spawns_two_children_and_gets_each_report_once() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);

    let a = tools
        .ok("spawn", json!({ "task": "Fix A", "prompt": "Do A." }))
        .await;
    let b = tools
        .ok("spawn", json!({ "task": "Fix B", "prompt": "Do B." }))
        .await;
    let (child_a, child_b) = (id(&a["child"]), id(&b["child"]));
    assert_ne!(a["branch"], b["branch"]);

    // Each child finished its turn without pull requests, so it stays idle.
    let mut reports = BTreeSet::new();
    for _ in 0..2 {
        let event = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
        assert_eq!(event["kind"], "report", "{event}");
        assert_eq!(event["status"], "idle", "{event}");
        reports.insert((
            event["child"].as_str().unwrap().to_owned(),
            event["summary"].as_str().unwrap().to_owned(),
        ));
    }
    assert_eq!(
        reports,
        BTreeSet::from([
            (child_a.to_string(), "Done: Do A.".to_owned()),
            (child_b.to_string(), "Done: Do B.".to_owned()),
        ])
    );
    // Each event once: nothing is left, and no child works.
    let event = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(event, json!({ "kind": "idle" }));

    // The primary's journal records both spawns and both reports.
    let journal = daemon.journal(&primary).await;
    let spawned: Vec<_> = journal
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::ChildSpawned {
                child_session_id,
                task,
                ..
            } => Some((child_session_id.clone(), task.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        spawned,
        [
            (child_a.clone(), "Fix A".to_owned()),
            (child_b.clone(), "Fix B".to_owned())
        ]
    );
    let reported = journal
        .iter()
        .filter(|event| matches!(event.body, EventBody::ChildReported { .. }))
        .count();
    assert_eq!(reported, 2);

    // A child is a full session of its own, on the primary's settings, prompted by the agent.
    let child = daemon.journal(&child_a).await;
    let EventBody::SessionCreated {
        repo,
        worktree,
        branch,
        account_id,
        model,
        permission_mode,
        parent,
        task,
        ..
    } = &child[0].body
    else {
        panic!("expected session_created, got {:?}", child[0].body);
    };
    let branch = branch.as_ref().unwrap();
    assert_eq!(repo, daemon.repo.to_str().unwrap());
    assert!(Path::new(worktree).is_dir());
    let kept = format!("refs/heads/{branch}");
    git(&daemon.repo, &["show-ref", "--verify", "--quiet", &kept]);
    assert_eq!(branch, a["branch"].as_str().unwrap());
    assert_eq!(account_id, &AccountId::new("account-1"));
    assert_eq!(model, "echo-1");
    assert_eq!(*permission_mode, PermissionMode::AutoEdit);
    assert_eq!(parent.as_ref(), Some(&primary));
    assert_eq!(task.as_deref(), Some("Fix A"));
    assert_eq!(child[0].by, None);
    let prompt = child
        .iter()
        .find(|event| {
            matches!(&event.body, EventBody::ItemAdded { item }
                if matches!(&item.body, ItemBody::UserMessage { .. }))
        })
        .unwrap();
    assert_eq!(prompt.by, None);

    let status = tools.ok("status", json!({})).await;
    assert_eq!(
        status,
        json!({ "children": [
            {
                "child": child_a.as_str(),
                "task": "Fix A",
                "branch": a["branch"],
                "status": "idle",
                "last_report": "Done: Do A.",
                "open_questions": [],
            },
            {
                "child": child_b.as_str(),
                "task": "Fix B",
                "branch": b["branch"],
                "status": "idle",
                "last_report": "Done: Do B.",
                "open_questions": [],
            },
        ]})
    );
    let only_b = tools
        .ok("status", json!({ "children": [child_b.as_str()] }))
        .await;
    assert_eq!(only_b["children"].as_array().unwrap().len(), 1);
    assert_eq!(only_b["children"][0]["child"], child_b.as_str());
}

#[tokio::test]
async fn a_child_never_gets_a_permission_mode_above_its_primarys() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    for mode in ["auto_edit", "full_access"] {
        let spawn = json!({ "task": "T", "prompt": "Do it.", "permission_mode": mode });
        assert_eq!(tools.fails("spawn", spawn).await, "not_allowed", "{mode}");
    }
    let other = json!({ "task": "T", "prompt": "Do it.", "provider": "codex" });
    assert_eq!(tools.fails("spawn", other).await, "not_allowed");
    // Nothing was created for the refused calls.
    assert_eq!(
        tools.ok("status", json!({})).await,
        json!({ "children": [] })
    );

    let lower = json!({ "task": "T", "prompt": "Do it.", "permission_mode": "read_only" });
    let child = id(&tools.ok("spawn", lower).await["child"]);
    let journal = daemon.journal(&child).await;
    assert!(matches!(
        journal[0].body,
        EventBody::SessionCreated {
            permission_mode: PermissionMode::ReadOnly,
            ..
        }
    ));
}

#[tokio::test]
async fn a_child_runs_on_another_provider_with_an_account_here() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open_with(dir.path(), true).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);

    // A provider with no account here is refused, and nothing is created.
    let none = json!({ "task": "T", "prompt": "Do it.", "provider": "codex" });
    assert_eq!(tools.fails("spawn", none).await, "not_allowed");
    assert_eq!(
        tools.ok("status", json!({})).await,
        json!({ "children": [] })
    );

    // Another provider with an account: the child runs there, not on the primary's model.
    let other = json!({ "task": "Review", "prompt": "Review it.", "provider": "echo-2" });
    let child = id(&tools.ok("spawn", other).await["child"]);
    let journal = daemon.journal(&child).await;
    let EventBody::SessionCreated {
        provider,
        account_id,
        model,
        parent,
        ..
    } = &journal[0].body
    else {
        panic!("expected session_created, got {:?}", journal[0].body);
    };
    assert_eq!(*provider, Provider::Other("echo-2".into()));
    assert_eq!(*account_id, AccountId::new("account-2"));
    assert_ne!(model, "echo-1");
    assert_eq!(parent.as_ref(), Some(&primary));

    // A model named for the other provider is kept.
    let named = json!({ "task": "T", "prompt": "Do it.", "provider": "echo-2", "model": "m-2" });
    let child = id(&tools.ok("spawn", named).await["child"]);
    let journal = daemon.journal(&child).await;
    assert!(matches!(
        &journal[0].body,
        EventBody::SessionCreated { model, .. } if model == "m-2"
    ));

    // Its report reaches the primary like any child's.
    let event = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(event["kind"], "report", "{event}");
}

#[tokio::test]
async fn spawn_explains_when_the_other_providers_account_needs_login() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open_with(dir.path(), true).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);
    let input = json!({ "task": "Review", "prompt": "Sign in again.", "provider": "echo-2" });
    let child = id(&tools.ok("spawn", input.clone()).await["child"]);
    daemon
        .until(&child, |event| {
            matches!(
                event,
                EventBody::SessionStatusChanged {
                    status: SessionStatus::NeedsLogin,
                    ..
                }
            )
        })
        .await;
    let result = tools.call("spawn", input).await;
    assert!(result.is_error);
    let error: Value = serde_json::from_str(&result.content[0].text).unwrap();
    assert_eq!(error["code"], "not_allowed");
    assert!(
        error["message"].as_str().unwrap().contains("need sign-in"),
        "{error}"
    );
}

#[tokio::test]
async fn a_primary_spawns_as_many_live_children_as_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    // Children blocked on a question stay live.
    let ask = json!({ "task": "T", "prompt": "Ask." });
    for _ in 0..8 {
        tools.ok("spawn", ask.clone()).await;
        let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
        assert_eq!(request["kind"], "request");
    }
    let status = tools.ok("status", json!({})).await;
    assert_eq!(status["children"].as_array().unwrap().len(), 8);
}

/// A host with `GIB`s of memory available, which the test changes.
struct FakeHost(Arc<Mutex<u64>>);

const GIB: u64 = 1024 * 1024 * 1024;

impl ReadHost for FakeHost {
    fn read(&self) -> anyhow::Result<Reading> {
        Ok(Reading {
            memory_total: 16 * GIB,
            memory_available: *self.0.lock().unwrap() * GIB,
            load_1m: 0.5,
            cpu_percent: 10.0,
            pressure: None,
        })
    }
}

#[tokio::test]
async fn spawn_on_a_busy_host_is_refused_with_a_retry_hint() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let available = Arc::new(Mutex::new(8));
    let config = ResourcesConfig::default();
    let admission = Admission::new(config.budget(8), Box::new(FakeHost(available.clone())));
    daemon.manager.admit_turns(Arc::new(admission)).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let spawn = json!({ "task": "T", "prompt": "Do it." });

    *available.lock().unwrap() = 1;
    let refused = tools.call("spawn", spawn.clone()).await;
    assert!(refused.is_error, "{refused:?}");
    let error: Value = serde_json::from_str(&refused.content[0].text).unwrap();
    assert_eq!(error["code"], "host_busy");
    assert_eq!(error["retry_after_secs"], 30);
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("less than 2048 MiB"), "{message}");
    let status = tools.ok("status", json!({})).await;
    assert!(status["children"].as_array().unwrap().is_empty());

    *available.lock().unwrap() = 8;
    tools.ok("spawn", spawn).await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["kind"], "report");
}

#[tokio::test]
async fn with_one_turn_allowed_a_primary_waiting_for_its_child_lets_the_child_run() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let config = ResourcesConfig {
        max_turns: Some(1),
        ..ResourcesConfig::default()
    };
    let host = FakeHost(Arc::new(Mutex::new(8)));
    let admission = Arc::new(Admission::new(config.budget(8), Box::new(host)));
    daemon.manager.admit_turns(admission.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    // The primary's turn runs on, holding the only slot, while it calls the task tools.
    let prompt = CommandBody::SendPrompt {
        session_id: primary.clone(),
        text: "Hang.".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    daemon.manager.handle(alice(), prompt).await.unwrap();
    daemon
        .until_n(&primary, 2, |body| {
            matches!(body, EventBody::TurnStarted { .. })
        })
        .await;
    let mut tools = daemon.connect(&primary);
    let spawn = json!({ "task": "T", "prompt": "Do it." });

    // Only the turn limit binds, so the spawn succeeds and the child's turn waits.
    let child = id(&tools.ok("spawn", spawn.clone()).await["child"]);
    daemon
        .until(&child, |body| {
            matches!(
                body,
                EventBody::SessionStatusChanged {
                    retry_at: None,
                    status: SessionStatus::WaitingForCapacity
                }
            )
        })
        .await;
    assert_eq!(admission.resources().waiting_turns, 1);

    // Waiting for the child lends it the primary's slot; the primary takes it back after.
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["kind"], "report", "{report}");
    assert_eq!(report["summary"], "Done: Do it.");
    let host = admission.resources();
    assert_eq!((host.running_turns, host.waiting_turns), (1, 0));

    // The primary goes on with its task the same way.
    tools.ok("spawn", spawn).await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["summary"], "Done: Do it.", "{report}");
    assert_eq!(admission.resources().running_turns, 1);
}

#[tokio::test]
async fn a_child_cannot_spawn_and_reaches_only_its_own_children() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");

    // The child's CLI has started, so it holds a token and can call the tools.
    let mut child_tools = daemon.connect(&child);
    let spawn = json!({ "task": "Deeper", "prompt": "Do more." });
    assert_eq!(child_tools.fails("spawn", spawn).await, "depth_exceeded");
    let send = json!({ "child": primary.as_str(), "text": "Hi." });
    assert_eq!(child_tools.fails("send", send).await, "not_your_child");
    assert_eq!(
        child_tools.ok("status", json!({})).await,
        json!({ "children": [] })
    );

    // Another task's child, and a session that does not exist, are out of reach too.
    let other = daemon.primary(PermissionMode::Ask).await;
    let mut other_tools = daemon.connect(&other);
    let send = json!({ "child": child.as_str(), "text": "Hi." });
    assert_eq!(other_tools.fails("send", send).await, "not_your_child");
    let wait = json!({ "child": child.as_str(), "timeout_secs": 1 });
    assert_eq!(other_tools.fails("wait_for", wait).await, "not_your_child");
    let status = json!({ "children": [child.as_str()] });
    assert_eq!(other_tools.fails("status", status).await, "not_your_child");
    let send = json!({ "child": "01NOSUCHSESSION", "text": "Hi." });
    assert_eq!(tools.fails("send", send).await, "not_found");
}

#[tokio::test]
async fn send_prompts_a_child_and_queues_behind_its_running_turn() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "First." }))
        .await["child"]);

    // The first turn is still running, so the follow-up waits behind it.
    let send = json!({ "child": child.as_str(), "text": "Second." });
    assert_eq!(tools.ok("send", send).await, json!({ "queued": true }));
    let wait = json!({ "child": child.as_str(), "timeout_secs": 10 });
    let first = tools.ok("wait_for", wait.clone()).await;
    assert_eq!(first["summary"], "Done: First.");
    // The child went on with the queued prompt.
    assert_eq!(first["status"], "running");
    let second = tools.ok("wait_for", wait.clone()).await;
    assert_eq!(second["summary"], "Done: Second.");
    assert_eq!(second["status"], "idle");
    let archive = CommandBody::ArchiveSession {
        session_id: child.clone(),
    };
    daemon.manager.handle(alice(), archive).await.unwrap();
    let worktree = daemon.worktree(&child).await;
    assert!(worktree.is_dir());
    daemon
        .manager
        .remove_archived_worktrees(SignedDuration::ZERO)
        .await
        .unwrap();
    assert!(!worktree.exists());

    // A finished child is unarchived, back on its branch, and starts at once.
    let send = json!({ "child": child.as_str(), "text": "Third." });
    assert_eq!(tools.ok("send", send).await, json!({ "queued": false }));
    assert!(worktree.is_dir());
    let third = tools.ok("wait_for", wait).await;
    assert_eq!(third["summary"], "Done: Third.");
    assert_eq!(third["status"], "idle");
    let send = json!({ "child": child.as_str(), "text": "Hang." });
    assert_eq!(tools.ok("send", send).await, json!({ "queued": false }));
    let wait = json!({ "child": child.as_str(), "timeout_secs": 1 });
    assert_eq!(
        tools.ok("wait_for", wait).await,
        json!({ "kind": "timeout" })
    );
    daemon
        .until_n(&primary, 3, |body| {
            matches!(body, EventBody::ChildReported { .. })
        })
        .await;
}

#[tokio::test]
async fn children_with_unmerged_work_and_primaries_stay_live() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);

    // A child with an open question stays live.
    let dirty = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");
    assert_eq!(daemon.status(&dirty).await, SessionStatus::Running);

    // Its turn ends with one of its pull requests merged and one open: it stays idle.
    daemon.pr(&dirty, 1, PrState::Merged).await;
    daemon.pr(&dirty, 2, PrState::Open).await;
    let answer = json!({ "child": dirty.as_str(), "question_id": "question-1", "choice": 0 });
    tools.ok("answer", answer).await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["status"], "idle", "{report}");
    let summary = report["summary"].as_str().unwrap();
    assert!(summary.starts_with("Answered: "), "{summary}");
    assert_eq!(daemon.status(&dirty).await, SessionStatus::Idle);
    daemon.manager.pr_merged(&dirty).await;
    assert_eq!(daemon.status(&dirty).await, SessionStatus::Idle);

    // A failed child stays live.
    let failed = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Fail." }))
        .await["child"]);
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["child"], failed.as_str());
    assert_eq!(report["status"], "needs_you", "{report}");
    assert!(daemon.worktree(&failed).await.is_dir());

    // A primary's finished turns never archive it.
    daemon.start(&primary).await;
    daemon
        .until_n(&primary, 2, |body| {
            matches!(
                body,
                EventBody::SessionStatusChanged {
                    status: SessionStatus::Idle,
                    ..
                }
            )
        })
        .await;
    assert_eq!(daemon.status(&primary).await, SessionStatus::Idle);
    assert!(daemon.worktree(&primary).await.is_dir());
    // Nor do its pull requests, all merged.
    daemon.pr(&primary, 3, PrState::Merged).await;
    daemon.manager.pr_merged(&primary).await;
    assert_eq!(daemon.status(&primary).await, SessionStatus::Idle);
}

#[tokio::test]
async fn a_child_is_archived_once_all_its_pull_requests_are_merged() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);

    // A child whose pull requests all merged while it worked is archived when its turn ends,
    // before its report comes.
    let merged = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");
    daemon.pr(&merged, 1, PrState::Merged).await;
    // Mid-turn, a merge leaves it be.
    daemon.manager.pr_merged(&merged).await;
    assert_eq!(daemon.status(&merged).await, SessionStatus::Running);
    let answer = json!({ "child": merged.as_str(), "question_id": "question-1", "choice": 0 });
    tools.ok("answer", answer).await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["status"], "archived", "{report}");
    assert_eq!(daemon.status(&merged).await, SessionStatus::Archived);
    // The worktree stays until the sweep days later.
    assert!(daemon.worktree(&merged).await.is_dir());

    // An idle child is archived as soon as its last pull request merges.
    let idle = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Do it." }))
        .await["child"]);
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["status"], "idle", "{report}");
    daemon.pr(&idle, 2, PrState::Merged).await;
    daemon.pr(&idle, 3, PrState::Open).await;
    daemon.manager.pr_merged(&idle).await;
    assert_eq!(daemon.status(&idle).await, SessionStatus::Idle);
    daemon.pr(&idle, 3, PrState::Merged).await;
    daemon.manager.pr_merged(&idle).await;
    assert_eq!(daemon.status(&idle).await, SessionStatus::Archived);
}

#[tokio::test]
async fn archiving_a_primary_archives_its_children_first() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let idle = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Do it." }))
        .await["child"]);
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["status"], "idle", "{report}");
    let busy = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");

    // A child mid-turn refuses, and the primary stays live.
    let archive = CommandBody::ArchiveSession {
        session_id: primary.clone(),
    };
    let err = daemon
        .manager
        .handle(alice(), archive.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{}", err.message);
    assert!(err.message.starts_with("child session "), "{}", err.message);
    assert_eq!(daemon.status(&busy).await, SessionStatus::Running);
    assert_ne!(daemon.status(&primary).await, SessionStatus::Archived);

    // Once every child can go, they all go with the primary, an archived one left as it is.
    let archive_idle = CommandBody::ArchiveSession {
        session_id: idle.clone(),
    };
    daemon.manager.handle(alice(), archive_idle).await.unwrap();
    let answer = json!({ "child": busy.as_str(), "question_id": "question-1", "choice": 0 });
    tools.ok("answer", answer).await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["status"], "idle", "{report}");
    daemon.manager.handle(alice(), archive).await.unwrap();
    for session in [&idle, &busy, &primary] {
        assert_eq!(daemon.status(session).await, SessionStatus::Archived);
    }
}

#[tokio::test]
async fn wait_for_filters_by_child_and_leaves_other_reports_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let a = id(&tools
        .ok("spawn", json!({ "task": "A", "prompt": "Do A." }))
        .await["child"]);
    let b = id(&tools
        .ok("spawn", json!({ "task": "B", "prompt": "Do B." }))
        .await["child"]);
    // Both have reported before anyone waits.
    daemon
        .until_n(&primary, 2, |body| {
            matches!(body, EventBody::ChildReported { .. })
        })
        .await;
    let wait_b = json!({ "child": b.as_str(), "timeout_secs": 5 });
    assert_eq!(
        tools.ok("wait_for", wait_b.clone()).await["child"],
        b.as_str()
    );
    assert_eq!(
        tools.ok("wait_for", wait_b).await,
        json!({ "kind": "idle" })
    );
    let any = tools.ok("wait_for", json!({ "timeout_secs": 5 })).await;
    assert_eq!(any["child"], a.as_str());
    let bad = json!({ "timeout_secs": 0 });
    assert_eq!(tools.fails("wait_for", bad).await, "invalid_arguments");
}

#[tokio::test]
async fn a_child_turn_cut_short_by_a_restart_is_reported_and_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Hang." }))
        .await["child"]);
    daemon
        .until(&child, |body| matches!(body, EventBody::TurnStarted { .. }))
        .await;
    drop(tools);
    drop(daemon);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let daemon = Daemon::open(dir.path()).await;
    let journal = daemon.journal(&primary).await;
    let Some(EventBody::ChildReported {
        child_session_id,
        summary,
        ..
    }) = journal.last().map(|event| &event.body)
    else {
        panic!("expected child_reported, got {journal:#?}");
    };
    assert_eq!(child_session_id, &child);
    assert_eq!(
        summary,
        "The turn failed: the daemon stopped during this turn"
    );

    // The new daemon still hands the report to the primary's wait_for.
    daemon.start(&primary).await;
    let mut tools = daemon.connect(&primary);
    let report = tools.ok("wait_for", json!({ "timeout_secs": 5 })).await;
    assert_eq!(report["child"], child.as_str());
    // The child resumes its turn by itself, so it reports itself still working, and reports
    // again once the resumed turn ends.
    assert_eq!(report["status"], "running");
    daemon.manager.resume().await.unwrap();
    let report = tools.ok("wait_for", json!({ "timeout_secs": 5 })).await;
    assert_eq!(report["child"], child.as_str());
    assert_eq!(report["status"], "idle", "{report}");
    assert_eq!(
        report["summary"],
        "Done: herder restarted while you were working on this; carry on where you left off."
    );
}

/// The turns with usage that `sessions` journaled.
async fn turns_with_usage(daemon: &Daemon, sessions: &[&SessionId]) -> u64 {
    let mut turns = 0;
    for session in sessions {
        let journal = daemon.journal(session).await;
        turns += journal
            .iter()
            .filter(|event| matches!(event.body, EventBody::TurnCompleted { usage: Some(_), .. }))
            .count() as u64;
    }
    turns
}

/// `by`'s usage summary for `period`, checking it starts where the period does.
async fn usage_summary(daemon: &Daemon, by: UserId, period: UsagePeriod) -> Vec<UsageTotal> {
    let before = period.start(Timestamp::now());
    let result = daemon
        .manager
        .handle(by, CommandBody::GetUsageSummary { period })
        .await
        .unwrap();
    let CommandResult::UsageSummary {
        period: answered,
        since,
        totals,
        ..
    } = result
    else {
        panic!("expected a usage summary, got {result:?}");
    };
    assert_eq!(answered, period);
    assert!(before <= since && since <= period.start(Timestamp::now()));
    totals
}

#[tokio::test]
async fn a_childs_turns_count_in_the_usage_summary_for_every_user_and_period_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok("spawn", json!({ "task": "Fix A", "prompt": "Do A." }))
        .await["child"]);
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["kind"], "report", "{report}");
    drop(tools);

    // The primary's turn and its child's, archived since, each counted once.
    let turns = turns_with_usage(&daemon, &[&primary, &child]).await;
    assert!(turns >= 2, "{turns} turns");
    let usage = echo_usage();
    let expected = [UsageTotal {
        account_id: AccountId::new("account-1"),
        provider: Provider::Other("echo".into()),
        model: "echo-1".into(),
        turns,
        input: usage.input * turns,
        output: usage.output * turns,
        cache_read: usage.cache_read * turns,
        cache_write: usage.cache_write * turns,
        cost_usd: 0.25 * turns as f64,
        cost_estimated: false,
    }];
    // Every user sees every session, so a member gets what an owner does.
    for by in [alice(), UserId::new("bob")] {
        for period in [
            UsagePeriod::Day,
            UsagePeriod::Week,
            UsagePeriod::ThirtyDays,
            UsagePeriod::Month,
        ] {
            assert_eq!(usage_summary(&daemon, by.clone(), period).await, expected);
        }
    }
    drop(daemon);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // A restarted daemon answers from the stored history.
    let daemon = Daemon::open(dir.path()).await;
    assert_eq!(
        usage_summary(&daemon, alice(), UsagePeriod::ThirtyDays).await,
        expected
    );
}

/// The child's last journaled event matching `matching`.
/// Whether `body` sets the session `needs_you`.
fn needs_you(body: &EventBody) -> bool {
    *body
        == EventBody::SessionStatusChanged {
            retry_at: None,
            status: SessionStatus::NeedsYou,
        }
}

fn last<T>(journal: &[Event], matching: impl Fn(&Event) -> Option<T>) -> T {
    journal
        .iter()
        .rev()
        .find_map(matching)
        .unwrap_or_else(|| panic!("no such event in {journal:#?}"))
}

#[tokio::test]
async fn a_primary_answers_its_childrens_questions_and_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);
    let asks = id(&tools
        .ok("spawn", json!({ "task": "Ask", "prompt": "Ask." }))
        .await["child"]);
    let writes = id(&tools
        .ok(
            "spawn",
            json!({ "task": "Write", "prompt": "Write src/new.rs." }),
        )
        .await["child"]);

    // Both requests reach the primary, with the adapter's ids and the child that asked.
    let mut requests = Vec::new();
    for _ in 0..2 {
        let event = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
        assert_eq!(event["kind"], "request", "{event}");
        requests.push(event);
    }
    requests.sort_by_key(|event| event["request"]["kind"].as_str().unwrap().to_owned());
    let (approval, question) = (&requests[0], &requests[1]);
    assert_eq!(approval["child"], writes.as_str());
    assert_eq!(
        approval["request"],
        json!({
            "kind": "approval",
            "approval_id": "approval-1",
            "summary": "Write src/new.rs.",
        })
    );
    assert_eq!(question["child"], asks.as_str());
    assert_eq!(
        question["request"],
        json!({
            "kind": "question",
            "question_id": "question-1",
            "text": "A or B?",
            "choices": ["A", "B"],
        })
    );
    // status lists them as open; the children work on, waiting on the primary.
    let status = tools.ok("status", json!({})).await;
    for child in status["children"].as_array().unwrap() {
        assert_eq!(child["status"], "running", "{child}");
        assert_eq!(
            child["open_questions"].as_array().unwrap().len(),
            1,
            "{child}"
        );
    }
    let journal = daemon.journal(&asks).await;
    let routed = last(&journal, |event| match &event.body {
        EventBody::QuestionAsked {
            routed_to, reason, ..
        } => Some((*routed_to, *reason)),
        _ => None,
    });
    assert_eq!(routed, (Route::Primary, None));

    // A wrong choice is the primary's to correct; then each answer unblocks its child.
    let wrong = json!({ "child": asks.as_str(), "question_id": "question-1", "choice": 2 });
    assert_eq!(tools.fails("answer", wrong).await, "invalid_arguments");
    let choose = json!({ "child": asks.as_str(), "question_id": "question-1", "choice": 1 });
    assert_eq!(tools.ok("answer", choose.clone()).await, json!({}));
    let allow =
        json!({ "child": writes.as_str(), "approval_id": "approval-1", "decision": "allow" });
    assert_eq!(tools.ok("answer", allow.clone()).await, json!({}));
    let mut reports = BTreeSet::new();
    for _ in 0..2 {
        let event = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
        assert_eq!(event["kind"], "report", "{event}");
        reports.insert(event["summary"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        reports,
        BTreeSet::from([
            r#"Answered: {"type":"choice","index":1}"#.to_owned(),
            "Decided: Allow".to_owned(),
        ])
    );

    // Journaled as the primary's answers, with no user.
    let primary_answered = Answerer::Primary {
        session_id: primary.clone(),
    };
    let journal = daemon.journal(&asks).await;
    let answered = last(&journal, |event| match &event.body {
        EventBody::QuestionAnswered {
            answer,
            answered_by,
            ..
        } => Some((event.by.clone(), answer.clone(), answered_by.clone())),
        _ => None,
    });
    assert_eq!(
        answered,
        (None, Answer::Choice { index: 1 }, primary_answered.clone())
    );
    let journal = daemon.journal(&writes).await;
    let resolved = last(&journal, |event| match &event.body {
        EventBody::ApprovalResolved {
            decision,
            answered_by,
            ..
        } => Some((event.by.clone(), *decision, answered_by.clone())),
        _ => None,
    });
    assert_eq!(resolved, (None, ApprovalOutcome::Allow, primary_answered));
    // Never the user's: no needs_you, no notification.
    assert!(!daemon.ever_needed_you(&asks).await);
    assert!(!daemon.ever_needed_you(&writes).await);
    assert!(daemon.notifier.taken().is_empty());

    // Answered once; unknown ids and other tasks' children are refused.
    assert_eq!(tools.fails("answer", choose).await, "already_resolved");
    assert_eq!(
        tools.fails("answer", allow.clone()).await,
        "already_resolved"
    );
    let unknown =
        json!({ "child": writes.as_str(), "approval_id": "approval-9", "decision": "deny" });
    assert_eq!(tools.fails("answer", unknown).await, "not_found");
    let bare = json!({ "approval_id": "approval-1", "decision": "deny" });
    assert_eq!(tools.fails("answer", bare).await, "invalid_arguments");
    let other = daemon.primary(PermissionMode::AutoEdit).await;
    let mut other_tools = daemon.connect(&other);
    assert_eq!(other_tools.fails("answer", allow).await, "not_your_child");
    let escalate = json!({ "child": asks.as_str(), "question_id": "question-1" });
    assert_eq!(
        other_tools.fails("escalate", escalate).await,
        "not_your_child"
    );
}

#[tokio::test]
async fn requests_the_primary_may_not_decide_or_escalates_go_to_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::FullAccess).await;
    let mut tools = daemon.connect(&primary);

    // A command needs full_access, and a write outside the worktree leaves it: both go
    // straight to the user, and the primary never sees them.
    for prompt in ["Run cargo test.", "Write ../outside.txt."] {
        let child = id(&tools
            .ok("spawn", json!({ "task": "T", "prompt": prompt }))
            .await["child"]);
        daemon
            .until(&child, |body| {
                matches!(body, EventBody::ApprovalRequested { .. })
            })
            .await;
        let journal = daemon.journal(&child).await;
        let routed = last(&journal, |event| match &event.body {
            EventBody::ApprovalRequested {
                routed_to, reason, ..
            } => Some((*routed_to, *reason)),
            _ => None,
        });
        assert_eq!(
            routed,
            (Route::User, Some(EscalationReason::ExceedsAuthority)),
            "{prompt}"
        );
        // Journaled after the request it settles on.
        daemon.until(&child, needs_you).await;
        assert_eq!(daemon.status(&child).await, SessionStatus::NeedsYou);
        // Lists show it on the child and rolled up on its primary.
        let heads = daemon.manager.sessions().await.unwrap();
        let head = |id: &SessionId| heads.iter().find(|head| head.session_id == *id).unwrap();
        assert_eq!(head(&primary).children_need_you, 1);
        let listed = head(&child);
        assert_eq!(
            (
                listed.status,
                listed.parent.as_ref(),
                listed.task.as_deref()
            ),
            (SessionStatus::NeedsYou, Some(&primary), Some("T"))
        );
        assert_eq!(
            daemon.notifier.taken(),
            [(child.clone(), EscalationReason::ExceedsAuthority, None)]
        );
        let wait = json!({ "child": child.as_str(), "timeout_secs": 1 });
        assert_eq!(
            tools.ok("wait_for", wait.clone()).await,
            json!({ "kind": "timeout" })
        );
        let status = json!({ "children": [child.as_str()] });
        assert_eq!(
            tools.ok("status", status).await["children"][0]["open_questions"],
            json!([])
        );
        let allow =
            json!({ "child": child.as_str(), "approval_id": "approval-1", "decision": "allow" });
        assert_eq!(tools.fails("answer", allow).await, "not_allowed");

        daemon
            .user_answers(CommandBody::AnswerApproval {
                session_id: child.clone(),
                approval_id: ApprovalId::new("approval-1"),
                decision: ApprovalDecision::Deny,
            })
            .await;
        let report = tools.ok("wait_for", wait).await;
        assert_eq!(report["summary"], "Decided: Deny");
    }

    // The primary hands a question on, with a note.
    let child = id(&tools
        .ok("spawn", json!({ "task": "Ask", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    let question_id = request["request"]["question_id"].clone();
    assert!(!daemon.ever_needed_you(&child).await);
    let escalate = json!({
        "child": child.as_str(),
        "question_id": question_id,
        "note": "This is a product call.",
    });
    assert_eq!(tools.ok("escalate", escalate.clone()).await, json!({}));
    let journal = daemon.journal(&child).await;
    let escalated = last(&journal, |event| match &event.body {
        EventBody::QuestionEscalated {
            question_id,
            reason,
            note,
        } => Some((question_id.clone(), *reason, note.clone())),
        _ => None,
    });
    let note = Some("This is a product call.".to_owned());
    assert_eq!(
        escalated,
        (
            QuestionId::new("question-1"),
            EscalationReason::MarkedByPrimary,
            note.clone()
        )
    );
    assert_eq!(daemon.status(&child).await, SessionStatus::NeedsYou);
    assert_eq!(
        daemon.notifier.taken(),
        [(child.clone(), EscalationReason::MarkedByPrimary, note)]
    );
    // It is the user's now.
    let choose = json!({ "child": child.as_str(), "question_id": question_id, "choice": 0 });
    assert_eq!(tools.fails("answer", choose).await, "not_allowed");
    assert_eq!(tools.fails("escalate", escalate).await, "not_allowed");
    daemon
        .user_answers(CommandBody::AnswerQuestion {
            session_id: child.clone(),
            question_id: QuestionId::new("question-1"),
            answer: Answer::Text { text: "B".into() },
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["summary"], r#"Answered: {"type":"text","text":"B"}"#);
    assert_eq!(report["status"], "idle");
}

#[tokio::test]
async fn a_request_the_primary_leaves_unanswered_goes_to_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok(
            "spawn",
            json!({ "task": "Write", "prompt": "Write notes.md." }),
        )
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");

    // Just short of the timeout it still waits for the primary; past it, for the user.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(10 * 60 - 1)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!daemon.ever_needed_you(&child).await);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    daemon
        .until(&child, |body| {
            matches!(
                body,
                EventBody::ApprovalEscalated {
                    reason: EscalationReason::Timeout,
                    note: None,
                    ..
                }
            )
        })
        .await;
    daemon.until(&child, needs_you).await;
    assert_eq!(daemon.status(&child).await, SessionStatus::NeedsYou);
    assert_eq!(
        daemon.notifier.taken(),
        [(child.clone(), EscalationReason::Timeout, None)]
    );
    let status = tools.ok("status", json!({})).await;
    assert_eq!(status["children"][0]["open_questions"], json!([]));
    let allow = json!({
        "child": child.as_str(),
        "approval_id": request["request"]["approval_id"],
        "decision": "allow",
    });
    assert_eq!(tools.fails("answer", allow).await, "not_allowed");

    daemon
        .user_answers(CommandBody::AnswerApproval {
            session_id: child.clone(),
            approval_id: ApprovalId::new("approval-1"),
            decision: ApprovalDecision::Allow,
        })
        .await;
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["summary"], "Decided: Allow");
    let journal = daemon.journal(&child).await;
    let answered_by = last(&journal, |event| match &event.body {
        EventBody::ApprovalResolved { answered_by, .. } => {
            Some((event.by.clone(), answered_by.clone()))
        }
        _ => None,
    });
    assert_eq!(answered_by, (Some(alice()), Answerer::User));
}

#[tokio::test]
async fn a_user_answers_a_request_routed_to_the_primary_first() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::AutoEdit).await;
    let mut tools = daemon.connect(&primary);
    let child = id(&tools
        .ok("spawn", json!({ "task": "Ask", "prompt": "Ask." }))
        .await["child"]);
    daemon
        .until(&child, |body| {
            matches!(body, EventBody::QuestionAsked { .. })
        })
        .await;
    daemon
        .user_answers(CommandBody::AnswerQuestion {
            session_id: child.clone(),
            question_id: QuestionId::new("question-1"),
            answer: Answer::Choice { index: 0 },
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    // The request left the primary's queue unseen: its next event is the report.
    let report = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(report["kind"], "report", "{report}");
    let late = json!({ "child": child.as_str(), "question_id": "question-1", "text": "B" });
    assert_eq!(tools.fails("answer", late).await, "already_resolved");
    assert!(daemon.notifier.taken().is_empty());
}

fn agent_messages(events: &[Event]) -> Vec<(&herder_protocol::AgentMessage, &str)> {
    events
        .iter()
        .filter_map(|event| {
            if let EventBody::ItemAdded { item } = &event.body
                && let Some(message) = &item.agent_message
                && let ItemBody::UserMessage { text, .. } = &item.body
            {
                assert!(
                    event.by.is_none(),
                    "agent prompts must never be attributed to a human"
                );
                Some((message, text.as_str()))
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn independent_agent_messages_queue_deduplicate_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let a = daemon.primary(PermissionMode::Ask).await;
    let b = daemon.primary(PermissionMode::Ask).await;
    daemon
        .user_answers(CommandBody::SendPrompt {
            session_id: b.clone(),
            text: "Hang.".into(),
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    daemon
        .until_n(&b, 2, |event| {
            matches!(event, EventBody::TurnStarted { .. })
        })
        .await;
    let message = json!({"session_id":b,"text":"Please review accounts.","message_id":"review-1"});
    let mut first = daemon.connect(&a);
    let mut second = daemon.connect(&a);
    let (one, two) = tokio::join!(
        first.ok("send_session", message.clone()),
        second.ok("send_session", message.clone())
    );
    assert_eq!(one["queued"], true);
    assert_eq!(two["queued"], true);
    assert_ne!(one["duplicate"], two["duplicate"]);
    let store = Store::open(dir.path().join("herder.db")).unwrap();
    let queued = store.queued_prompts(&b).unwrap();
    assert_eq!(queued.len(), 1);
    let metadata = queued[0].agent_message.as_ref().unwrap();
    assert_eq!(metadata.sender_session_id, a);
    assert_eq!(metadata.hop_count, 1);
    assert_eq!(metadata.permission_ceiling, PermissionMode::Ask);
    drop(store);
    drop(first);
    drop(second);
    drop(daemon);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let daemon = Daemon::open(dir.path()).await;
    daemon.manager.resume().await.unwrap();
    // The hung turn resumes first, then the queued message runs.
    daemon
        .until_n(&b, 3, |event| {
            matches!(event, EventBody::TurnCompleted { .. })
        })
        .await;
    let events = daemon.journal(&b).await;
    let messages = agent_messages(&events);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0.sender_session_id, a);
    assert_eq!(messages[0].1, "Please review accounts.");
    assert!(
        Store::open(dir.path().join("herder.db"))
            .unwrap()
            .session(&b)
            .unwrap()
            .unwrap()
            .parent
            .is_none()
    );
    daemon.start(&a).await;
    let mut tools = daemon.connect(&a);
    let duplicate = tools.ok("send_session", message.clone()).await;
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(agent_messages(&daemon.journal(&b).await).len(), 1);
    assert_eq!(
        tools
            .fails(
                "send_session",
                json!({"session_id":b,"text":"Different","message_id":"review-1"})
            )
            .await,
        "not_allowed"
    );
}

#[tokio::test]
async fn agent_messages_wait_in_the_queue_like_prompts_and_can_be_edited() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let a = daemon.primary(PermissionMode::Ask).await;
    let b = daemon.primary(PermissionMode::Ask).await;
    daemon
        .user_answers(CommandBody::SendPrompt {
            session_id: b.clone(),
            text: "Hang.".into(),
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    daemon
        .until_n(&b, 1, |event| {
            matches!(event, EventBody::TurnStarted { .. })
        })
        .await;
    let mut tools = daemon.connect(&a);
    for (text, id) in [
        ("Review accounts.", "review-1"),
        ("Review billing.", "review-2"),
    ] {
        let message = json!({ "session_id": b, "text": text, "message_id": id });
        assert_eq!(tools.ok("send_session", message).await["queued"], true);
    }
    daemon
        .user_answers(CommandBody::SendPrompt {
            session_id: b.clone(),
            text: "Later.".into(),
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    let queue = async || {
        let heads = daemon.manager.sessions().await.unwrap();
        let head = heads.into_iter().find(|head| head.session_id == b).unwrap();
        head.queue
    };
    let queued = queue().await;
    let senders: Vec<_> = queued
        .iter()
        .map(|prompt| {
            let sender = prompt.agent_message.as_ref();
            (
                prompt.text.as_str(),
                sender.map(|m| &m.sender_session_id),
                prompt.by.as_ref(),
            )
        })
        .collect();
    assert_eq!(
        senders,
        [
            ("Review accounts.", Some(&a), None),
            ("Review billing.", Some(&a), None),
            ("Later.", None, Some(&alice())),
        ]
    );
    daemon
        .user_answers(CommandBody::MoveQueued {
            session_id: b.clone(),
            prompt_id: queued[2].prompt_id.clone(),
            before: Some(queued[0].prompt_id.clone()),
        })
        .await;
    daemon
        .user_answers(CommandBody::RemoveQueued {
            session_id: b.clone(),
            prompt_id: queued[1].prompt_id.clone(),
        })
        .await;
    let texts: Vec<_> = queue()
        .await
        .into_iter()
        .map(|prompt| prompt.text)
        .collect();
    assert_eq!(texts, ["Later.", "Review accounts."]);
    // The removed message keeps its receipt: resending it is a duplicate, not a new prompt.
    let resent = json!({ "session_id": b, "text": "Review billing.", "message_id": "review-2" });
    assert_eq!(tools.ok("send_session", resent).await["duplicate"], true);
    assert_eq!(queue().await.len(), 2);

    // A message is not merged with prompts, which would lose who sent it: it stays queued in
    // place between the user's prompts, which merge around it.
    daemon
        .user_answers(CommandBody::SendPrompt {
            session_id: b.clone(),
            text: "Also.".into(),
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    let ids: Vec<_> = queue()
        .await
        .into_iter()
        .map(|prompt| prompt.prompt_id)
        .collect();
    let merge = |prompt_ids: Vec<PromptId>| CommandBody::MergeQueued {
        session_id: b.clone(),
        prompt_ids,
    };
    let refused = daemon.manager.handle(alice(), merge(ids.clone())).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::BadRequest);
    daemon
        .user_answers(merge(vec![ids[0].clone(), ids[2].clone()]))
        .await;
    let queued: Vec<_> = queue()
        .await
        .into_iter()
        .map(|prompt| (prompt.text, prompt.agent_message.is_some()))
        .collect();
    assert_eq!(
        queued,
        [
            ("Later.\n\nAlso.".to_owned(), false),
            ("Review accounts.".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn independent_agent_messages_enforce_identity_authority_and_relay_depth() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let a = daemon.primary(PermissionMode::Ask).await;
    let b = daemon.primary(PermissionMode::Ask).await;
    let powerful = daemon.primary(PermissionMode::FullAccess).await;
    let mut a_tools = daemon.connect(&a);
    for (target, expected) in [
        (&a, "not_allowed"),
        (&powerful, "not_allowed"),
        (&SessionId::new("missing"), "not_found"),
    ] {
        assert_eq!(
            a_tools
                .fails(
                    "send_session",
                    json!({"session_id":target,"text":"Hi","message_id":"m"})
                )
                .await,
            expected
        );
    }
    let mut b_tools = daemon.connect(&b);
    for hop in 1..=8 {
        let (tools, target) = if hop % 2 == 1 {
            (&mut a_tools, &b)
        } else {
            (&mut b_tools, &a)
        };
        tools
            .ok(
                "send_session",
                json!({"session_id":target,"text":if hop==8 {"Spoof."} else {"Review"},"message_id":format!("relay-{hop}")}),
            )
            .await;
        daemon
            .until_n(target, 1 + (hop as usize).div_ceil(2), |event| {
                matches!(event, EventBody::TurnCompleted { .. })
            })
            .await;
        let events = daemon.journal(target).await;
        assert_eq!(agent_messages(&events).last().unwrap().0.hop_count, hop);
    }
    assert_eq!(
        a_tools
            .fails(
                "send_session",
                json!({"session_id":b,"text":"Loop","message_id":"too-far"})
            )
            .await,
        "not_allowed"
    );
    // Existing child APIs cannot reset the relay counter or create an orphan at the limit.
    assert_eq!(
        a_tools
            .fails("spawn", json!({"task":"Relay", "prompt":"Reset the loop"}))
            .await,
        "not_allowed"
    );
    let children = a_tools.ok("status", json!({})).await;
    assert_eq!(children["children"], json!([]));
    daemon.start(&a).await; // a real human prompt resets relay depth
    a_tools
        .ok(
            "send_session",
            json!({"session_id":b,"text":"New task","message_id":"after-human"}),
        )
        .await;
    daemon
        .until_n(&b, 6, |event| {
            matches!(event, EventBody::TurnCompleted { .. })
        })
        .await;
    assert_eq!(
        agent_messages(&daemon.journal(&b).await)
            .last()
            .unwrap()
            .0
            .hop_count,
        1
    );
}

#[tokio::test]
async fn queued_agent_message_cannot_gain_permissions_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let a = daemon.primary(PermissionMode::Ask).await;
    let b = daemon.primary(PermissionMode::Ask).await;
    daemon
        .user_answers(CommandBody::SendPrompt {
            session_id: b.clone(),
            text: "Hang.".into(),
            images: Vec::new(),
            files: Vec::new(),
        })
        .await;
    daemon
        .until_n(&b, 2, |event| {
            matches!(event, EventBody::TurnStarted { .. })
        })
        .await;
    daemon
        .connect(&a)
        .ok(
            "send_session",
            json!({"session_id":b,"text":"Review","message_id":"permission-race"}),
        )
        .await;
    drop(daemon);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Emulate a separately persisted permission change before the pending message dispatches.
    let mut store = Store::open(dir.path().join("herder.db")).unwrap();
    store
        .append(herder_store::NewEvent {
            session_id: b.clone(),
            at: herder_protocol::Timestamp::now(),
            by: Some(alice()),
            body: EventBody::PermissionModeChanged {
                mode: PermissionMode::FullAccess,
            },
        })
        .unwrap();
    drop(store);
    let daemon = Daemon::open(dir.path()).await;
    daemon.manager.resume().await.unwrap();
    daemon
        .until_n(&b, 2, |event| matches!(event, EventBody::TurnFailed { .. }))
        .await;
    let events = daemon.journal(&b).await;
    assert_eq!(agent_messages(&events).len(), 1);
    assert!(events.iter().any(|event| matches!(&event.body, EventBody::TurnFailed { error, .. } if error.message.contains("authority"))));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.body, EventBody::TurnCompleted { .. }))
            .count(),
        // The setup turn, and the resume of the turn the restart cut short.
        2
    );
}

#[tokio::test]
async fn agent_delivery_receipts_survive_archive_and_scope_keys_by_sender() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let a = daemon.primary(PermissionMode::Ask).await;
    let c = daemon.primary(PermissionMode::Ask).await;
    let b = daemon.primary(PermissionMode::Ask).await;
    let admission = Admission::new(
        ResourcesConfig::default().budget(8),
        Box::new(FakeHost(Arc::new(Mutex::new(1)))),
    );
    daemon.manager.admit_turns(Arc::new(admission)).unwrap();
    let args = json!({"session_id":b,"text":"Review","message_id":"same-key"});
    for source in [&a, &c] {
        let result = daemon
            .connect(source)
            .ok("send_session", args.clone())
            .await;
        assert_eq!(result["duplicate"], false);
    }
    assert_eq!(
        Store::open(dir.path().join("herder.db"))
            .unwrap()
            .queued_prompts(&b)
            .unwrap()
            .len(),
        2
    );
    daemon
        .user_answers(CommandBody::ArchiveSession {
            session_id: b.clone(),
        })
        .await;
    drop(daemon);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let daemon = Daemon::open(dir.path()).await;
    daemon
        .user_answers(CommandBody::UnarchiveSession {
            session_id: b.clone(),
        })
        .await;
    daemon.start(&a).await;
    let result = daemon.connect(&a).ok("send_session", args).await;
    assert_eq!(result["duplicate"], true);
    assert_eq!(result["queued"], false);
    assert!(
        Store::open(dir.path().join("herder.db"))
            .unwrap()
            .queued_prompts(&b)
            .unwrap()
            .is_empty()
    );
    assert!(agent_messages(&daemon.journal(&b).await).is_empty());
}

/// Uploads every artifact for a link of its own, `https://links.test/<n>/<name>`, and records
/// what it got; refuses a file named `refused.*`.
#[derive(Default)]
struct Links(Mutex<Vec<(String, &'static str, Vec<u8>)>>);

impl Links {
    fn uploads(&self) -> Vec<(String, &'static str, Vec<u8>)> {
        self.0.lock().unwrap().clone()
    }
}

impl Publisher for Links {
    fn upload(&self, name: String, media_type: &'static str, data: Bytes) -> UploadFuture {
        let mut uploads = self.0.lock().unwrap();
        uploads.push((name.clone(), media_type, data.0));
        let n = uploads.len();
        Box::pin(async move {
            if name.starts_with("refused.") {
                return Err("the link service is down".to_owned());
            }
            Ok(Link {
                url: format!("https://links.test/{n}/{name}"),
                expires_at: Some("2026-10-11T12:00:00Z".parse().unwrap()),
            })
        })
    }
}

/// The artifacts `events` record: title, attachment, url.
fn artifacts(events: &[Event]) -> Vec<(String, Attachment, Option<String>)> {
    events
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::ArtifactPublished {
                title,
                attachment,
                url,
                ..
            } => Some((title.clone(), attachment.clone(), url.clone())),
            _ => None,
        })
        .collect()
}

async fn fetched(daemon: &Daemon, session_id: &SessionId, attachment: &Attachment) -> Vec<u8> {
    let fetch = CommandBody::GetAttachment {
        session_id: session_id.clone(),
        attachment_id: attachment.attachment_id.clone(),
        preview: false,
    };
    match daemon.manager.handle(alice(), fetch).await.unwrap() {
        CommandResult::Attachment { data, .. } => data.0,
        other => panic!("expected an attachment, got {other:?}"),
    }
}

async fn discover_artifact_project(daemon: &Daemon, private: bool) {
    use herder_daemon::projects::{Repo, resolve};
    let host = HostId::new("host-1");
    let config = ProjectsConfig {
        entries: vec![ProjectEntry {
            paths: vec![daemon.repo.clone()],
            private_artifacts: private,
            ..ProjectEntry::default()
        }],
        ..ProjectsConfig::default()
    };
    let repo = Repo {
        path: daemon.repo.clone(),
        origin: None,
    };
    let projects = resolve(&host, &[repo], &config.entries);
    let overrides = Overrides::new(
        daemon.data_dir.join("daemon.toml"),
        daemon.data_dir.join("icons"),
        config,
    );
    daemon
        .manager
        .manage_projects(host, Arc::new(overrides))
        .unwrap();
    daemon.manager.set_projects(&projects).await;
}

#[tokio::test]
async fn a_published_artifact_is_kept_in_the_thread_with_its_public_link() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    discover_artifact_project(&daemon, false).await;
    let links = Arc::new(Links::default());
    daemon.manager.publish_with(links.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let worktree = daemon.worktree(&primary).await;
    std::fs::create_dir(worktree.join("shots")).unwrap();
    let png = b"\x89PNG\r\n\x1a\nscreen".to_vec();
    std::fs::write(worktree.join("shots/settings.png"), &png).unwrap();
    let mut tools = daemon.connect(&primary);

    // A file, by a path relative to the worktree.
    let shot = json!({ "title": "Settings screen", "path": "shots/settings.png" });
    assert_eq!(
        tools.ok("publish", shot).await,
        json!({
            "url": "https://links.test/1/settings.png",
            "expires_at": "2026-10-11T12:00:00Z",
        })
    );
    // A page, by its HTML, named after its title.
    let page = json!({ "title": "p50 latency", "html": "<!doctype html><p>12 ms</p>" });
    assert_eq!(
        tools.ok("publish", page).await["url"],
        "https://links.test/2/p50-latency.html"
    );
    assert_eq!(
        links.uploads(),
        [
            ("settings.png".to_owned(), "image/png", png.clone()),
            (
                "p50-latency.html".to_owned(),
                "text/html",
                b"<!doctype html><p>12 ms</p>".to_vec()
            ),
        ]
    );
    let journal = daemon.journal(&primary).await;
    let published = artifacts(&journal);
    assert_eq!(published.len(), 2);
    let (title, attachment, url) = &published[0];
    assert_eq!(title, "Settings screen");
    assert_eq!(attachment.name.as_deref(), Some("settings.png"));
    assert_eq!(attachment.media_type, FILE_MEDIA_TYPE);
    assert_eq!(attachment.size, png.len() as u64);
    assert_eq!(url.as_deref(), Some("https://links.test/1/settings.png"));
    // Clients fetch what they render, as they do a prompt's file.
    assert_eq!(fetched(&daemon, &primary, attachment).await, png);
    assert_eq!(
        fetched(&daemon, &primary, &published[1].1).await,
        b"<!doctype html><p>12 ms</p>"
    );

    // A failed upload fails the call and keeps nothing.
    std::fs::write(worktree.join("refused.txt"), "log").unwrap();
    std::fs::write(worktree.join("big.mov"), vec![0; (10 << 20) + 1]).unwrap();
    let refused = json!({ "title": "Log", "path": "refused.txt" });
    assert_eq!(tools.fails("publish", refused).await, "upload_failed");
    for invalid in [
        json!({ "title": " ", "html": "<p>x</p>" }),
        json!({ "title": "Empty", "html": "  " }),
        json!({ "title": "Neither" }),
        json!({ "title": "Both", "html": "<p>x</p>", "path": "refused.txt" }),
        json!({ "title": "Missing", "path": "nowhere.png" }),
        json!({ "title": "Folder", "path": "shots" }),
        json!({ "title": "Too big", "path": "big.mov" }),
    ] {
        assert_eq!(tools.fails("publish", invalid).await, "invalid_arguments");
    }
    assert_eq!(artifacts(&daemon.journal(&primary).await).len(), 2);
    assert_eq!(links.uploads().len(), 3);
}

#[tokio::test]
async fn a_project_that_keeps_artifacts_private_shows_them_without_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let links = Arc::new(Links::default());
    daemon.manager.publish_with(links.clone()).unwrap();
    discover_artifact_project(&daemon, true).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let page = json!({ "title": "Customers", "html": "<p>internal</p>" });
    assert_eq!(tools.ok("publish", page).await, json!({}));
    assert!(links.uploads().is_empty());
    let published = artifacts(&daemon.journal(&primary).await);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].2, None);
    assert_eq!(
        fetched(&daemon, &primary, &published[0].1).await,
        b"<p>internal</p>"
    );
}

#[tokio::test]
async fn apps_fetch_a_react_or_markdown_artifact_rendered_as_the_hub_previews_it() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    // Private: the preview needs no link, nor a hub.
    discover_artifact_project(&daemon, true).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let worktree = daemon.worktree(&primary).await;
    let react = "import { Check } from 'lucide-react';\n\
                 export default () => <p className=\"p-4\"><Check />Done</p>;";
    std::fs::write(worktree.join("App.tsx"), react).unwrap();
    std::fs::write(
        worktree.join("notes.md"),
        "# Plan\n\n<script>alert(1)</script>",
    )
    .unwrap();
    let mut tools = daemon.connect(&primary);
    for (title, path) in [("Card", "App.tsx"), ("Plan", "notes.md")] {
        let input = json!({ "title": title, "path": path });
        assert_eq!(tools.ok("publish", input).await, json!({}));
    }
    let page = json!({ "title": "Page", "html": "<p>as is</p>" });
    assert_eq!(tools.ok("publish", page).await, json!({}));
    let published = artifacts(&daemon.journal(&primary).await);
    let fetch = async |attachment: &Attachment, preview: bool| {
        let fetch = CommandBody::GetAttachment {
            session_id: primary.clone(),
            attachment_id: attachment.attachment_id.clone(),
            preview,
        };
        match daemon.manager.handle(alice(), fetch).await.unwrap() {
            CommandResult::Attachment { media_type, data } => {
                (media_type, String::from_utf8(data.0).unwrap())
            }
            other => panic!("expected an attachment, got {other:?}"),
        }
    };

    let (media_type, page) = fetch(&published[0].1, true).await;
    assert_eq!(media_type, "text/html");
    assert!(page.starts_with("<!doctype html>"), "{page}");
    assert!(page.contains(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline';"
    ));
    assert!(page.contains(".p-4 {") && page.contains("lucide") && page.contains("Done"));
    let (media_type, page) = fetch(&published[1].1, true).await;
    assert_eq!(media_type, "text/html");
    assert!(page.contains("<h1>Plan</h1>"));
    assert!(!page.contains("script-src"));
    // Download and the Code view still get the source; other files come as they are.
    assert_eq!(
        fetch(&published[0].1, false).await,
        (FILE_MEDIA_TYPE.to_owned(), react.to_owned())
    );
    assert_eq!(
        fetch(&published[2].1, true).await,
        (FILE_MEDIA_TYPE.to_owned(), "<p>as is</p>".to_owned())
    );
}

#[tokio::test]
async fn unresolved_artifact_privacy_keeps_the_attachment_local() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let links = Arc::new(Links::default());
    daemon.manager.publish_with(links.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let page = json!({ "title": "Preview", "html": "<p>local</p>" });
    assert_eq!(tools.ok("publish", page.clone()).await, json!({}));

    discover_artifact_project(&daemon, false).await;
    std::fs::rename(
        daemon.repo.join(".git/config"),
        daemon.repo.join(".git/config.saved"),
    )
    .unwrap();
    assert_eq!(tools.ok("publish", page.clone()).await, json!({}));
    daemon.manager.set_projects(&[]).await;
    std::fs::rename(
        daemon.repo.join(".git/config.saved"),
        daemon.repo.join(".git/config"),
    )
    .unwrap();
    assert_eq!(tools.ok("publish", page).await, json!({}));
    assert!(links.uploads().is_empty());
    let published = artifacts(&daemon.journal(&primary).await);
    assert_eq!(published.len(), 3);
    for (_, attachment, url) in published {
        assert_eq!(url, None);
        assert_eq!(
            fetched(&daemon, &primary, &attachment).await,
            b"<p>local</p>"
        );
    }
}

#[tokio::test]
async fn publish_accepts_a_temporary_report_and_refuses_devices() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    discover_artifact_project(&daemon, false).await;
    let links = Arc::new(Links::default());
    daemon.manager.publish_with(links.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let tmp = tempfile::tempdir().unwrap();
    let report = tmp.path().join("report.txt");
    std::fs::write(&report, b"report").unwrap();
    tools
        .ok("publish", json!({ "title": "CI report", "path": report }))
        .await;
    assert_eq!(
        tools
            .fails("publish", json!({ "title": "Device", "path": "/dev/null" }))
            .await,
        "invalid_arguments"
    );
    assert_eq!(
        links.uploads(),
        [("report.txt".to_owned(), "text/plain", b"report".to_vec())]
    );
}

#[tokio::test]
async fn a_published_page_carries_its_tailwind_css_and_icons() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    discover_artifact_project(&daemon, false).await;
    let links = Arc::new(Links::default());
    daemon.manager.publish_with(links.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let worktree = daemon.worktree(&primary).await;
    let head = "<p class=\"p-4 text-sm\"><i data-lucide=\"check\"></i>";
    std::fs::write(worktree.join("page.html"), format!("{head}file</p>")).unwrap();
    std::fs::write(worktree.join("notes.txt"), head).unwrap();
    let mut tools = daemon.connect(&primary);
    for call in [
        json!({ "title": "Inline", "html": format!("{head}inline</p>") }),
        json!({ "title": "File", "path": "page.html" }),
        json!({ "title": "Notes", "path": "notes.txt" }),
    ] {
        tools.ok("publish", call).await;
    }
    let uploads = links.uploads();
    for (upload, text) in [(&uploads[0].2, "inline"), (&uploads[1].2, "file")] {
        let page = String::from_utf8(upload.clone()).unwrap();
        assert!(
            page.starts_with("<style>\n@layer theme, base, utilities;"),
            "{page}"
        );
        assert!(page.contains(".p-4 {"));
        assert!(page.contains("class=\"lucide lucide-check\""));
        assert!(page.ends_with(&format!("</svg>{text}</p>")));
    }
    let unknown = json!({ "title": "Bad", "html": "<i data-lucide=\"no-such\"></i>" });
    assert_eq!(tools.fails("publish", unknown).await, "invalid_arguments");
    assert_eq!(uploads[2].2, head.as_bytes());
    let published = artifacts(&daemon.journal(&primary).await);
    assert_eq!(
        fetched(&daemon, &primary, &published[0].1).await,
        uploads[0].2
    );
}

/// Records the commands agents run, and refuses those it is told to.
#[derive(Default)]
struct Commands {
    ran: Mutex<Vec<(UserId, CommandBody)>>,
}

impl mcp::Control for Commands {
    fn overview(&self) -> mcp::ControlFuture<mcp::Overview> {
        Box::pin(async {
            Ok(mcp::Overview {
                sessions: Vec::new(),
                projects: Vec::new(),
                accounts: Vec::new(),
            })
        })
    }

    fn command(
        &self,
        _: SessionId,
        user_id: UserId,
        command: CommandBody,
    ) -> mcp::ControlFuture<CommandResult> {
        let refused = matches!(command, CommandBody::RestartDaemon);
        self.ran.lock().unwrap().push((user_id, command));
        Box::pin(async move {
            if refused {
                return Err(ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "owners only".into(),
                });
            }
            Ok(CommandResult::Applied)
        })
    }

    fn schedule(
        &self,
        _: SessionId,
        _: UserId,
        _: herder_protocol::ScheduleCommandBody,
    ) -> mcp::ControlFuture<CommandResult> {
        Box::pin(async {
            Ok(CommandResult::Schedules {
                schedules: Vec::new(),
            })
        })
    }
}

#[tokio::test]
async fn agents_drive_the_daemon_as_the_user_who_prompted_their_task() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    assert_eq!(
        tools.fails("overview", json!({})).await,
        "not_allowed",
        "without control, agents cannot drive the daemon"
    );

    let commands = Arc::new(Commands::default());
    daemon.manager.serve_control(commands.clone()).unwrap();
    let overview = tools.ok("overview", json!({})).await;
    assert_eq!(id(&overview["you"]), primary);

    let rename = json!({ "command": {
        "type": "rename_session",
        "session_id": primary.as_str(),
        "title": "Renamed by its agent",
    }});
    assert_eq!(
        tools.ok("command", rename).await,
        json!({ "type": "applied" })
    );
    let restart = json!({ "command": { "type": "restart_daemon" } });
    assert_eq!(tools.fails("command", restart).await, "not_allowed");
    assert_eq!(
        tools
            .fails(
                "command",
                json!({ "command": { "type": "no_such_command" } })
            )
            .await,
        "invalid_arguments"
    );

    // A child acts for whoever prompted its primary.
    let child = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");
    let mut child_tools = daemon.connect(&child);
    let interrupt = json!({ "command": {
        "type": "interrupt",
        "session_id": child.as_str(),
    }});
    child_tools.ok("command", interrupt).await;

    let ran = commands.ran.lock().unwrap();
    assert_eq!(ran.len(), 3);
    assert!(ran.iter().all(|(user_id, _)| user_id == &alice()));
    assert!(
        matches!(&ran[0].1, CommandBody::RenameSession { session_id, .. } if session_id == &primary)
    );
    assert!(matches!(&ran[2].1, CommandBody::Interrupt { session_id } if session_id == &child));
}

#[tokio::test]
async fn agents_act_for_whoever_prompted_their_current_turn() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let commands = Arc::new(Commands::default());
    daemon.manager.serve_control(commands.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let list = json!({ "command": { "type": "get_settings" } });
    let last = || commands.ran.lock().unwrap().last().unwrap().0.clone();
    tools.ok("command", list.clone()).await;
    assert_eq!(last(), alice());

    // Bob prompts the session alice started: its agent, and its child, act for bob.
    let bob = UserId::new("bob");
    daemon.start_as(bob.clone(), &primary).await;
    tools.ok("command", list.clone()).await;
    assert_eq!(last(), bob);
    let child = id(&tools
        .ok("spawn", json!({ "task": "T", "prompt": "Ask." }))
        .await["child"]);
    let request = tools.ok("wait_for", json!({ "timeout_secs": 10 })).await;
    assert_eq!(request["kind"], "request");
    let mut child_tools = daemon.connect(&child);
    child_tools.ok("command", list.clone()).await;
    assert_eq!(last(), bob);

    // Another agent's message starts a turn for no one: the turn still acts for bob.
    let other = daemon.primary(PermissionMode::Ask).await;
    let mut other_tools = daemon.connect(&other);
    let message = json!({ "session_id": primary, "text": "Plan.", "message_id": "m-1" });
    other_tools.ok("send_session", message).await;
    daemon
        .until_n(&primary, 3, |event| {
            matches!(event, EventBody::TurnCompleted { .. })
        })
        .await;
    tools.ok("command", list.clone()).await;
    assert_eq!(last(), bob);

    // Alice prompts again: the agents act for her again.
    daemon.start_as(alice(), &primary).await;
    tools.ok("command", list.clone()).await;
    assert_eq!(last(), alice());
    child_tools.ok("command", list).await;
    assert_eq!(last(), alice());
}

#[tokio::test]
async fn secrets_are_unavailable_on_a_host_without_a_hub() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    assert_eq!(tools.fails("secrets", json!({})).await, "unavailable");
    daemon
        .manager
        .use_secrets(Arc::new(herder_daemon::hub::HostSecrets::default()))
        .unwrap();
    assert_eq!(tools.fails("secrets", json!({})).await, "unavailable");
    assert_eq!(
        tools.fails("secrets", json!({ "set": "prod" })).await,
        "invalid_arguments"
    );
}

#[tokio::test]
async fn a_session_handed_off_here_acts_for_whoever_took_it_over() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let commands = Arc::new(Commands::default());
    daemon.manager.serve_control(commands.clone()).unwrap();
    // Its prompts so far are by a user of the host it ran on, unknown here.
    let elsewhere = UserId::new("user-of-another-host");
    let session = daemon.create_with(PermissionMode::Ask).await;
    daemon.start_as(elsewhere.clone(), &session).await;
    let mut tools = daemon.connect(&session);
    let settings = json!({ "command": { "type": "get_settings" } });
    tools.ok("command", settings.clone()).await;
    assert_eq!(commands.ran.lock().unwrap().last().unwrap().0, elsewhere);

    let mut store = Store::open(dir.path().join("herder.db")).unwrap();
    store
        .append(NewEvent {
            session_id: session.clone(),
            at: Timestamp::now(),
            by: Some(alice()),
            body: EventBody::SessionForked {
                from_session: SessionId::new("original"),
                from_host: HostId::new("host-a"),
            },
        })
        .unwrap();
    tools.ok("command", settings).await;
    assert_eq!(commands.ran.lock().unwrap().last().unwrap().0, alice());
}

/// A PEM key as an App Store Connect `.p8` holds one; no journal, log or result may hold it.
const KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIGTAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBHkwdwIBAQQgSECRETMARKER\n-----END PRIVATE KEY-----\n";

/// A daemon linked to a hub with Secrets on, and a session of it in a turn that hangs, so
/// its agent can call `store_secret`.
async fn storing(dir: &Path) -> (Daemon, SessionId) {
    let daemon = Daemon::open(dir).await;
    let secrets = Arc::new(herder_daemon::hub::HostSecrets::default());
    secrets.set_linked(true);
    daemon.manager.use_secrets(secrets).unwrap();
    let session = daemon.primary(PermissionMode::FullAccess).await;
    let hang = CommandBody::SendPrompt {
        session_id: session.clone(),
        text: "Hang.".into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    daemon.manager.handle(alice(), hang).await.unwrap();
    daemon
        .until_n(&session, 2, |event| {
            matches!(event, EventBody::TurnStarted { .. })
        })
        .await;
    (daemon, session)
}

/// The open `store_secret` approval of `session`, with what it shows.
async fn store_request(
    daemon: &Daemon,
    session: &SessionId,
) -> (ApprovalId, herder_protocol::SecretStoreRequest) {
    daemon
        .until(session, |event| {
            matches!(
                event,
                EventBody::ApprovalRequested {
                    secret: Some(_),
                    ..
                }
            )
        })
        .await;
    last(&daemon.journal(session).await, |event| match &event.body {
        EventBody::ApprovalRequested {
            approval_id,
            secret: Some(secret),
            routed_to: Route::User,
            ..
        } => Some((approval_id.clone(), secret.clone())),
        _ => None,
    })
}

/// Whether any file under `dir` holds `text`: the journal's database, its WAL, and anything
/// else the daemon wrote.
fn anywhere(dir: &Path, text: &str) -> bool {
    std::fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return anywhere(&path, text);
        }
        let bytes = std::fs::read(&path).unwrap_or_default();
        bytes
            .windows(text.len())
            .any(|window| window == text.as_bytes())
    })
}

#[tokio::test]
async fn an_agent_stores_a_file_as_a_secret_once_an_owner_allows_it() {
    let dir = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let key = downloads.path().join("AuthKey_X.p8");
    std::fs::write(&key, KEY).unwrap();
    let (daemon, session) = storing(dir.path()).await;
    let mut tools = daemon.connect(&session);
    let arguments = json!({
        "set": "personal",
        "name": "ASC_PRIVATE_KEY",
        "description": "App Store Connect API key",
        "from_file": key.to_str().unwrap(),
        "delete_file_after": true,
    });
    let call = tokio::spawn(async move { tools.call("store_secret", arguments).await });

    let (approval_id, request) = store_request(&daemon, &session).await;
    assert_eq!(request.path, key.to_str().unwrap());
    assert_eq!(request.bytes, KEY.len() as u64);
    assert_eq!(request.fingerprint.len(), 8);
    assert_eq!(
        (request.set.as_str(), request.name.as_str()),
        ("personal", "ASC_PRIVATE_KEY")
    );
    assert_eq!(daemon.status(&session).await, SessionStatus::NeedsYou);

    // Only an owner's app allows it, by putting the value on the hub.
    let allow = CommandBody::AnswerApproval {
        session_id: session.clone(),
        approval_id: approval_id.clone(),
        decision: ApprovalDecision::Allow,
    };
    let refused = daemon.manager.handle(alice(), allow).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::BadRequest);
    let take = CommandBody::GetSecretToStore {
        session_id: session.clone(),
        approval_id: approval_id.clone(),
    };
    let Ok(CommandResult::SecretToStore { value }) = daemon
        .manager
        .handle_once(alice(), command_id(), take)
        .await
    else {
        panic!("expected the value");
    };
    assert_eq!(value.expose(), KEY, "newlines and all");
    assert!(key.exists(), "the file stays until the hub stored it");
    daemon
        .user_answers(CommandBody::ConfirmSecretStored {
            session_id: session.clone(),
            approval_id: approval_id.clone(),
            set: "work".into(),
            assertion: None,
        })
        .await;

    let result = call.await.unwrap();
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        result.structured_content.unwrap(),
        json!({
            "set": "work",
            "name": "ASC_PRIVATE_KEY",
            "bytes": KEY.len(),
            "fingerprint": request.fingerprint,
            "file_deleted": true,
        })
    );
    assert!(!result.content[0].text.contains("SECRETMARKER"));
    assert!(!key.exists());
    let journal = daemon.journal(&session).await;
    assert!(journal.iter().any(|event| matches!(
        &event.body,
        EventBody::ApprovalResolved { approval_id: id, decision: ApprovalOutcome::Allow, .. }
            if *id == approval_id
    )));
    assert_eq!(daemon.status(&session).await, SessionStatus::Running);
    assert!(!anywhere(dir.path(), "SECRETMARKER"));

    // It is no longer open.
    let again = CommandBody::GetSecretToStore {
        session_id: session.clone(),
        approval_id,
    };
    let gone = daemon.manager.handle(alice(), again).await.unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn a_denied_store_secret_stores_nothing_and_keeps_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let key = downloads.path().join("AuthKey_X.p8");
    std::fs::write(&key, KEY).unwrap();
    let (daemon, session) = storing(dir.path()).await;
    let mut tools = daemon.connect(&session);
    let arguments = json!({
        "set": "personal",
        "name": "ASC_PRIVATE_KEY",
        "description": "App Store Connect API key",
        "from_file": key.to_str().unwrap(),
        "delete_file_after": true,
    });
    let call = tokio::spawn(async move {
        let result = tools.call("store_secret", arguments).await;
        (tools, result)
    });
    let (approval_id, _) = store_request(&daemon, &session).await;
    daemon
        .user_answers(CommandBody::AnswerApproval {
            session_id: session.clone(),
            approval_id: approval_id.clone(),
            decision: ApprovalDecision::Deny,
        })
        .await;
    let (mut tools, result) = call.await.unwrap();
    assert!(result.is_error);
    let error: Value = serde_json::from_str(&result.content[0].text).unwrap();
    assert_eq!(error["code"], "not_allowed");
    assert!(key.exists());
    let confirm = CommandBody::ConfirmSecretStored {
        session_id: session.clone(),
        approval_id,
        set: "personal".into(),
        assertion: None,
    };
    let late = daemon.manager.handle(alice(), confirm).await.unwrap_err();
    assert_eq!(late.code, ErrorCode::NotFound);

    // What it refuses before asking anyone.
    let store = |from_file: &str| {
        json!({
            "set": "personal",
            "name": "ASC_PRIVATE_KEY",
            "description": "",
            "from_file": from_file,
        })
    };
    let mut typed = store(key.to_str().unwrap());
    typed["value"] = json!("typed in the chat");
    assert_eq!(
        tools.fails("store_secret", typed).await,
        "invalid_arguments"
    );
    let large = downloads.path().join("large");
    std::fs::write(
        &large,
        "k".repeat(herder_protocol::MAX_SECRET_VALUE_BYTES + 1),
    )
    .unwrap();
    assert_eq!(
        tools
            .fails("store_secret", store(large.to_str().unwrap()))
            .await,
        "invalid_arguments"
    );
    assert_eq!(
        tools.fails("store_secret", store("missing.p8")).await,
        "invalid_arguments"
    );
    assert!(!anywhere(dir.path(), "SECRETMARKER"));
}

#[tokio::test]
async fn store_secret_is_unavailable_on_a_host_without_a_hub() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let store = json!({
        "set": "personal",
        "name": "KEY",
        "description": "",
        "from_file": "key.p8",
    });
    assert_eq!(tools.fails("store_secret", store).await, "unavailable");
}

/// The open `request_secret` approval of `session`, with what it shows.
async fn secret_request(
    daemon: &Daemon,
    session: &SessionId,
) -> (ApprovalId, String, herder_protocol::SecretRequest) {
    daemon
        .until(session, |event| {
            matches!(
                event,
                EventBody::ApprovalRequested {
                    secret_request: Some(_),
                    ..
                }
            )
        })
        .await;
    last(&daemon.journal(session).await, |event| match &event.body {
        EventBody::ApprovalRequested {
            approval_id,
            summary,
            secret: None,
            secret_request: Some(request),
            routed_to: Route::User,
            ..
        } => Some((approval_id.clone(), summary.clone(), request.clone())),
        _ => None,
    })
}

/// What the owner types into the app for a `request_secret`: it goes to the hub, never
/// through the host.
const TYPED: &str = "github_pat_SECRETMARKER";

#[tokio::test]
async fn an_agent_asks_for_a_secret_and_learns_only_that_an_owner_stored_it() {
    let dir = tempfile::tempdir().unwrap();
    let (daemon, session) = storing(dir.path()).await;
    let mut tools = daemon.connect(&session);
    let arguments = json!({
        "set": "coingate",
        "name": "GITHUB_SIEM_PAT",
        "description": "GitHub fine-grained PAT, read-only on the org audit log",
    });
    let call = tokio::spawn(async move { tools.call("request_secret", arguments).await });

    let (approval_id, summary, request) = secret_request(&daemon, &session).await;
    assert_eq!(
        request,
        herder_protocol::SecretRequest {
            set: "coingate".into(),
            name: "GITHUB_SIEM_PAT".into(),
            description: "GitHub fine-grained PAT, read-only on the org audit log".into(),
            replaces: false,
        }
    );
    assert_eq!(summary, "Supply the secret GITHUB_SIEM_PAT in coingate");
    assert_eq!(daemon.status(&session).await, SessionStatus::NeedsYou);

    // Only an owner's app answers it, by putting the value on the hub; the host holds none
    // to hand over.
    let allow = CommandBody::AnswerApproval {
        session_id: session.clone(),
        approval_id: approval_id.clone(),
        decision: ApprovalDecision::Allow,
    };
    let refused = daemon.manager.handle(alice(), allow).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::BadRequest);
    let take = CommandBody::GetSecretToStore {
        session_id: session.clone(),
        approval_id: approval_id.clone(),
    };
    let none = daemon.manager.handle(alice(), take).await.unwrap_err();
    assert_eq!(none.code, ErrorCode::NotFound);
    daemon
        .user_answers(CommandBody::ConfirmSecretStored {
            session_id: session.clone(),
            approval_id: approval_id.clone(),
            set: "work".into(),
            assertion: None,
        })
        .await;

    let result = call.await.unwrap();
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        result.structured_content.unwrap(),
        json!({ "outcome": "stored", "set": "work", "name": "GITHUB_SIEM_PAT" })
    );
    let journal = daemon.journal(&session).await;
    assert!(journal.iter().any(|event| matches!(
        &event.body,
        EventBody::ApprovalResolved { approval_id: id, decision: ApprovalOutcome::Allow, .. }
            if *id == approval_id
    )));
    assert_eq!(daemon.status(&session).await, SessionStatus::Running);
    assert!(!anywhere(dir.path(), TYPED));

    // It is no longer open.
    let again = CommandBody::ConfirmSecretStored {
        session_id: session.clone(),
        approval_id,
        set: "work".into(),
        assertion: None,
    };
    let gone = daemon.manager.handle(alice(), again).await.unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn a_declined_request_secret_tells_the_agent_and_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (daemon, session) = storing(dir.path()).await;
    let mut tools = daemon.connect(&session);
    let arguments = json!({ "set": "coingate", "name": "GITHUB_SIEM_PAT" });
    let call = tokio::spawn(async move {
        let result = tools.call("request_secret", arguments).await;
        (tools, result)
    });
    let (approval_id, _, request) = secret_request(&daemon, &session).await;
    assert_eq!(request.description, "");
    daemon
        .user_answers(CommandBody::AnswerApproval {
            session_id: session.clone(),
            approval_id: approval_id.clone(),
            decision: ApprovalDecision::Deny,
        })
        .await;
    let (mut tools, result) = call.await.unwrap();
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        result.structured_content.unwrap(),
        json!({ "outcome": "declined", "set": "coingate", "name": "GITHUB_SIEM_PAT" })
    );
    let confirm = CommandBody::ConfirmSecretStored {
        session_id: session.clone(),
        approval_id,
        set: "coingate".into(),
        assertion: None,
    };
    let late = daemon.manager.handle(alice(), confirm).await.unwrap_err();
    assert_eq!(late.code, ErrorCode::NotFound);

    // What it refuses before asking anyone.
    for refused in [
        json!({ "set": "coingate", "name": "github_pat" }),
        json!({ "set": "Coin Gate", "name": "GITHUB_SIEM_PAT" }),
        json!({ "set": "coingate", "name": "GITHUB_SIEM_PAT", "description": "two\nlines" }),
        json!({ "set": "coingate", "name": "GITHUB_SIEM_PAT", "value": TYPED }),
    ] {
        assert_eq!(
            tools.fails("request_secret", refused).await,
            "invalid_arguments"
        );
    }
    assert!(!anywhere(dir.path(), TYPED));
}

#[tokio::test]
async fn request_secret_is_unavailable_on_a_host_without_a_hub() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let request = json!({ "set": "coingate", "name": "GITHUB_SIEM_PAT" });
    assert_eq!(tools.fails("request_secret", request).await, "unavailable");
}

fn command_id() -> herder_protocol::CommandId {
    herder_protocol::CommandId::new("take-1")
}

/// A daemon's [`mcp::Control`] whose hub keeps jobs in memory, as the hub would: changes are
/// for owners only, as the real control authorizes them, and every command is recorded with
/// the user it ran for.
#[derive(Default)]
struct FakeHub {
    jobs: Mutex<Vec<herder_protocol::Schedule>>,
    ran: Mutex<Vec<(UserId, herder_protocol::ScheduleCommandBody)>>,
    /// Users who are members, not owners.
    members: Vec<UserId>,
    /// Refuses every command as a host without a hub does.
    no_hub: bool,
}

impl FakeHub {
    fn summary(job: &herder_protocol::Schedule) -> herder_protocol::ScheduleSummary {
        herder_protocol::ScheduleSummary {
            schedule: job.clone(),
            next_fire: None,
            last_run: None,
        }
    }

    fn apply(
        &self,
        user_id: &UserId,
        command: herder_protocol::ScheduleCommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        use herder_protocol::{
            RunId, RunState, Schedule, ScheduleCommandBody as Body, ScheduleId, ScheduleRun,
        };
        let refuse = |code, message: &str| ErrorInfo {
            code,
            message: message.into(),
        };
        if self.no_hub {
            return Err(refuse(ErrorCode::Unsupported, "scheduling needs a hub"));
        }
        let reads = matches!(command, Body::ListSchedules | Body::GetSchedule { .. });
        if !reads && self.members.contains(user_id) {
            return Err(refuse(
                ErrorCode::Forbidden,
                "changing the hub's scheduled jobs is for its owners only",
            ));
        }
        let mut jobs = self.jobs.lock().unwrap();
        let found =
            |jobs: &[Schedule], id: &ScheduleId| jobs.iter().position(|job| &job.schedule_id == id);
        let shown = |job: &Schedule| CommandResult::Schedule {
            schedule: Box::new(Self::summary(job)),
            runs: Vec::new(),
        };
        let unknown = || refuse(ErrorCode::NotFound, "no such job");
        Ok(match command {
            Body::AddSchedule { spec } => {
                if spec.timezone == "Mars/Olympus" {
                    return Err(refuse(
                        ErrorCode::BadRequest,
                        "unknown timezone Mars/Olympus",
                    ));
                }
                let job = Schedule {
                    schedule_id: ScheduleId::new(format!("job-{}", jobs.len() + 1)),
                    spec,
                    paused: false,
                    created_by: user_id.clone(),
                    created_at: Timestamp::now(),
                };
                jobs.push(job.clone());
                shown(&job)
            }
            Body::ListSchedules => CommandResult::Schedules {
                schedules: jobs.iter().map(Self::summary).collect(),
            },
            Body::GetSchedule { schedule_id } => {
                let at = found(&jobs, &schedule_id).ok_or_else(unknown)?;
                shown(&jobs[at])
            }
            Body::EditSchedule { schedule_id, spec } => {
                let at = found(&jobs, &schedule_id).ok_or_else(unknown)?;
                jobs[at].spec = spec;
                shown(&jobs[at])
            }
            Body::PauseSchedule {
                schedule_id,
                paused,
            } => {
                let at = found(&jobs, &schedule_id).ok_or_else(unknown)?;
                jobs[at].paused = paused;
                shown(&jobs[at])
            }
            Body::RunSchedule { schedule_id } => {
                found(&jobs, &schedule_id).ok_or_else(unknown)?;
                CommandResult::ScheduleRun {
                    run: ScheduleRun {
                        run_id: RunId::new("run-1"),
                        run_for: herder_protocol::RunFor::Job(schedule_id),
                        fired_at: Timestamp::now(),
                        state: RunState::Pending,
                        host_id: None,
                        session_id: None,
                        lease_until: None,
                        ended_at: None,
                        message: None,
                    },
                }
            }
            Body::DeleteSchedule { schedule_id } => {
                let at = found(&jobs, &schedule_id).ok_or_else(unknown)?;
                jobs.remove(at);
                CommandResult::Applied
            }
            // The schedule tool carries no placement command.
            Body::PlaceSession { .. } | Body::ListPlacements | Body::CancelPlacement { .. } => {
                return Err(refuse(ErrorCode::BadRequest, "not a schedule command"));
            }
        })
    }
}

impl mcp::Control for FakeHub {
    fn overview(&self) -> mcp::ControlFuture<mcp::Overview> {
        Box::pin(async {
            Ok(mcp::Overview {
                sessions: Vec::new(),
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
        user_id: UserId,
        command: herder_protocol::ScheduleCommandBody,
    ) -> mcp::ControlFuture<CommandResult> {
        self.ran
            .lock()
            .unwrap()
            .push((user_id.clone(), command.clone()));
        let result = self.apply(&user_id, command);
        Box::pin(async move { result })
    }
}

/// An agent schedules a job for the person who prompted it, as the CLI would, and manages it
/// with every action; what it leaves out is defaulted, and `edit` keeps what it does not name.
#[tokio::test]
async fn an_agent_schedules_and_manages_a_job_for_the_user_who_prompted_it() {
    use herder_protocol::{ScheduleCommandBody as Body, ScheduleTime};
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let hub = Arc::new(FakeHub::default());
    daemon.manager.serve_control(hub.clone()).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);

    let created = tools
        .ok(
            "schedule",
            json!({
                "action": "create",
                "name": "Nightly fixes",
                "prompt": "Find fixes and open a PR for each.",
                "cron": "0 3 * * *",
                "project_id": "github.com/herder-sh/herder",
                "needs": ["macos"],
            }),
        )
        .await;
    assert_eq!(created["type"], "schedule");
    assert_eq!(created["schedule"]["schedule_id"], "job-1");
    let (by, Body::AddSchedule { spec }) = hub.ran.lock().unwrap()[0].clone() else {
        panic!("not an add_schedule");
    };
    assert_eq!(by, alice());
    assert_eq!(spec.when, ScheduleTime::Cron("0 3 * * *".into()));
    let system = jiff::tz::TimeZone::system();
    assert_eq!(spec.timezone, system.iana_name().unwrap_or("UTC"));
    assert_eq!(spec.deadline_secs, 12 * 60 * 60);
    assert_eq!(spec.needs, vec![herder_protocol::Need::Macos]);

    // `edit` changes the fields it names and keeps the rest.
    let edited = tools
        .ok(
            "schedule",
            json!({ "action": "edit", "schedule_id": "job-1", "cron": "30 4 * * 1-5", "timezone": "Europe/Vilnius" }),
        )
        .await;
    assert_eq!(
        edited["schedule"]["when"],
        json!({ "cron": "30 4 * * 1-5" })
    );
    assert_eq!(edited["schedule"]["timezone"], "Europe/Vilnius");
    assert_eq!(edited["schedule"]["name"], "Nightly fixes");
    assert_eq!(edited["schedule"]["needs"], json!(["macos"]));

    let job = || json!({ "schedule_id": "job-1" });
    let with = |action: &str| {
        let mut call = job();
        call["action"] = action.into();
        call
    };
    let paused = tools.ok("schedule", with("pause")).await;
    assert_eq!(paused["schedule"]["paused"], true);
    let resumed = tools.ok("schedule", with("resume")).await;
    assert!(resumed["schedule"].get("paused").is_none(), "{resumed}");
    let shown = tools.ok("schedule", with("show")).await;
    assert_eq!(
        shown["schedule"]["prompt"],
        "Find fixes and open a PR for each."
    );
    let fired = tools.ok("schedule", with("run")).await;
    assert_eq!(fired["type"], "run");
    assert_eq!(fired["run"]["state"], "pending");
    let listed = tools.ok("schedule", json!({ "action": "list" })).await;
    assert_eq!(listed["schedules"].as_array().unwrap().len(), 1);
    assert_eq!(
        tools.ok("schedule", with("delete")).await,
        json!({ "type": "deleted", "schedule_id": "job-1" })
    );
    assert_eq!(tools.fails("schedule", with("show")).await, "not_found");

    // What the agent gets wrong is its to fix, before the hub is asked or as the hub says.
    let before = hub.ran.lock().unwrap().len();
    for wrong in [
        json!({ "action": "create", "name": "N", "prompt": "P" }),
        json!({ "action": "create", "name": "N", "cron": "0 3 * * *", "project_id": "p" }),
        json!({ "action": "create", "name": "N", "prompt": "P", "cron": "0 3 * * *", "at": "2027-01-15T07:30:00Z", "project_id": "p" }),
        json!({ "action": "show" }),
        json!({ "action": "pause", "schedule_id": "job-1", "name": "N" }),
        json!({ "action": "list", "schedule_id": "job-1" }),
        // A session with no project names one.
        json!({ "action": "create", "name": "N", "prompt": "P", "cron": "0 3 * * *" }),
    ] {
        assert_eq!(
            tools.fails("schedule", wrong.clone()).await,
            "invalid_arguments",
            "{wrong}"
        );
    }
    assert_eq!(hub.ran.lock().unwrap().len(), before);
    let mars = json!({ "action": "create", "name": "N", "prompt": "P", "cron": "0 3 * * *", "project_id": "p", "timezone": "Mars/Olympus" });
    assert_eq!(tools.fails("schedule", mars).await, "invalid_arguments");
}

/// A member's session reads the jobs but changes none, and a host without a hub tells its
/// agent scheduling needs one.
#[tokio::test]
async fn a_members_session_is_refused_and_a_host_without_a_hub_says_scheduling_needs_one() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let create = json!({
        "action": "create",
        "name": "Nightly fixes",
        "prompt": "Fix things.",
        "cron": "0 3 * * *",
        "project_id": "github.com/herder-sh/herder",
    });
    // Without control, agents drive nothing.
    assert_eq!(tools.fails("schedule", create.clone()).await, "not_allowed");
    let hub = Arc::new(FakeHub {
        members: vec![alice()],
        ..FakeHub::default()
    });
    daemon.manager.serve_control(hub.clone()).unwrap();
    assert_eq!(tools.fails("schedule", create.clone()).await, "not_allowed");
    let listed = tools.ok("schedule", json!({ "action": "list" })).await;
    assert_eq!(listed, json!({ "type": "schedules", "schedules": [] }));
    assert!(hub.jobs.lock().unwrap().is_empty());

    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::open(dir.path()).await;
    let hubless = Arc::new(FakeHub {
        no_hub: true,
        ..FakeHub::default()
    });
    daemon.manager.serve_control(hubless).unwrap();
    let primary = daemon.primary(PermissionMode::Ask).await;
    let mut tools = daemon.connect(&primary);
    let result = tools.call("schedule", create).await;
    assert!(result.is_error);
    let error: Value = serde_json::from_str(&result.content[0].text).unwrap();
    assert_eq!(error["code"], "unavailable");
    assert!(
        error["message"].as_str().unwrap().contains("needs a hub"),
        "{error}"
    );
}
