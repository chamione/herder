//! Forking a session: host A runs a session that is mid-turn, and its owner forks it onto host
//! B from the hub, images included: a terminal signed in to both with `herder login` reads
//! the session there and relays it to B, which never reads the hub itself. B goes on with the
//! fork, while A's session stays as it is; A forks it too, from its own journal. Hosts and hub
//! run in process over TLS on localhost, each on its own runtime.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herder_adapters::fake::FakeAdapter;
use herder_adapters::{Adapter, StartFuture, StartRequest};
use herder_client_core::Client;
use herder_daemon::Fanout;
use herder_daemon::auth::authenticator;
use herder_daemon::auth::{Auth, PAIRING_TTL};
use herder_daemon::config::{HubConfig, Retention};
use herder_daemon::hub::{HubStore, LIVENESS_TIMEOUT, Replicator, Server, WakeOnEvent};
use herder_daemon::login::Logins;
use herder_daemon::session::fork::Forks;
use herder_daemon::session::{AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup};
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::{Worktrees, checkpoint};
use herder_daemon::ws::Identity;
use herder_protocol::{
    AccountId, Attachment, AttachmentId, Bytes, CommandBody, CommandResult, ErrorCode, Event,
    EventBody, FILE_MEDIA_TYPE, HistoryPart, HostId, Image, ItemBody, PermissionMode, Project,
    ProjectId, Provider, Relay, Role, RunId, RunRef, ScheduleId, SessionId, SessionStatus, TurnId,
    UserId,
};
use herder_store::Store;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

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

    /// Runs `task` on this runtime and waits for its result.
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
    _runtime: Runtime,
    config: HubConfig,
    auth: Arc<Auth>,
    /// Its owner's app, which approves the terminal's `herder login`.
    owner: Identity,
}

impl Hub {
    async fn start(dir: &Path) -> Self {
        let runtime = Runtime::new();
        let dir = dir.to_owned();
        let (addr, fingerprint, auth) = runtime
            .run(async move {
                std::fs::create_dir_all(dir.join("tls")).unwrap();
                let tls = herder_daemon::ws::Tls::load_or_create(&dir.join("tls"), "hub").unwrap();
                let auth = Arc::new(Auth::open(&dir).unwrap());
                let store = HubStore::open(dir.join("hub.db")).unwrap();
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let fingerprint = tls.fingerprint().to_owned();
                let host = herder_daemon::ws::Host {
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
                (addr, fingerprint, auth)
            })
            .await;
        // Images are backed up, so a recovered session has them.
        let config = HubConfig {
            attachments: true,
            ..HubConfig::new(addr.to_string(), fingerprint, None)
        };
        let (_, owner) = authenticator::enroll(&auth, "alice", Role::Owner, "fp-alice-app");
        Self {
            _runtime: runtime,
            config,
            auth,
            owner,
        }
    }

    /// Where a host replicates to, pairing as the host-only device `host`.
    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig {
            pairing_code: Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
            ..self.config.clone()
        }
    }
}

fn fake() -> Provider {
    Provider::Other("fake".into())
}

fn project() -> ProjectId {
    ProjectId::new("github.com/org/app")
}

fn alice() -> UserId {
    UserId::new("alice")
}

/// Plays a fake script and keeps every start's seed.
struct Seeds {
    adapter: FakeAdapter,
    seeds: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Adapter for Seeds {
    fn accepts_images(&self) -> bool {
        true
    }

    fn start(&self, request: StartRequest) -> StartFuture {
        let texts = request
            .seed
            .iter()
            .filter_map(|item| match &item.body {
                ItemBody::UserMessage { text, .. } | ItemBody::AssistantMessage { text } => {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect();
        self.seeds.lock().unwrap().push(texts);
        self.adapter.start(request)
    }
}

/// A host daemon: the fake provider on one account, a clone of the project, checkpoints, a
/// replicator, forks, and the WebSocket server its owner `alice` reaches it on.
struct HostDaemon {
    runtime: Runtime,
    sessions: SessionManager,
    repo: PathBuf,
    seeds: Arc<Mutex<Vec<Vec<String>>>>,
    auth: Arc<Auth>,
    /// Its owner's app, which approves the terminal's `herder login`.
    owner: Identity,
    address: String,
    fingerprint: String,
}

impl HostDaemon {
    async fn start(dir: &Path, host: &str, account: &str, script: &str, hub: HubConfig) -> Self {
        let runtime = Runtime::new();
        let (dir, host, account) = (dir.to_owned(), host.to_owned(), account.to_owned());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/session")
            .join(script);
        let seeds = Arc::new(Mutex::new(Vec::new()));
        let repo = dir.join("app");
        let started = {
            let (seeds, repo) = (Arc::clone(&seeds), repo.clone());
            runtime.run(async move {
                let mut adapters = Adapters::new();
                let adapter = Seeds {
                    adapter: FakeAdapter::new(script),
                    seeds,
                };
                adapters.register(fake(), Arc::new(adapter));
                let mut accounts = Accounts::new();
                accounts.insert(
                    AccountId::new(account),
                    AccountConfig {
                        provider: fake(),
                        label: "Account".into(),
                        config_dir: Some(dir.join("account")),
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
                let prefix = if host == "host-a" { "turn" } else { "b-turn" };
                let turns = AtomicU64::new(0);
                let setup = Setup {
                    store: Store::open(dir.join("herder.db")).unwrap(),
                    adapters,
                    accounts,
                    sink,
                    turn_ids: Box::new(move || {
                        TurnId::new(format!(
                            "{prefix}-{}",
                            turns.fetch_add(1, Ordering::SeqCst) + 1
                        ))
                    }),
                    worktrees: Worktrees::new(dir.join("worktrees")),
                    attachments: dir.join("attachments"),
                    chats: dir.join("chats"),
                };
                let shutdown = CancellationToken::new();
                let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
                sessions
                    .checkpoint_turns(checkpoint::Config {
                        dir: dir.join("checkpoints"),
                        keep: checkpoint::KEEP,
                        push_timeout: TIMEOUT,
                    })
                    .unwrap();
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
                let me = herder_daemon::ws::Host {
                    id: HostId::new(&host),
                    name: host.clone(),
                };
                let replicator = Replicator {
                    hub: hub.clone(),
                    device: Replicator::device_key(&dir).unwrap(),
                    host: me.clone(),
                    sessions: sessions.clone(),
                    changed,
                    secrets: Default::default(),
                    commands: Arc::default(),
                    relayed: Arc::default(),
                    route: herder_daemon::hub::route::HubRoute::new(dir.to_path_buf(), None),
                };
                tokio::spawn(replicator.run(shutdown.clone()));
                sessions
                    .fork_from(Forks {
                        host: me.id.clone(),
                    })
                    .unwrap();
                std::fs::create_dir_all(dir.join("tls")).unwrap();
                let tls = herder_daemon::ws::Tls::load_or_create(&dir.join("tls"), &host).unwrap();
                let fingerprint = tls.fingerprint().to_owned();
                let auth = Arc::new(Auth::open(&dir).unwrap());
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap().to_string();
                let terminals = Terminals::new(Arc::clone(&fanout), PathBuf::from("/bin/sh"));
                let server = herder_daemon::ws::Server::new(
                    tls,
                    Arc::clone(&auth),
                    fanout,
                    sessions.clone(),
                    terminals,
                    Logins::default(),
                    me,
                );
                tokio::spawn(server.run(vec![listener], shutdown));
                (sessions, auth, address, fingerprint)
            })
        };
        let (sessions, auth, address, fingerprint) = started.await;
        let (_, owner) = authenticator::enroll(&auth, "alice", Role::Owner, "fp-alice-app");
        Self {
            runtime,
            sessions,
            repo,
            seeds,
            auth,
            owner,
            address,
            fingerprint,
        }
    }

    async fn handle(
        &self,
        command: CommandBody,
    ) -> Result<CommandResult, herder_protocol::ErrorInfo> {
        self.handle_as(alice(), command).await
    }

    /// Runs `command` for `user_id`, a user of this host.
    async fn handle_as(
        &self,
        user_id: UserId,
        command: CommandBody,
    ) -> Result<CommandResult, herder_protocol::ErrorInfo> {
        let sessions = self.sessions.clone();
        self.runtime
            .run(async move { sessions.handle(user_id, command).await })
            .await
    }

    async fn prompt(
        &self,
        session_id: &SessionId,
        text: &str,
    ) -> Result<CommandResult, herder_protocol::ErrorInfo> {
        self.prompt_with(session_id, text, Vec::new()).await
    }

    async fn prompt_with(
        &self,
        session_id: &SessionId,
        text: &str,
        images: Vec<Image>,
    ) -> Result<CommandResult, herder_protocol::ErrorInfo> {
        self.handle(CommandBody::SendPrompt {
            session_id: session_id.clone(),
            text: text.into(),
            images,
            files: Vec::new(),
        })
        .await
    }

    /// The bytes of every image `journal` names, as this host answers `get_attachment`.
    async fn images(&self, session_id: &SessionId, journal: &[Event]) -> Vec<Image> {
        let mut images = Vec::new();
        for event in journal {
            let EventBody::ItemAdded { item } = &event.body else {
                continue;
            };
            let ItemBody::UserMessage { attachments, .. } = &item.body else {
                continue;
            };
            for attachment in attachments {
                let fetched = self
                    .handle(CommandBody::GetAttachment {
                        session_id: session_id.clone(),
                        attachment_id: attachment.attachment_id.clone(),
                        preview: false,
                    })
                    .await;
                let Ok(CommandResult::Attachment { media_type, data }) = fetched else {
                    panic!("expected an image, got {fetched:?}");
                };
                images.push(Image { media_type, data });
            }
        }
        images
    }

    /// Forks a session onto this host as a client's `fork_session` does; returns the fork.
    async fn fork(&self, session_id: &SessionId) -> SessionId {
        let forked = self
            .handle(CommandBody::ForkSession {
                session_id: session_id.clone(),
                account_id: None,
                relay: None,
            })
            .await
            .unwrap();
        let CommandResult::SessionForked {
            session_id: fork,
            forked_from,
            ..
        } = forked
        else {
            panic!("expected a fork, got {forked:?}");
        };
        assert_eq!(forked_from, *session_id);
        assert_ne!(fork, *session_id);
        fork
    }

    async fn journal(&self, session_id: &SessionId) -> Vec<Event> {
        let (sessions, session_id) = (self.sessions.clone(), session_id.clone());
        self.runtime
            .run(async move { sessions.read_since(&session_id, 0, 10_000).await.unwrap() })
            .await
    }

    /// Waits until the session's journal has an event `done` accepts; returns the journal.
    async fn journal_until(
        &self,
        session_id: &SessionId,
        done: impl Fn(&EventBody) -> bool,
    ) -> Vec<Event> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let journal = self.journal(session_id).await;
            if journal.iter().any(|event| done(&event.body)) {
                return journal;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out; the journal is {:#?}",
                journal.iter().map(|e| &e.body).collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Runs git in `dir`, panicking on failure; returns trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A bare `origin` with one commit on `main`, cloned as `<host>/app` for each host.
fn clones(root: &Path, hosts: &[&Path]) {
    let origin = root.join("origin.git");
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(
        root,
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            "origin.git",
        ],
    );
    git(&seed, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(seed.join("README"), "app\n").unwrap();
    git(&seed, &["add", "README"]);
    git(&seed, &["commit", "--quiet", "-m", "init"]);
    git(
        &seed,
        &["push", "--quiet", origin.to_str().unwrap(), "main"],
    );
    for host in hosts {
        std::fs::create_dir_all(host).unwrap();
        git(host, &["clone", "--quiet", origin.to_str().unwrap(), "app"]);
    }
}

fn status(journal: &[Event]) -> Option<SessionStatus> {
    journal.iter().rev().find_map(|event| match event.body {
        EventBody::SessionStatusChanged { status, .. } => Some(status),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_forks_onto_another_host_from_the_hub_and_onto_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    clones(tmp.path(), &[&a_dir, &b_dir]);
    let hub = Hub::start(&tmp.path().join("hub")).await;

    // Host A: a first turn completes and is checkpointed to origin, a second is still running.
    let a = HostDaemon::start(
        &a_dir,
        "host-a",
        "a-account",
        "fork_a.jsonl",
        hub.host_config("host-a"),
    )
    .await;
    // A scheduled job's run, as a host starts one for its hub.
    let run = RunRef {
        schedule_id: ScheduleId::new("nightly"),
        run_id: RunId::new("run-1"),
    };
    let create = CommandBody::CreateSession {
        repo: None,
        project_id: Some(project()),
        branch: None,
        account_id: Some(AccountId::new("a-account")),
        provider: None,
        model: None,
        permission_mode: Some(PermissionMode::Ask),
        failover_pin: None,
        chat: false,
    };
    let sessions = a.sessions.clone();
    let created = a
        .runtime
        .run(async move { sessions.handle_from(alice(), create, None, Some(run)).await })
        .await
        .unwrap();
    let CommandResult::SessionCreated { session_id } = created else {
        panic!("expected a created session, got {created:?}");
    };
    let a_worktree = a.sessions.worktree(&session_id).await.unwrap();
    std::fs::write(a_worktree.join("notes.txt"), "half done\n").unwrap();
    std::fs::write(a_worktree.join(".env"), "TOKEN=secret\n").unwrap();
    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()),
    };
    a.prompt_with(&session_id, "First.", vec![image.clone()])
        .await
        .unwrap();
    a.journal_until(&session_id, |body| {
        matches!(
            body,
            EventBody::SessionStatusChanged {
                retry_at: None,
                status: SessionStatus::Idle
            }
        )
    })
    .await;
    let checkpoint = format!("refs/herder/{session_id}/turn-1");
    let origin = tmp.path().join("origin.git");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while !git(&origin, &["for-each-ref", "--format=%(refname)"]).contains(&checkpoint) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the checkpoint never reached origin"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.prompt(&session_id, "Second.").await.unwrap();
    let a_journal = a
        .journal_until(
            &session_id,
            |body| matches!(body, EventBody::ItemAdded { item } if item.id.as_str() == "item-2"),
        )
        .await;

    // Host B, paired with the same hub, waits for A's journal to reach it.
    let b = HostDaemon::start(
        &b_dir,
        "host-b",
        "b-account",
        "fork_b.jsonl",
        hub.host_config("host-b"),
    )
    .await;
    let hub_db = tmp.path().join("hub/hub.db");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let held = HubStore::open(&hub_db)
            .unwrap()
            .records(&HostId::new("host-a"), &session_id, 0, usize::MAX)
            .unwrap();
        if held.len() == a_journal.len() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub never held A's journal"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A is up and mid-turn: its owner forks the session onto B all the same, from a terminal
    // signed in to the hub and to B with `herder login`.
    let terminal = Client::open(
        tmp.path().join("terminal").display().to_string(),
        "herder-cli/test".into(),
    )
    .unwrap();
    let (address, fingerprint) = (&hub.config.address, &hub.config.fingerprint);
    log_in(&terminal, &hub.auth, &hub.owner, address, fingerprint).await;
    log_in(&terminal, &b.auth, &b.owner, &b.address, &b.fingerprint).await;
    let forked = fork_onto_b(&terminal, &session_id).await.unwrap();
    let CommandResult::SessionForked {
        session_id: fork,
        account_id,
        forked_from,
        from_host_id,
    } = forked
    else {
        panic!("expected a fork, got {forked:?}");
    };
    assert_ne!(fork, session_id);
    assert_eq!(
        (account_id.as_str(), &forked_from, from_host_id.as_str()),
        ("b-account", &session_id, "host-a")
    );
    // The worktree is as A's checkpoint left it, minus what checkpoints never take, on the
    // fork's own branch.
    let b_worktree = b.sessions.worktree(&fork).await.unwrap();
    assert!(b_worktree.starts_with(&b_dir));
    assert_eq!(
        std::fs::read_to_string(b_worktree.join("notes.txt")).unwrap(),
        "half done\n"
    );
    assert!(!b_worktree.join(".env").exists());
    assert_eq!(git(&b_worktree, &["status", "--porcelain"]), "?? notes.txt");
    // Its journal is A's, under the fork's id, with B's paths and branch, then the fork from
    // A and the switch to B's account, both by the person who forked it, and the turn A had
    // open, failed as handed off.
    let b_journal = b.journal(&fork).await;
    assert!(b_journal.iter().all(|event| event.session_id == fork));
    let copied = &b_journal[..a_journal.len()];
    for (b_event, a_event) in copied.iter().zip(&a_journal).skip(1) {
        assert_eq!((b_event.seq, &b_event.body), (a_event.seq, &a_event.body));
    }
    let EventBody::SessionCreated {
        repo,
        worktree,
        branch,
        ..
    } = &copied[0].body
    else {
        panic!("the journal starts with {:?}", copied[0].body);
    };
    let branch = branch.as_ref().unwrap();
    assert_eq!(&git(&b_worktree, &["branch", "--show-current"]), branch);
    assert_ne!(
        branch,
        &git(
            &a.sessions.worktree(&session_id).await.unwrap(),
            &["branch", "--show-current"]
        )
    );
    assert_eq!(repo, b.repo.to_str().unwrap());
    assert_eq!(worktree, b_worktree.to_str().unwrap());
    let tail = &b_journal[a_journal.len()..];
    assert!(
        matches!(&tail[0].body, EventBody::SessionForked { from_session, from_host }
            if *from_session == session_id && from_host.as_str() == "host-a"),
        "{:?}",
        tail[0].body
    );
    assert!(
        matches!(&tail[1].body, EventBody::AccountSwitched { account_id } if account_id.as_str() == "b-account")
    );
    let by = Some(b.owner.user_id.clone());
    assert_eq!((&tail[0].by, &tail[1].by), (&by, &by));
    assert!(
        matches!(&tail[2].body, EventBody::TurnFailed { turn_id, error }
            if turn_id.as_str() == "turn-2" && error.message.contains("handed off")),
        "{:?}",
        tail[2].body
    );
    // B answers for the image A's prompt carried.
    assert_eq!(
        b.images(&fork, &b_journal[..a_journal.len()]).await,
        std::slice::from_ref(&image)
    );

    // The fork goes on on B, its CLI seeded with the transcript: the prompt A was running runs
    // again, then the next.
    b.prompt(&fork, "Third.").await.unwrap();
    let b_journal = b
        .journal_until(&fork, |body| {
            matches!(body, EventBody::TurnCompleted { turn_id, .. } if turn_id.as_str() == "b-turn-2")
        })
        .await;
    let prompts: Vec<_> = b_journal[a_journal.len()..]
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::UserMessage { text, .. } => Some((item.turn_id.as_str(), text.as_str())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(prompts, [("b-turn-1", "Second."), ("b-turn-2", "Third.")]);
    let seeds = b.seeds.lock().unwrap().clone();
    assert_eq!(seeds.len(), 1);
    assert_eq!(seeds[0][..3], ["First.", "One.", "Second."]);

    // A's session is as it was: still its own, still in its turn, and the hub lists both.
    let a_now = a.journal(&session_id).await;
    assert_eq!(a_now[..a_journal.len()], a_journal[..]);
    assert_eq!(status(&a_now), Some(SessionStatus::Running));
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let fleet = HubStore::open(&hub_db).unwrap().fleet().unwrap();
        let hosts: Vec<_> = fleet
            .iter()
            .map(|head| (head.session_id.clone(), head.host_id.clone()))
            .collect();
        if hosts.len() == 2 {
            assert!(hosts.contains(&(session_id.clone(), Some(HostId::new("host-a")))));
            assert!(hosts.contains(&(fork.clone(), Some(HostId::new("host-b")))));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub never listed the fork: {hosts:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A forks its own session from its own journal and checkpoint, then again: each fork is
    // a session of its own.
    let local = a.fork(&session_id).await;
    let again = a.fork(&session_id).await;
    assert_ne!(local, again);
    let a_fork = a.sessions.worktree(&local).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(a_fork.join("notes.txt")).unwrap(),
        "half done\n"
    );
    let local_journal = a.journal(&local).await;
    assert!(
        matches!(
            &local_journal[0].body,
            EventBody::SessionCreated {
                schedule_run: None,
                ..
            }
        ),
        "a fork of a run's session is its user's own, not the run's"
    );
    let marks: Vec<_> = local_journal
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::SessionForked {
                from_session,
                from_host,
            } => Some((from_session, from_host.as_str(), &event.by)),
            _ => None,
        })
        .collect();
    assert_eq!(marks, [(&session_id, "host-a", &Some(alice()))]);
    assert_eq!(
        a.images(&local, &local_journal[..a_journal.len()]).await,
        [image]
    );
    assert_eq!(
        status(&a.journal(&session_id).await),
        Some(SessionStatus::Running)
    );

    // A is gone: its session forks onto B from the hub alone.
    a.runtime.kill().await;
    let after_death = fork_onto_b(&terminal, &session_id).await.unwrap();
    let CommandResult::SessionForked {
        session_id: after_death,
        ..
    } = after_death
    else {
        panic!("expected a fork, got {after_death:?}");
    };
    assert_ne!(after_death, fork);
    assert!(b.sessions.worktree(&after_death).await.is_ok());

    // B never reads the hub itself: a session it does not hold, and nobody relayed, is not
    // found.
    let missing = b
        .handle(CommandBody::ForkSession {
            session_id: SessionId::new("nope"),
            account_id: None,
            relay: None,
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound, "{missing:?}");
}

/// Signs `terminal` in to the daemon of `auth` at `address` with certificate `fingerprint`:
/// `herder login`, approved by its owner's app `owner` with the code it shows.
async fn log_in(
    terminal: &Client,
    auth: &Arc<Auth>,
    owner: &Identity,
    address: &str,
    fingerprint: &str,
) {
    let (auth, owner) = (Arc::clone(auth), owner.clone());
    let approve = move |code: &str, _| {
        auth.approve_login(&owner, code).unwrap();
    };
    terminal
        .log_in(
            herder_client_core::FleetMachine::at(vec![address.to_owned()], fingerprint.to_owned()),
            approve,
        )
        .await
        .unwrap();
}

/// Forks `session_id` onto host B as `herder fork` does there: the terminal reads it from the
/// hub, once both have sent what they hold, and relays it to B.
async fn fork_onto_b(
    terminal: &Client,
    session_id: &SessionId,
) -> Result<CommandResult, herder_client_core::Error> {
    for host in ["hub", "host-b"] {
        terminal.synced(HostId::new(host)).await.unwrap();
    }
    terminal
        .fork_session(
            HostId::new("hub"),
            session_id.clone(),
            HostId::new("host-b"),
            None,
        )
        .await
}

/// A hub nothing answers at, for a host that backs up nowhere.
fn dead_hub() -> HubConfig {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    HubConfig::new(address, "00".repeat(32), None)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relayed_history_forks_onto_another_host_without_the_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    clones(tmp.path(), &[&a_dir, &b_dir]);
    let a = HostDaemon::start(&a_dir, "host-a", "a-account", "fork_a.jsonl", dead_hub()).await;
    let created = a
        .handle(CommandBody::CreateSession {
            repo: None,
            project_id: Some(project()),
            branch: None,
            account_id: Some(AccountId::new("a-account")),
            provider: None,
            model: None,
            permission_mode: Some(PermissionMode::Ask),
            failover_pin: None,
            chat: false,
        })
        .await
        .unwrap();
    let CommandResult::SessionCreated { session_id } = created else {
        panic!("expected a created session, got {created:?}");
    };
    let a_worktree = a.sessions.worktree(&session_id).await.unwrap();
    std::fs::write(a_worktree.join("notes.txt"), "half done\n").unwrap();
    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()),
    };
    a.prompt_with(&session_id, "First.", vec![image.clone()])
        .await
        .unwrap();
    let mut a_journal = a
        .journal_until(&session_id, |body| {
            matches!(
                body,
                EventBody::SessionStatusChanged {
                    retry_at: None,
                    status: SessionStatus::Idle
                }
            )
        })
        .await;
    let checkpoint = format!("refs/herder/{session_id}/turn-1");
    let origin = tmp.path().join("origin.git");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while !git(&origin, &["for-each-ref", "--format=%(refname)"]).contains(&checkpoint) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the checkpoint never reached origin"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let attachment_id = a_journal
        .iter()
        .find_map(|event| match &event.body {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::UserMessage { attachments, .. } => {
                    attachments.first().map(|a| a.attachment_id.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .unwrap();
    // The prompt carried a file too, as a client relays it.
    let file = Attachment {
        attachment_id: AttachmentId::new("01J9FILE"),
        media_type: FILE_MEDIA_TYPE.into(),
        size: 3,
        name: Some("data.csv".into()),
    };
    for event in &mut a_journal {
        if let EventBody::ItemAdded { item } = &mut event.body
            && let ItemBody::UserMessage { attachments, .. } = &mut item.body
        {
            attachments.push(file.clone());
        }
    }

    // Host B has a hub, which does not answer: a relayed history needs none.
    let b = HostDaemon::start(&b_dir, "host-b", "b-account", "fork_b.jsonl", dead_hub()).await;
    let relay = || {
        Some(Relay {
            host_id: HostId::new("host-a"),
            project_id: project(),
        })
    };
    let fork_relayed = |relay| CommandBody::ForkSession {
        session_id: session_id.clone(),
        account_id: None,
        relay,
    };
    let upload = |events: Vec<Event>| CommandBody::UploadHistory {
        session_id: session_id.clone(),
        part: HistoryPart::Events { events },
    };

    // Nothing uploaded: nothing to fork.
    let refused = b.handle(fork_relayed(relay())).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::BadRequest, "{refused:?}");
    // An upload starts at the first event.
    let refused = b.handle(upload(a_journal[1..].to_vec())).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::BadRequest, "{refused:?}");
    // A history with a gap, one with another session's event, and a task child's are refused,
    // and each fork takes its upload, so the next starts afresh.
    let mut gap = a_journal.clone();
    gap.remove(2);
    let mut mixed = a_journal.clone();
    mixed[3].session_id = SessionId::new("other");
    let mut child = a_journal.clone();
    if let EventBody::SessionCreated { parent, .. } = &mut child[0].body {
        *parent = Some(SessionId::new("primary"));
    }
    for (history, code) in [
        (gap, ErrorCode::BadRequest),
        (mixed, ErrorCode::BadRequest),
        (child, ErrorCode::Unsupported),
    ] {
        b.handle(upload(history)).await.unwrap();
        let refused = b.handle(fork_relayed(relay())).await.unwrap_err();
        assert_eq!(refused.code, code, "{refused:?}");
        let again = b.handle(fork_relayed(relay())).await.unwrap_err();
        assert!(again.message.contains("no history"), "{again:?}");
    }
    // A history claiming to be of B itself is not taken.
    b.handle(upload(a_journal.clone())).await.unwrap();
    let refused = b
        .handle(fork_relayed(Some(Relay {
            host_id: HostId::new("host-b"),
            project_id: project(),
        })))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotFound, "{refused:?}");
    // Without the relay, B does not look for the session anywhere else, its hub included.
    b.handle(upload(a_journal.clone())).await.unwrap();
    let refused = b.handle(fork_relayed(None)).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotFound, "{refused:?}");

    // The whole history, in two parts, the image and the file, forks onto B; a thread linked
    // to the session stays the original's.
    let mut linked = a_journal.clone();
    let mut thread = a_journal[a_journal.len() - 1].clone();
    thread.seq += 1;
    thread.by = None;
    thread.body = EventBody::ThreadLinked {
        thread: herder_protocol::ThreadLink {
            kind: herder_protocol::BotKind::Slack,
            bot_id: herder_protocol::BotId::new("trash-can"),
            channel_id: "C012AB3CD".into(),
            thread_id: "1730000000.000100".into(),
            url: None,
        },
    };
    linked.push(thread);
    let (first, rest) = linked.split_at(2);
    b.handle(upload(first.to_vec())).await.unwrap();
    b.handle(upload(rest.to_vec())).await.unwrap();
    b.handle(CommandBody::UploadHistory {
        session_id: session_id.clone(),
        part: HistoryPart::Image {
            attachment_id,
            image: image.clone(),
        },
    })
    .await
    .unwrap();
    let csv = Bytes(b"a,b".to_vec());
    b.handle(CommandBody::UploadHistory {
        session_id: session_id.clone(),
        part: HistoryPart::File {
            attachment: file.clone(),
            data: csv.clone(),
        },
    })
    .await
    .unwrap();
    let forked = b.handle(fork_relayed(relay())).await.unwrap();
    let CommandResult::SessionForked {
        session_id: fork,
        account_id,
        forked_from,
        from_host_id,
    } = forked
    else {
        panic!("expected a fork, got {forked:?}");
    };
    assert_eq!(
        (account_id.as_str(), &forked_from, from_host_id.as_str()),
        ("b-account", &session_id, "host-a")
    );
    let b_worktree = b.sessions.worktree(&fork).await.unwrap();
    assert!(b_worktree.starts_with(&b_dir));
    assert_eq!(
        std::fs::read_to_string(b_worktree.join("notes.txt")).unwrap(),
        "half done\n"
    );
    // The history is imported as it was, under the fork's id, then marked as forked by the
    // user who forked it.
    let b_journal = b.journal(&fork).await;
    for (b_event, a_event) in b_journal.iter().zip(&a_journal).skip(1) {
        assert_eq!(
            (b_event.seq, &b_event.by, &b_event.body),
            (a_event.seq, &a_event.by, &a_event.body)
        );
    }
    let tail = &b_journal[a_journal.len()..];
    assert!(
        matches!(&tail[0].body, EventBody::SessionForked { from_session, from_host }
            if *from_session == session_id && from_host.as_str() == "host-a"),
        "{:?}",
        tail[0].body
    );
    assert_eq!(tail[0].by, Some(alice()));
    assert!(
        !b_journal
            .iter()
            .any(|event| matches!(event.body, EventBody::ThreadLinked { .. }))
    );
    let kept = Image {
        media_type: FILE_MEDIA_TYPE.into(),
        data: csv,
    };
    assert_eq!(b.images(&fork, &b_journal).await, [image, kept]);
    // The upload was taken.
    let again = b.handle(fork_relayed(relay())).await.unwrap_err();
    assert!(again.message.contains("no history"), "{again:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_handed_off_mid_turn_runs_its_prompt_again_on_the_fork() {
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    clones(tmp.path(), &[&a_dir, &b_dir]);

    // Host A runs a prompt with an image, and is still in its turn.
    let a = HostDaemon::start(
        &a_dir,
        "host-a",
        "a-account",
        "fork_rerun_a.jsonl",
        dead_hub(),
    )
    .await;
    let created = a
        .handle(CommandBody::CreateSession {
            repo: None,
            project_id: Some(project()),
            branch: None,
            account_id: Some(AccountId::new("a-account")),
            provider: None,
            model: None,
            permission_mode: Some(PermissionMode::Ask),
            failover_pin: None,
            chat: false,
        })
        .await
        .unwrap();
    let CommandResult::SessionCreated { session_id } = created else {
        panic!("expected a created session, got {created:?}");
    };
    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()),
    };
    a.prompt_with(&session_id, "Fix it.", vec![image.clone()])
        .await
        .unwrap();
    let a_journal = a
        .journal_until(
            &session_id,
            |body| matches!(body, EventBody::ItemAdded { item } if item.id.as_str() == "item-1"),
        )
        .await;
    let attachments = a_journal
        .iter()
        .find_map(|event| match &event.body {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::UserMessage { attachments, .. } => Some(attachments.clone()),
                _ => None,
            },
            _ => None,
        })
        .unwrap();

    // A client relays the session to host B and hands it off there, as host B's user for the
    // same person, where A's user is unknown.
    let b_user = UserId::new("alice-on-b");
    let b = HostDaemon::start(
        &b_dir,
        "host-b",
        "b-account",
        "fork_rerun_b.jsonl",
        dead_hub(),
    )
    .await;
    let events = HistoryPart::Events {
        events: a_journal.clone(),
    };
    let image = HistoryPart::Image {
        attachment_id: attachments[0].attachment_id.clone(),
        image,
    };
    for part in [events, image] {
        let upload = CommandBody::UploadHistory {
            session_id: session_id.clone(),
            part,
        };
        b.handle_as(b_user.clone(), upload).await.unwrap();
    }
    let forked = b
        .handle_as(
            b_user.clone(),
            CommandBody::ForkSession {
                session_id: session_id.clone(),
                account_id: None,
                relay: Some(Relay {
                    host_id: HostId::new("host-a"),
                    project_id: project(),
                }),
            },
        )
        .await
        .unwrap();
    let CommandResult::SessionForked {
        session_id: fork, ..
    } = forked
    else {
        panic!("expected a fork, got {forked:?}");
    };

    // Unprompted, the fork fails the turn A had open as handed off, and runs its prompt again,
    // with its image, by the user who forked it, on a CLI seeded with the transcript.
    let b_journal = b
        .journal_until(&fork, |body| {
            matches!(body, EventBody::TurnCompleted { turn_id, .. } if turn_id.as_str() == "b-turn-1")
        })
        .await;
    let tail = &b_journal[a_journal.len()..];
    assert!(
        tail.iter().any(
            |event| matches!(&event.body, EventBody::TurnFailed { turn_id, error }
            if turn_id.as_str() == "turn-1"
                && error.message
                    == "the session was handed off during this turn; its prompt runs again here")
        ),
        "{:#?}",
        tail.iter().map(|event| &event.body).collect::<Vec<_>>()
    );
    assert!(
        !tail.iter().any(|event| matches!(
            event.body,
            EventBody::SessionStatusChanged {
                status: SessionStatus::NeedsYou,
                ..
            }
        )),
        "{:#?}",
        tail.iter().map(|event| &event.body).collect::<Vec<_>>()
    );
    let rerun = tail
        .iter()
        .find_map(|event| match &event.body {
            EventBody::ItemAdded { item } => match &item.body {
                ItemBody::UserMessage { text, attachments } => {
                    Some((item.turn_id.as_str(), &event.by, text.as_str(), attachments))
                }
                _ => None,
            },
            _ => None,
        })
        .unwrap();
    assert_eq!(rerun, ("b-turn-1", &Some(b_user), "Fix it.", &attachments));
    let seeds = b.seeds.lock().unwrap().clone();
    assert_eq!(seeds, [["Fix it.", "On it."]]);
    let b_journal = b
        .journal_until(&fork, |body| {
            matches!(
                body,
                EventBody::SessionStatusChanged {
                    status: SessionStatus::Idle,
                    ..
                }
            )
        })
        .await;
    assert_eq!(status(&b_journal), Some(SessionStatus::Idle));
}
