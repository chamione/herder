//! Scheduled jobs (`docs/specs/scheduled-jobs.md`): a hub whose clock the test moves on, and
//! host daemons running the fake adapter, each on its own runtime, over TLS on localhost. A
//! cron job and a one-shot job run on the eligible host; a restarted hub keeps its jobs and
//! catches up once; a fire during an active run is skipped and a run no host takes is missed;
//! a host not marked 24/7, or another person's, never gets work; and placement prefers the host whose accounts have the most room. While the
//! integration is off nothing fires and every schedule command is refused, and only owners
//! turn it on. Leases: a run whose daemon stops is
//! taken over by another from its last pushed checkpoint; a run whose host runs out of
//! accounts is released and finishes on another; and a host that lost its lease stops its
//! session before the run moves, and does not take it back when it returns. A job an agent
//! schedules with the `schedule` tool runs. A session asked for on the best machine lands on
//! the host the placement rules pick, and waits, saying why, while none fits.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_client_core::auth::{DeviceKey, client_config};
use herder_daemon::Fanout;
use herder_daemon::auth::{Auth, PAIRING_TTL, authenticator};
use herder_daemon::config::{HubConfig, HubWorkConfig, Retention};
use herder_daemon::hub::{
    HubCommands, HubStore, LIVENESS_TIMEOUT, Replicator, Server, WakeOnEvent,
};
use herder_daemon::session::hub_work::HubWork;
use herder_daemon::session::{AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup};
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountHeadroom, AccountId, Attachment, Bytes, CommandBody, CommandResult, ErrorCode,
    EventBody, HostFacts, HostHello, HostId, HostMessage, HubMessage, HubWorkSettings, Image,
    ItemBody, PermissionMode, PersonId, PlacedSessionOutcome, PlacedSessionResult, Placement,
    PlacementId, PlacementSpec, PlacementState, Project, ProjectId, PromptFile, Provider,
    REPLICATION_VERSION, Role, RunState, RunUpdate, ScheduleId, ScheduleRun, ScheduleSpec,
    ScheduleTime, ScheduledJobs, SessionId, SessionStatus, Timestamp, TurnId, UserId, WaitReason,
};
use herder_store::Store;
use rustls::pki_types::ServerName;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The prompt every job here runs, as `scheduled_run.jsonl` expects it.
const PROMPT: &str = "Run the nightly job.";

/// A daemon task on its own runtime, so killing it drops every task at once, as a killed
/// process would.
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

/// The time the hub tells scheduled jobs by, which the test sets.
#[derive(Clone)]
struct TestClock(Arc<Mutex<Timestamp>>);

impl TestClock {
    fn at(time: &str) -> Self {
        Self(Arc::new(Mutex::new(time.parse().unwrap())))
    }

    fn set(&self, time: &str) {
        *self.0.lock().unwrap() = time.parse().unwrap();
    }
}

struct Hub {
    runtime: Runtime,
    addr: SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    /// Its owner alice's client, signed in to it.
    client: Client,
}

impl Hub {
    /// Starts a hub on `dir`, listening on `port` (0 for any), telling time by `clock`, with
    /// alice its owner.
    async fn start(dir: &Path, port: u16, clock: &TestClock) -> Self {
        let runtime = Runtime::new();
        let (data, time) = (dir.to_owned(), Arc::clone(&clock.0));
        let (addr, fingerprint, auth) = runtime
            .run(async move {
                std::fs::create_dir_all(data.join("tls")).unwrap();
                let tls = Tls::load_or_create(&data.join("tls"), "hub").unwrap();
                let auth = Arc::new(Auth::open(&data).unwrap());
                let store = HubStore::open(data.join("hub.db")).unwrap();
                let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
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
                server
                    .use_clock(Arc::new(move || *time.lock().unwrap()))
                    .unwrap();
                tokio::spawn(server.run(vec![listener], CancellationToken::new()));
                (addr, fingerprint, auth)
            })
            .await;
        if auth.owner().is_none() {
            authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-phone");
        }
        let client = Client::open(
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
            addr,
            fingerprint,
            auth,
            client,
        }
    }

    /// The scheduled run whose session `session_id` is, as the hub lists it once the host
    /// replicated it.
    async fn schedule_run(&self, session_id: &SessionId) -> Option<herder_protocol::RunRef> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let listed = self
                .client
                .machines()
                .into_iter()
                .flat_map(|machine| machine.sessions)
                .find(|head| head.session_id == *session_id);
            if let Some(head) = listed {
                return head.schedule_run;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the hub never listed {session_id}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Where a host replicates to, pairing as the host-only device `host`.
    fn host_config(&self, host: &str) -> HubConfig {
        self.host_config_via(host, self.addr)
    }

    /// Where a host replicates to through `addr`, such as a [`Proxy`], pairing as `host`.
    fn host_config_via(&self, host: &str, addr: SocketAddr) -> HubConfig {
        HubConfig::new(
            addr.to_string(),
            self.fingerprint.clone(),
            Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        )
    }

    async fn send(&self, command: CommandBody) -> CommandResult {
        self.client.send(HostId::new("hub"), command).await.unwrap()
    }

    /// What the hub refuses `command` with.
    async fn refused(&self, command: CommandBody) -> herder_protocol::ErrorInfo {
        refusal(self.client.send(HostId::new("hub"), command).await)
    }

    /// A client of `name`, a member of the hub, signed in to it.
    async fn member(&self, name: &str) -> Client {
        authenticator::enroll_known(&self.auth, name, Role::Member, &format!("fp-{name}"));
        let dir = std::env::temp_dir().join(format!("herder-member-{}", ulid::Ulid::generate()));
        let client = Client::open(dir.display().to_string(), "test".into()).unwrap();
        authenticator::sign_in(
            &self.auth,
            &client,
            vec![self.addr.to_string()],
            &self.fingerprint,
            name,
        )
        .await
        .unwrap();
        client
    }

    /// Turns the Scheduled jobs integration on.
    async fn enable(&self) -> ScheduledJobs {
        let command = CommandBody::SetScheduledJobs { enabled: true };
        match self.send(command).await {
            CommandResult::ScheduledJobs { integration } => integration,
            other => panic!("not the integration: {other:?}"),
        }
    }

    async fn add(&self, spec: ScheduleSpec) -> ScheduleId {
        match self.send(CommandBody::AddSchedule { spec }).await {
            CommandResult::Schedule { schedule, .. } => schedule.schedule.schedule_id,
            other => panic!("not a job: {other:?}"),
        }
    }

    async fn run_now(&self, schedule_id: &ScheduleId) -> ScheduleRun {
        let command = CommandBody::RunSchedule {
            schedule_id: schedule_id.clone(),
        };
        match self.send(command).await {
            CommandResult::ScheduleRun { run } => run,
            other => panic!("not a run: {other:?}"),
        }
    }

    /// The job's runs, newest first.
    async fn runs(&self, schedule_id: &ScheduleId) -> Vec<ScheduleRun> {
        let command = CommandBody::GetSchedule {
            schedule_id: schedule_id.clone(),
        };
        match self.send(command).await {
            CommandResult::Schedule { runs, .. } => runs,
            other => panic!("not a job: {other:?}"),
        }
    }

    /// The job's runs, newest first, once `ready` holds of them.
    async fn runs_when(
        &self,
        schedule_id: &ScheduleId,
        ready: impl Fn(&[ScheduleRun]) -> bool,
    ) -> Vec<ScheduleRun> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let runs = self.runs(schedule_id).await;
            if ready(&runs) {
                return runs;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the runs never got there: {runs:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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

/// The daemon's refusal in `result`.
fn refusal(result: Result<CommandResult, herder_client_core::Error>) -> herder_protocol::ErrorInfo {
    match result {
        Err(herder_client_core::Error::Rejected { info }) => info,
        other => panic!("not refused: {other:?}"),
    }
}

fn fake() -> Provider {
    Provider::Other("fake".into())
}

fn project() -> ProjectId {
    ProjectId::new("github.com/org/app")
}

/// A job on `when` in UTC running [`PROMPT`] on the project, waiting `deadline_secs`.
fn job(name: &str, when: ScheduleTime, deadline_secs: u64) -> ScheduleSpec {
    ScheduleSpec {
        name: name.into(),
        prompt: PROMPT.into(),
        when,
        timezone: "UTC".into(),
        project_id: project(),
        provider: None,
        model: None,
        needs: Vec::new(),
        deadline_secs,
    }
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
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

/// A host daemon: the fake provider on one account, a clone of the project, its hub work
/// as `work` says, and a replicator; owned by `owner`.
struct HostDaemon {
    runtime: Runtime,
    sessions: SessionManager,
    /// The host's data dir, where agents' MCP shims reach it.
    dir: PathBuf,
    /// The project's clone.
    repo: PathBuf,
    /// The owner's user on the host.
    owner: UserId,
    /// Its config file, which owners' changes of its hub work are written to.
    config: PathBuf,
}

/// How a [`HostDaemon`] differs from the plain one.
struct Options {
    /// The fake's script, in `fixtures/session`.
    script: &'static str,
    /// How many accounts of the fake provider it has.
    accounts: usize,
    /// The bare repository its clone of the project comes from; without one, the project is
    /// a repository of its own, with no `origin`.
    origin: Option<PathBuf>,
    /// The clock its leases are kept by, when not the system's.
    clock: Option<TestClock>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            script: "scheduled_run.jsonl",
            accounts: 1,
            origin: None,
            clock: None,
        }
    }
}

impl HostDaemon {
    async fn start(
        dir: &Path,
        host: &str,
        owner: &str,
        work: HubWorkConfig,
        hub: HubConfig,
    ) -> Self {
        Self::start_with(dir, host, owner, work, hub, Options::default()).await
    }

    async fn start_with(
        dir: &Path,
        host: &str,
        owner: &str,
        work: HubWorkConfig,
        hub: HubConfig,
        options: Options,
    ) -> Self {
        let runtime = Runtime::new();
        let (dir, host) = (dir.to_owned(), host.to_owned());
        let repo = dir.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        match &options.origin {
            Some(origin) => git(&dir, &["clone", "--quiet", origin.to_str().unwrap(), "app"]),
            None => {
                std::fs::create_dir_all(&repo).unwrap();
                git(&repo, &["init", "--quiet", "--initial-branch=main"]);
                std::fs::write(repo.join("README.md"), "app\n").unwrap();
                git(&repo, &["add", "."]);
                git(&repo, &["commit", "--quiet", "-m", "init"]);
            }
        }
        let auth = Arc::new(Auth::open(&dir).unwrap());
        let (_, identity) =
            authenticator::enroll_known(&auth, owner, Role::Owner, &format!("fp-{owner}-{host}"));
        let (data_dir, clone) = (dir.clone(), repo.clone());
        let control = HubControl {
            auth: Arc::clone(&auth),
            commands: Arc::new(HubCommands::default()),
        };
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/session")
            .join(options.script);
        let config = dir.join("daemon.toml");
        let hub_work =
            HubWork::new(auth, config.clone(), work).checkpoint_every(Duration::from_millis(200));
        if let Some(clock) = &options.clock {
            let time = Arc::clone(&clock.0);
            hub_work
                .use_clock(Arc::new(move || *time.lock().unwrap()))
                .unwrap();
        }
        let sessions = runtime
            .run(async move {
                let mut adapters = Adapters::new();
                adapters.register(fake(), Arc::new(FakeAdapter::new(script)));
                let mut accounts = Accounts::new();
                for n in 0..options.accounts {
                    let id = if n == 0 {
                        "main".to_owned()
                    } else {
                        format!("spare-{n}")
                    };
                    accounts.insert(
                        AccountId::new(&id),
                        AccountConfig {
                            provider: fake(),
                            label: id.clone(),
                            config_dir: Some(dir.join(format!("account-{id}"))),
                            fallback: false,
                            endpoint: None,
                        },
                    );
                }
                let changed = Arc::new(Notify::new());
                let sink = Arc::new(WakeOnEvent {
                    next: Arc::new(Fanout::default()) as Arc<dyn EventSink>,
                    notify: Arc::clone(&changed),
                });
                let setup = Setup {
                    store: Store::open(dir.join("herder.db")).unwrap(),
                    adapters,
                    accounts,
                    sink,
                    turn_ids: Box::new(|| TurnId::new("turn")),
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
                let commands = Arc::clone(&control.commands);
                sessions.serve_control(Arc::new(control)).unwrap();
                sessions
                    .serve_mcp(herder_daemon::mcp::Config {
                        data_dir: dir.clone(),
                        herder: PathBuf::from("/opt/herder"),
                    })
                    .unwrap();
                sessions.run_hub_work(Arc::new(hub_work)).unwrap();
                let replicator = Replicator {
                    hub,
                    device: Replicator::device_key(&dir).unwrap(),
                    host: Host {
                        id: HostId::new(&host),
                        name: host.clone(),
                    },
                    sessions: sessions.clone(),
                    changed,
                    secrets: Arc::default(),
                    commands,
                    relayed: Arc::default(),
                    route: herder_daemon::hub::route::HubRoute::new(dir.clone(), None),
                };
                tokio::spawn(replicator.run(shutdown));
                sessions
            })
            .await;
        Self {
            runtime,
            sessions,
            dir: data_dir,
            repo: clone,
            owner: identity.user_id,
            config,
        }
    }

    /// Runs `command` as the host's owner, as their client sends it.
    async fn command(&self, command: CommandBody) -> CommandResult {
        let (sessions, owner) = (self.sessions.clone(), self.owner.clone());
        self.runtime
            .run(async move { sessions.handle(owner, command).await.unwrap() })
            .await
    }

    /// The host's sessions, but for personal agents, which the hub starts on its own while
    /// its Personal agent integration is on.
    async fn sessions(&self) -> Vec<SessionId> {
        let sessions = self.sessions.clone();
        self.runtime
            .run(async move { sessions.sessions().await.unwrap() })
            .await
            .into_iter()
            .filter(|head| head.personal_agent.is_none())
            .map(|head| head.session_id)
            .collect()
    }

    /// The scheduled run whose session `session_id` is, as the host lists it.
    async fn schedule_run(&self, session_id: &SessionId) -> Option<herder_protocol::RunRef> {
        let sessions = self.sessions.clone();
        self.runtime
            .run(async move { sessions.sessions().await.unwrap() })
            .await
            .into_iter()
            .find(|head| head.session_id == *session_id)
            .expect("no such session")
            .schedule_run
    }

    /// Where `session_id` stands.
    async fn status(&self, session_id: &SessionId) -> SessionStatus {
        let sessions = self.sessions.clone();
        self.runtime
            .run(async move { sessions.sessions().await.unwrap() })
            .await
            .into_iter()
            .find(|head| head.session_id == *session_id)
            .expect("no such session")
            .status
    }

    /// Waits until `session_id` is `status`.
    async fn status_when(&self, session_id: &SessionId, status: SessionStatus) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let now = self.status(session_id).await;
            if now == status {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{session_id} stayed {now:?}, not {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The text and attachments of `session_id`'s first prompt, once journaled.
    async fn first_prompt(&self, session_id: &SessionId) -> (String, Vec<Attachment>) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let (sessions, id) = (self.sessions.clone(), session_id.clone());
            let events = self
                .runtime
                .run(async move { sessions.read_since(&id, 0, 100).await.unwrap() })
                .await;
            let prompt = events.into_iter().find_map(|event| match event.body {
                EventBody::ItemAdded { item } => match item.body {
                    ItemBody::UserMessage { text, attachments } => Some((text, attachments)),
                    _ => None,
                },
                _ => None,
            });
            if let Some(prompt) = prompt {
                return prompt;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the session was sent no prompt"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The worktree of `session_id`.
    async fn worktree(&self, session_id: &SessionId) -> PathBuf {
        let (sessions, id) = (self.sessions.clone(), session_id.clone());
        let events = self
            .runtime
            .run(async move { sessions.read_since(&id, 0, 1).await.unwrap() })
            .await;
        match &events[0].body {
            herder_protocol::EventBody::SessionCreated { worktree, .. } => PathBuf::from(worktree),
            other => panic!("not a creation: {other:?}"),
        }
    }
}

/// A bare repository of the project, with one commit on `main`, that hosts clone.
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
            "seed",
            origin.to_str().unwrap(),
        ],
    );
    origin
}

/// The file at `path` in `origin`'s checkpoint of `run`, once it was pushed with it.
async fn checkpointed(origin: &Path, run: &herder_protocol::RunId, path: &str) -> String {
    let spec = format!("refs/herder/runs/{run}:{path}");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(origin)
            .args(["show", &spec])
            .output()
            .unwrap();
        if output.status.success() {
            return String::from_utf8(output.stdout).unwrap();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the checkpoint of {run} was never pushed with {path}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A TCP proxy to the hub that the test can cut, as when a host sleeps or loses its network,
/// and restore.
struct Proxy {
    addr: SocketAddr,
    open: Arc<AtomicBool>,
    links: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Proxy {
    async fn start(to: SocketAddr) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let open = Arc::new(AtomicBool::new(true));
        let links: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::default();
        let (accepting, linked) = (Arc::clone(&open), Arc::clone(&links));
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                if !accepting.load(Ordering::SeqCst) {
                    continue;
                }
                let link = tokio::spawn(async move {
                    if let Ok(mut outbound) = TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
                linked.lock().unwrap().push(link.abort_handle());
            }
        });
        Self { addr, open, links }
    }

    /// Drops every connection through it, and refuses new ones until restored.
    fn cut(&self) {
        self.open.store(false, Ordering::SeqCst);
        for link in self.links.lock().unwrap().drain(..) {
            link.abort();
        }
    }

    fn restore(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

/// Marked 24/7, so it takes the hub's work, in full access.
fn on() -> HubWorkConfig {
    HubWorkConfig {
        always_on: true,
        ..HubWorkConfig::default()
    }
}

/// Not marked 24/7, so it takes no scheduled work.
fn unmarked() -> HubWorkConfig {
    HubWorkConfig::default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cron_job_and_a_one_shot_job_run_on_the_eligible_host() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let laptop = HostDaemon::start(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        unmarked(),
        hub.host_config("laptop"),
    )
    .await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        "alice",
        on(),
        hub.host_config("devbox"),
    )
    .await;
    hub.online(&["laptop", "devbox"]).await;
    // Only the devbox is marked 24/7: the laptop has room too, but never gets work.
    hub.enable().await;

    let nightly = hub
        .add(job("Nightly", ScheduleTime::Cron("0 3 * * *".into()), 3600))
        .await;
    let CommandResult::Schedules { schedules } = hub.send(CommandBody::ListSchedules).await else {
        panic!("no job list");
    };
    assert_eq!(schedules[0].next_fire, Some(at("2027-01-15T03:00:00Z")));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(hub.runs(&nightly).await.is_empty(), "not before its time");

    clock.set("2027-01-15T03:00:01Z");
    let runs = hub
        .runs_when(&nightly, |runs| {
            runs.first().is_some_and(|r| r.state == RunState::Done)
        })
        .await;
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.fired_at, at("2027-01-15T03:00:00Z"));
    assert_eq!(run.host_id, Some(HostId::new("devbox")));
    let session = run.session_id.clone().expect("the run names its session");
    assert_eq!(devbox.sessions().await, std::slice::from_ref(&session));
    let started_by = Some(herder_protocol::RunRef {
        schedule_id: nightly.clone(),
        run_id: run.run_id.clone(),
    });
    assert_eq!(
        devbox.schedule_run(&session).await,
        started_by,
        "the host knows the run's session is the run's"
    );
    assert_eq!(
        hub.schedule_run(&session).await,
        started_by,
        "so does the hub"
    );

    let once = hub
        .add(job(
            "Release",
            ScheduleTime::At(at("2027-01-15T03:10:00Z")),
            3600,
        ))
        .await;
    clock.set("2027-01-15T03:10:30Z");
    let runs = hub
        .runs_when(&once, |runs| {
            runs.first().is_some_and(|r| r.state == RunState::Done)
        })
        .await;
    assert_eq!(runs[0].fired_at, at("2027-01-15T03:10:00Z"));
    assert_eq!(runs[0].host_id, Some(HostId::new("devbox")));
    assert_eq!(devbox.sessions().await.len(), 2);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(hub.runs(&once).await.len(), 1, "a one-shot job fires once");
    assert!(
        laptop.sessions().await.is_empty(),
        "a host not marked 24/7 gets no work"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduled_jobs_is_off_until_an_owner_turns_it_on_and_fires_nothing_while_off() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        "alice",
        on(),
        hub.host_config("devbox"),
    )
    .await;
    hub.online(&["devbox"]).await;
    let nightly = || job("Nightly", ScheduleTime::Cron("0 3 * * *".into()), 3600);

    // Off by default: every schedule command is refused, saying how to turn it on.
    let refused = hub
        .refused(CommandBody::AddSchedule { spec: nightly() })
        .await;
    assert_eq!(refused.code, ErrorCode::Unsupported);
    assert!(
        refused
            .message
            .contains("Scheduled jobs is off on this hub")
            && refused.message.contains("Integrations"),
        "{refused:?}"
    );
    let listed = hub.refused(CommandBody::ListSchedules).await;
    assert_eq!(listed.code, ErrorCode::Unsupported);
    let CommandResult::ScheduledJobs { integration } =
        hub.send(CommandBody::GetScheduledJobs).await
    else {
        panic!("not the integration");
    };
    assert!(!integration.enabled);

    // A member reads it, but cannot turn it on.
    let bob = hub.member("bob").await;
    let read = bob
        .send(HostId::new("hub"), CommandBody::GetScheduledJobs)
        .await
        .unwrap();
    assert!(
        matches!(read, CommandResult::ScheduledJobs { .. }),
        "{read:?}"
    );
    let forbidden = refusal(
        bob.send(
            HostId::new("hub"),
            CommandBody::SetScheduledJobs { enabled: true },
        )
        .await,
    );
    assert_eq!(forbidden.code, ErrorCode::Forbidden);

    // On: the job runs on the devbox, marked 24/7.
    let integration = hub.enable().await;
    assert!(integration.enabled);
    let job_id = hub.add(nightly()).await;
    clock.set("2027-01-15T03:00:01Z");
    let runs = hub
        .runs_when(&job_id, |runs| {
            runs.first().is_some_and(|r| r.state == RunState::Done)
        })
        .await;
    assert_eq!(runs[0].host_id, Some(HostId::new("devbox")));

    // Off again: the next night's fire fires nothing, and the job is kept.
    let off = CommandBody::SetScheduledJobs { enabled: false };
    let CommandResult::ScheduledJobs { integration } = hub.send(off).await else {
        panic!("not the integration");
    };
    assert!(!integration.enabled);
    clock.set("2027-01-16T03:00:01Z");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let refused = hub
        .refused(CommandBody::RunSchedule {
            schedule_id: job_id.clone(),
        })
        .await;
    assert_eq!(refused.code, ErrorCode::Unsupported);
    hub.enable().await;
    // Turned on after the fire, it catches up nothing from while it was off.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(hub.runs(&job_id).await.len(), 1, "nothing fired while off");
    assert_eq!(devbox.sessions().await.len(), 1);

    // Its owner unmarks it 24/7 and caps its permission, from its page: a run waits.
    let settings = HubWorkSettings {
        max_permission: PermissionMode::AutoEdit,
        always_on: false,
    };
    let capped = CommandResult::HubWork { settings };
    assert_eq!(
        devbox.command(CommandBody::SetHubWork { settings }).await,
        capped
    );
    assert_eq!(devbox.command(CommandBody::GetHubWork).await, capped);
    let file = std::fs::read_to_string(&devbox.config).unwrap();
    assert!(
        file.contains("[hub_work]")
            && file.contains("max_permission = \"auto_edit\"")
            && file.contains("always_on = false"),
        "kept in the config file: {file}"
    );
    let waits = hub.run_now(&job_id).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let runs = hub.runs(&job_id).await;
    let run = runs.iter().find(|run| run.run_id == waits.run_id).unwrap();
    assert_eq!(
        run.state,
        RunState::Pending,
        "no machine marked 24/7 takes it"
    );
    assert_eq!(devbox.sessions().await.len(), 1);

    // Marked again, the devbox takes it.
    let marked = HubWorkSettings {
        always_on: true,
        ..settings
    };
    devbox
        .command(CommandBody::SetHubWork { settings: marked })
        .await;
    hub.runs_when(&job_id, |runs| {
        runs.iter()
            .any(|run| run.run_id == waits.run_id && run.state == RunState::Done)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_one_shot_job_resumed_after_its_time_has_no_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-14T12:00:00Z");
    let hub = Hub::start(&dir.path().join("hub"), 0, &clock).await;
    hub.enable().await;
    let time = at("2027-01-15T09:30:00Z");
    let once = hub.add(job("once", ScheduleTime::At(time), 3600)).await;
    let pause = |paused| CommandBody::PauseSchedule {
        schedule_id: once.clone(),
        paused,
    };
    let next_fire = |result| match result {
        CommandResult::Schedule { schedule, .. } => schedule.next_fire,
        other => panic!("not a job: {other:?}"),
    };
    hub.send(pause(true)).await;
    assert_eq!(next_fire(hub.send(pause(false)).await), Some(time));

    hub.send(pause(true)).await;
    clock.set("2027-01-15T12:00:00Z");
    assert_eq!(next_fire(hub.send(pause(false)).await), None);
    let get = CommandBody::GetSchedule {
        schedule_id: once.clone(),
    };
    assert_eq!(next_fire(hub.send(get).await), None);
    match hub.send(CommandBody::ListSchedules).await {
        CommandResult::Schedules { schedules } => assert_eq!(schedules[0].next_fire, None),
        other => panic!("not the jobs: {other:?}"),
    }
    // Nor does it run: the hub's clock ticks every second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(hub.runs(&once).await, []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_hub_keeps_its_jobs_and_catches_up_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&dir, 0, &clock).await;
    let port = hub.addr.port();
    hub.enable().await;
    let every_five = hub
        .add(job(
            "Often",
            ScheduleTime::Cron("*/5 * * * *".into()),
            12 * 3600,
        ))
        .await;
    let CommandResult::Schedule { schedule, .. } = hub
        .send(CommandBody::GetSchedule {
            schedule_id: every_five.clone(),
        })
        .await
    else {
        panic!("no job");
    };
    hub.runtime.kill().await;

    // Down for an hour: thirteen fires, from 03:00 to 04:00.
    clock.set("2027-01-15T04:02:00Z");
    let hub = Hub::start(&dir, port, &clock).await;
    let runs = hub.runs_when(&every_five, |runs| !runs.is_empty()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let runs_later = hub.runs(&every_five).await;
    assert_eq!(
        runs_later, runs,
        "one catch-up run, not one per missed fire"
    );
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].fired_at, at("2027-01-15T04:00:00Z"));
    assert_eq!(runs[0].state, RunState::Pending, "no host takes it here");
    let CommandResult::Schedule { schedule: kept, .. } = hub
        .send(CommandBody::GetSchedule {
            schedule_id: every_five.clone(),
        })
        .await
    else {
        panic!("no job");
    };
    assert_eq!(
        kept.schedule, schedule.schedule,
        "the job survives the restart"
    );
    assert_eq!(kept.next_fire, Some(at("2027-01-15T04:05:00Z")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlap_is_skipped_and_work_for_no_eligible_host_is_missed() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    // One host is not marked 24/7; the other is bob's, not the hub owner's, though marked.
    let laptop = HostDaemon::start(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        unmarked(),
        hub.host_config("laptop"),
    )
    .await;
    let bobs = HostDaemon::start(
        &tmp.path().join("bobs"),
        "bobs",
        "bob",
        on(),
        hub.host_config("bobs"),
    )
    .await;
    hub.online(&["laptop", "bobs"]).await;
    hub.enable().await;

    let minutely = hub
        .add(job("Minutely", ScheduleTime::Cron("* * * * *".into()), 300))
        .await;
    clock.set("2027-01-15T03:00:01Z");
    hub.runs_when(&minutely, |runs| runs.len() == 1).await;
    clock.set("2027-01-15T03:01:01Z");
    let runs = hub.runs_when(&minutely, |runs| runs.len() == 2).await;
    assert_eq!(runs[0].state, RunState::Skipped, "{runs:?}");
    assert_eq!(runs[0].fired_at, at("2027-01-15T03:01:00Z"));
    assert_eq!(runs[1].state, RunState::Pending);
    let now = hub.run_now(&minutely).await;
    assert_eq!(
        now.state,
        RunState::Skipped,
        "run now during an active run is skipped too"
    );

    // Past the first run's deadline, 03:05, no host took it.
    clock.set("2027-01-15T03:05:30Z");
    let runs = hub
        .runs_when(&minutely, |runs| {
            runs.last().is_some_and(|r| r.state == RunState::Missed)
        })
        .await;
    let first = runs.last().unwrap();
    assert_eq!(first.fired_at, at("2027-01-15T03:00:00Z"));
    assert_eq!(first.host_id, None);
    assert!(laptop.sessions().await.is_empty());
    assert!(
        bobs.sessions().await.is_empty(),
        "another person's host gets no work"
    );
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

/// A host's replication connection to `hub` after the hellos, as `host`, with a fresh device
/// key that pairs.
async fn replicating(hub: &Hub, host: &str) -> Ws {
    let device = DeviceKey::generate().unwrap();
    replicating_as(hub, host, &device, true).await
}

/// A host's replication connection to `hub` after the hellos, as `host` with `device`,
/// pairing it when `pair`.
async fn replicating_as(hub: &Hub, host: &str, device: &DeviceKey, pair: bool) -> Ws {
    let config = client_config(&hub.fingerprint, device).unwrap();
    let tcp = TcpStream::connect(hub.addr).await.unwrap();
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("herder").unwrap(), tcp)
        .await
        .unwrap();
    let request = format!("wss://{}/", hub.addr)
        .into_client_request()
        .unwrap();
    let mut ws = tokio_tungstenite::client_async(request, tls)
        .await
        .unwrap()
        .0;
    let hello = HostMessage::Hello(HostHello {
        backup_only: false,
        addresses: Vec::new(),
        fingerprint: None,
        replication_version: REPLICATION_VERSION,
        host_id: HostId::new(host),
        host_name: host.into(),
        build: "test".into(),
        pairing_code: pair.then(|| hub.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        attachments_cap: None,
        relay: false,
        cloudflare_relay: false,
        wireguard_key: None,
    });
    say(&mut ws, &hello).await;
    assert!(matches!(next_message(&mut ws).await, HubMessage::Hello(_)));
    ws
}

async fn say(ws: &mut Ws, message: &HostMessage) {
    let text = serde_json::to_string(message).unwrap();
    ws.send(Message::text(text)).await.unwrap();
}

/// The next work message the hub sends on `ws`, skipping the rest.
async fn next_message(ws: &mut Ws) -> HubMessage {
    loop {
        match tokio::time::timeout(TIMEOUT, ws.next()).await.unwrap() {
            Some(Ok(Message::Text(text))) => {
                let message: HubMessage = serde_json::from_str(&text).unwrap();
                if !matches!(
                    message,
                    HubMessage::ProviderLogins { .. } | HubMessage::Skills { .. }
                ) {
                    return message;
                }
            }
            Some(Ok(Message::Close(_))) | None => panic!("the hub closed the connection"),
            Some(Ok(_)) => {}
            Some(Err(err)) => panic!("{err}"),
        }
    }
}

/// Facts of an eligible host of alice's, whose account has `headroom` percent left.
fn facts(hub: &Hub, headroom: u8) -> HostFacts {
    let alice = hub
        .auth
        .people()
        .into_iter()
        .find(|person| person.name == "alice")
        .unwrap()
        .person_id;
    HostFacts {
        os: "linux".into(),
        arch: "x86_64".into(),
        xcode: false,
        providers: vec![fake()],
        accounts: vec![AccountHeadroom {
            account_id: AccountId::new("main"),
            provider: fake(),
            headroom: Some(headroom),
        }],
        projects: vec![project()],
        running_sessions: 0,
        owners: vec![alice],
        members: Vec::new(),
        max_permission: PermissionMode::AutoEdit,
        always_on: true,
        placed_attachments: true,
        image_providers: vec![fake()],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn placement_prefers_the_host_with_the_most_account_headroom() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let mut tight = replicating(&hub, "tight").await;
    let mut roomy = replicating(&hub, "roomy").await;
    say(&mut tight, &HostMessage::HostFacts(facts(&hub, 10))).await;
    say(&mut roomy, &HostMessage::HostFacts(facts(&hub, 90))).await;
    hub.online(&["tight", "roomy"]).await;
    hub.enable().await;

    let job_id = hub
        .add(job(
            "Later",
            ScheduleTime::At(at("2027-01-16T00:00:00Z")),
            3600,
        ))
        .await;
    let run = hub.run_now(&job_id).await;
    let HubMessage::OfferRun(offer) = next_message(&mut roomy).await else {
        panic!("the roomier host was offered nothing");
    };
    assert_eq!(offer.run_id, run.run_id);
    assert_eq!(offer.prompt, PROMPT);
    assert_eq!(
        offer.permission,
        PermissionMode::AutoEdit,
        "full access, capped by the host"
    );

    // Turned down, it goes to the other host, which takes it and holds a lease.
    say(
        &mut roomy,
        &HostMessage::DeclineRun {
            run_id: run.run_id.clone(),
        },
    )
    .await;
    let HubMessage::OfferRun(offer) = next_message(&mut tight).await else {
        panic!("the other host was offered nothing");
    };
    say(
        &mut tight,
        &HostMessage::AcceptRun {
            run_id: offer.run_id.clone(),
        },
    )
    .await;
    let HubMessage::RunLease { run_id, until } = next_message(&mut tight).await else {
        panic!("no lease");
    };
    assert_eq!(run_id, run.run_id);
    assert_eq!(until, at("2027-01-15T03:04:00Z"));
    clock.set("2027-01-15T03:00:00Z");
    say(
        &mut tight,
        &HostMessage::RenewRunLease {
            run_id: run_id.clone(),
        },
    )
    .await;
    let HubMessage::RunLease { until, .. } = next_message(&mut tight).await else {
        panic!("no renewed lease");
    };
    assert_eq!(until, at("2027-01-15T03:05:00Z"));
    let runs = hub.runs(&job_id).await;
    assert_eq!(runs[0].state, RunState::Running);
    assert_eq!(runs[0].host_id, Some(HostId::new("tight")));

    // A host that does not hold the run cannot take it.
    say(
        &mut roomy,
        &HostMessage::AcceptRun {
            run_id: run_id.clone(),
        },
    )
    .await;
    assert_eq!(
        next_message(&mut roomy).await,
        HubMessage::RunWithdrawn {
            run_id: run_id.clone()
        }
    );
    let CommandResult::Applied = hub
        .send(CommandBody::DeleteSchedule {
            schedule_id: job_id.clone(),
        })
        .await
    else {
        panic!("not deleted");
    };
    match hub
        .client
        .send(
            HostId::new("hub"),
            CommandBody::GetSchedule {
                schedule_id: job_id,
            },
        )
        .await
    {
        Err(herder_client_core::Error::Rejected { info }) => {
            assert_eq!(info.code, ErrorCode::NotFound)
        }
        other => panic!("the job is still there: {other:?}"),
    }
}

/// Takes work, with the fake's script `script` and the project cloned from `origin`.
fn cloned(script: &'static str, origin: &Path) -> Options {
    Options {
        script,
        origin: Some(origin.to_owned()),
        ..Options::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_taken_over_from_its_checkpoint_after_its_daemon_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = origin(tmp.path());
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let laptop = HostDaemon::start_with(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        on(),
        hub.host_config("laptop"),
        cloned("scheduled_run_working.jsonl", &origin),
    )
    .await;
    hub.online(&["laptop"]).await;
    hub.enable().await;
    let job_id = hub
        .add(job(
            "Nightly",
            ScheduleTime::At(at("2027-01-16T00:00:00Z")),
            3600,
        ))
        .await;
    let run = hub.run_now(&job_id).await;
    let runs = hub
        .runs_when(&job_id, |runs| runs[0].session_id.is_some())
        .await;
    assert_eq!(runs[0].host_id, Some(HostId::new("laptop")));
    let session = runs[0].session_id.clone().unwrap();
    laptop.status_when(&session, SessionStatus::Running).await;

    // The run's work so far reaches origin as its checkpoint while its turn runs.
    let worktree = laptop.worktree(&session).await;
    std::fs::write(worktree.join("findings.md"), "a bug in the parser\n").unwrap();
    assert_eq!(
        checkpointed(&origin, &run.run_id, "findings.md").await,
        "a bug in the parser\n"
    );

    // The laptop's daemon stops; past its lease, another host takes the run over.
    laptop.runtime.kill().await;
    let desktop = HostDaemon::start_with(
        &tmp.path().join("desktop"),
        "desktop",
        "alice",
        on(),
        hub.host_config("desktop"),
        cloned("scheduled_run_takeover.jsonl", &origin),
    )
    .await;
    hub.online(&["desktop"]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        hub.runs(&job_id).await[0].host_id,
        Some(HostId::new("laptop")),
        "not before its lease runs out"
    );
    clock.set("2027-01-15T03:04:30Z");
    let runs = hub
        .runs_when(&job_id, |runs| runs[0].state == RunState::Done)
        .await;
    assert_eq!(runs.len(), 1, "one run, handed over");
    let run = &runs[0];
    assert_eq!(run.host_id, Some(HostId::new("desktop")));
    assert_eq!(
        run.message.as_deref(),
        Some("taken over from laptop: it stopped renewing its lease"),
        "the handover is in the run's history"
    );
    let taken = run.session_id.clone().unwrap();
    assert_eq!(desktop.sessions().await, std::slice::from_ref(&taken));
    assert_eq!(
        desktop.schedule_run(&taken).await,
        Some(herder_protocol::RunRef {
            schedule_id: job_id.clone(),
            run_id: run.run_id.clone(),
        }),
        "a takeover's session is the run's too"
    );
    let resumed = desktop.worktree(&taken).await;
    assert_eq!(
        std::fs::read_to_string(resumed.join("findings.md")).unwrap(),
        "a bug in the parser\n",
        "the new session continues from the checkpoint"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_host_runs_out_of_accounts_is_released_and_finishes_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = origin(tmp.path());
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let laptop = HostDaemon::start_with(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        on(),
        hub.host_config("laptop"),
        Options {
            accounts: 2,
            ..cloned("scheduled_run_limit.jsonl", &origin)
        },
    )
    .await;
    hub.online(&["laptop"]).await;
    hub.enable().await;
    let job_id = hub
        .add(job(
            "Nightly",
            ScheduleTime::At(at("2027-01-16T00:00:00Z")),
            3600,
        ))
        .await;
    let run = hub.run_now(&job_id).await;

    // Both its accounts hit their limit, the second after failing over to it: the laptop
    // releases the run, and stops its session.
    let runs = hub
        .runs_when(&job_id, |runs| {
            runs[0].state == RunState::Pending && runs[0].message.is_some()
        })
        .await;
    assert_eq!(
        runs[0].message.as_deref(),
        Some("released by laptop: it ran out of accounts")
    );
    let sessions = laptop.sessions().await;
    let [stopped] = &sessions[..] else {
        panic!("the laptop ran the run more than once");
    };
    let stopped = stopped.clone();
    laptop.status_when(&stopped, SessionStatus::Archived).await;
    checkpointed(&origin, &run.run_id, "README.md").await;

    let desktop = HostDaemon::start_with(
        &tmp.path().join("desktop"),
        "desktop",
        "alice",
        on(),
        hub.host_config("desktop"),
        cloned("scheduled_run_takeover.jsonl", &origin),
    )
    .await;
    let runs = hub
        .runs_when(&job_id, |runs| runs[0].state == RunState::Done)
        .await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].host_id, Some(HostId::new("desktop")));
    assert_eq!(desktop.sessions().await.len(), 1);
    assert_eq!(
        laptop.sessions().await,
        [stopped],
        "the host out of accounts was not handed the run again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_lost_its_lease_stops_before_the_run_moves_and_stays_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = origin(tmp.path());
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let proxy = Proxy::start(hub.addr).await;
    let laptop = HostDaemon::start_with(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        on(),
        hub.host_config_via("laptop", proxy.addr),
        Options {
            clock: Some(clock.clone()),
            ..cloned("scheduled_run_working.jsonl", &origin)
        },
    )
    .await;
    hub.online(&["laptop"]).await;
    hub.enable().await;
    let job_id = hub
        .add(job(
            "Nightly",
            ScheduleTime::At(at("2027-01-16T00:00:00Z")),
            3600,
        ))
        .await;
    hub.run_now(&job_id).await;
    let runs = hub
        .runs_when(&job_id, |runs| runs[0].session_id.is_some())
        .await;
    let session = runs[0].session_id.clone().unwrap();
    laptop.status_when(&session, SessionStatus::Running).await;

    // The laptop loses the hub, as when it sleeps. Its lease, until 03:04, cannot be renewed:
    // half a minute before it runs out, the laptop stops the run's session on its own.
    proxy.cut();
    clock.set("2027-01-15T03:03:20Z");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(laptop.status(&session).await, SessionStatus::Running);
    clock.set("2027-01-15T03:03:40Z");
    laptop.status_when(&session, SessionStatus::Archived).await;
    assert_eq!(
        hub.runs(&job_id).await[0].state,
        RunState::Running,
        "the hub still counts the laptop's lease"
    );

    // Only then does the lease run out on the hub, which hands the run to another host.
    let _desktop = HostDaemon::start_with(
        &tmp.path().join("desktop"),
        "desktop",
        "alice",
        on(),
        hub.host_config("desktop"),
        cloned("scheduled_run_takeover.jsonl", &origin),
    )
    .await;
    hub.online(&["desktop"]).await;
    clock.set("2027-01-15T03:04:10Z");
    let runs = hub
        .runs_when(&job_id, |runs| runs[0].state == RunState::Done)
        .await;
    assert_eq!(runs[0].host_id, Some(HostId::new("desktop")));

    // The laptop comes back: it does not take the run up again.
    proxy.restore();
    hub.online(&["laptop"]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(laptop.sessions().await, std::slice::from_ref(&session));
    assert_eq!(laptop.status(&session).await, SessionStatus::Archived);
    assert_eq!(hub.runs(&job_id).await, runs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_holder_is_withdrawn_and_cannot_finish_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let device = DeviceKey::generate().unwrap();
    let mut stale = replicating_as(&hub, "stale", &device, true).await;
    say(&mut stale, &HostMessage::HostFacts(facts(&hub, 50))).await;
    hub.online(&["stale"]).await;
    hub.enable().await;
    let job_id = hub
        .add(job(
            "Later",
            ScheduleTime::At(at("2027-01-16T00:00:00Z")),
            3600,
        ))
        .await;
    let run = hub.run_now(&job_id).await;
    let HubMessage::OfferRun(offer) = next_message(&mut stale).await else {
        panic!("no offer");
    };
    assert_eq!(offer.checkpoint, None, "a fresh run");
    let accept = HostMessage::AcceptRun {
        run_id: run.run_id.clone(),
    };
    say(&mut stale, &accept).await;
    assert!(matches!(
        next_message(&mut stale).await,
        HubMessage::RunLease { .. }
    ));
    drop(stale);

    // Past the lease, the run goes to another host, as a takeover from its checkpoint.
    clock.set("2027-01-15T03:04:30Z");
    let mut fresh = replicating(&hub, "fresh").await;
    say(&mut fresh, &HostMessage::HostFacts(facts(&hub, 50))).await;
    let HubMessage::OfferRun(offer) = next_message(&mut fresh).await else {
        panic!("no takeover");
    };
    assert_eq!(
        offer.checkpoint,
        Some(format!("refs/herder/runs/{}", run.run_id))
    );
    say(&mut fresh, &accept).await;
    assert!(matches!(
        next_message(&mut fresh).await,
        HubMessage::RunLease { .. }
    ));

    // The old host comes back: its renewal is refused, and what it reports is not taken.
    let mut stale = replicating_as(&hub, "stale", &device, false).await;
    let renew = HostMessage::RenewRunLease {
        run_id: run.run_id.clone(),
    };
    say(&mut stale, &renew).await;
    assert_eq!(
        next_message(&mut stale).await,
        HubMessage::RunWithdrawn {
            run_id: run.run_id.clone()
        }
    );
    let done = HostMessage::RunUpdate {
        run_id: run.run_id.clone(),
        update: RunUpdate::Done,
    };
    say(&mut stale, &done).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let runs = hub.runs(&job_id).await;
    assert_eq!(runs[0].state, RunState::Running);
    assert_eq!(runs[0].host_id, Some(HostId::new("fresh")));
}

/// The daemon as an agent drives it, for `schedule` only: a schedule command goes to the
/// hub for the person the agent's user is, as the daemon's own control sends it once it has
/// authorized it.
struct HubControl {
    auth: Arc<Auth>,
    commands: Arc<HubCommands>,
}

impl herder_daemon::mcp::Control for HubControl {
    fn overview(&self) -> herder_daemon::mcp::ControlFuture<herder_daemon::mcp::Overview> {
        Box::pin(async {
            Ok(herder_daemon::mcp::Overview {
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
    ) -> herder_daemon::mcp::ControlFuture<CommandResult> {
        Box::pin(async { Ok(CommandResult::Applied) })
    }

    fn schedule(
        &self,
        _: SessionId,
        user_id: UserId,
        command: herder_protocol::ScheduleCommandBody,
    ) -> herder_daemon::mcp::ControlFuture<CommandResult> {
        let person = self
            .auth
            .person_of(&user_id)
            .expect("the owner is a person");
        let commands = Arc::clone(&self.commands);
        Box::pin(async move { commands.schedule(person, command).await })
    }
}

/// Calls the task tool `name` as the agent of `session` on `host`: its `structuredContent`.
async fn call_tool(
    host: &HostDaemon,
    session: &SessionId,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let result = call_tool_result(host, session, name, arguments).await;
    assert_ne!(result["isError"], true, "{result}");
    result["structuredContent"].clone()
}

/// Calls the task tool `name` as the agent of `session` on `host`: its whole result.
async fn call_tool_result(
    host: &HostDaemon,
    session: &SessionId,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (dir, session) = (host.dir.clone(), session.clone());
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    host.runtime
        .run(async move {
            let (mut input, shim_input) = tokio::io::duplex(1 << 16);
            let (shim_output, output) = tokio::io::duplex(1 << 16);
            let shim = tokio::spawn(async move {
                herder_daemon::mcp::shim(&dir, &session, shim_input, shim_output).await
            });
            input
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            tokio::time::timeout(TIMEOUT, BufReader::new(output).read_line(&mut line))
                .await
                .expect("no answer in time")
                .unwrap();
            if line.is_empty() {
                panic!("the shim ended: {:?}", shim.await);
            }
            shim.abort();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            response["result"].clone()
        })
        .await
}

/// An agent on a host schedules a job with the `schedule` tool, as the owner who prompted it,
/// and the hub then runs it on an eligible host when it fires.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_an_agent_schedules_runs_on_schedule() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        "alice",
        on(),
        hub.host_config("devbox"),
    )
    .await;
    hub.online(&["devbox"]).await;

    // Alice prompts an agent on the devbox; its turn ends with its MCP token granted.
    let (sessions, repo, owner) = (
        devbox.sessions.clone(),
        devbox.repo.clone(),
        devbox.owner.clone(),
    );
    let agent = devbox
        .runtime
        .run(async move {
            let create = CommandBody::CreateSession {
                repo: Some(repo.to_str().unwrap().to_owned()),
                project_id: None,
                branch: None,
                account_id: Some(AccountId::new("main")),
                provider: None,
                model: None,
                permission_mode: Some(PermissionMode::Ask),
                failover_pin: None,
                chat: false,
            };
            let CommandResult::SessionCreated { session_id } =
                sessions.handle(owner.clone(), create).await.unwrap()
            else {
                panic!("no session");
            };
            let prompt = CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text: PROMPT.into(),
                images: Vec::new(),
                files: Vec::new(),
            };
            sessions.handle(owner.clone(), prompt).await.unwrap();
            // Its turn started its CLI, which got its MCP token, and ended.
            let deadline = tokio::time::Instant::now() + TIMEOUT;
            loop {
                let events = sessions.read_since(&session_id, 0, 1000).await.unwrap();
                let ended = events.iter().any(|event| {
                    matches!(event.body, herder_protocol::EventBody::TurnCompleted { .. })
                });
                if ended {
                    return session_id;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the turn never ended"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;

    // Off, the tool fails, saying how to turn it on.
    let off = call_tool_result(
        &devbox,
        &agent,
        "schedule",
        serde_json::json!({ "action": "list" }),
    )
    .await;
    assert_eq!(off["isError"], true, "{off}");
    let error: serde_json::Value =
        serde_json::from_str(off["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["code"], "unavailable", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Scheduled jobs is off on this hub"),
        "{error}"
    );
    hub.enable().await;

    let created = call_tool(
        &devbox,
        &agent,
        "schedule",
        serde_json::json!({
            "action": "create",
            "name": "Nightly",
            "prompt": PROMPT,
            "cron": "0 3 * * *",
            "timezone": "UTC",
            "project_id": project(),
        }),
    )
    .await;
    let nightly = ScheduleId::new(created["schedule"]["schedule_id"].as_str().unwrap());
    let CommandResult::Schedules { schedules } = hub.send(CommandBody::ListSchedules).await else {
        panic!("no job list");
    };
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].schedule.schedule_id, nightly);
    assert_eq!(schedules[0].next_fire, Some(at("2027-01-15T03:00:00Z")));
    let listed = call_tool(
        &devbox,
        &agent,
        "schedule",
        serde_json::json!({ "action": "list" }),
    )
    .await;
    assert_eq!(listed["schedules"][0]["schedule_id"], nightly.as_str());

    clock.set("2027-01-15T03:00:01Z");
    let runs = hub
        .runs_when(&nightly, |runs| {
            runs.first().is_some_and(|r| r.state == RunState::Done)
        })
        .await;
    assert_eq!(runs[0].host_id, Some(HostId::new("devbox")));
    let run = runs[0]
        .session_id
        .clone()
        .expect("the run names its session");
    let on_devbox = devbox.sessions().await;
    assert!(
        on_devbox.contains(&run) && on_devbox.contains(&agent),
        "{on_devbox:?}"
    );
}

/// What a person asks for to create a session of the fake on `project_id` on the best machine.
fn best_machine(project_id: ProjectId) -> PlacementSpec {
    PlacementSpec {
        project_id,
        provider: fake(),
        model: None,
        permission_mode: None,
        needs: Vec::new(),
        prompt: Some(PROMPT.into()),
        images: Vec::new(),
        files: Vec::new(),
    }
}

/// The hub's answer to `place_session` with `spec`, from `client`.
async fn place(client: &Client, spec: PlacementSpec) -> Placement {
    match client
        .send(HostId::new("hub"), CommandBody::PlaceSession { spec })
        .await
        .unwrap()
    {
        CommandResult::Placement { placement } => placement,
        other => panic!("not a placement: {other:?}"),
    }
}

/// `placement_id` as the hub lists it, once `ready` holds of it.
async fn placement_when(
    hub: &Hub,
    placement_id: &PlacementId,
    ready: impl Fn(&PlacementState) -> bool,
) -> Placement {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let CommandResult::Placements { placements } = hub.send(CommandBody::ListPlacements).await
        else {
            panic!("no placement list");
        };
        let placement = placements
            .into_iter()
            .find(|p| p.placement_id == *placement_id)
            .expect("the request is listed");
        if ready(&placement.state) {
            return placement;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the request never got there: {placement:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_asked_for_on_the_best_machine_lands_where_the_rules_pick() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let spec = best_machine(project());

    // None of alice's machines is marked 24/7, and Scheduled jobs stays off: Best machine
    // takes any machine of hers.
    let laptop = HostDaemon::start(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        unmarked(),
        hub.host_config("laptop"),
    )
    .await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        "alice",
        unmarked(),
        hub.host_config("devbox"),
    )
    .await;
    // The most room of all, but it refuses what it is sent.
    let mut roomy = replicating(&hub, "roomy").await;
    let unmarked = HostFacts {
        always_on: false,
        ..facts(&hub, 90)
    };
    say(&mut roomy, &HostMessage::HostFacts(unmarked)).await;
    // More room still, and marked 24/7, but carol's: alice is not on it.
    let mut spare = replicating(&hub, "spare").await;
    let carols = HostFacts {
        owners: vec![PersonId::new("carol")],
        ..facts(&hub, 100)
    };
    say(&mut spare, &HostMessage::HostFacts(carols)).await;
    hub.online(&["laptop", "devbox", "roomy", "spare"]).await;

    // No machine has the project: the request waits, saying why.
    let elsewhere = place(
        &hub.client,
        best_machine(ProjectId::new("github.com/org/herder")),
    )
    .await;
    assert_eq!(
        elsewhere.state,
        PlacementState::Waiting {
            reason: WaitReason::NotCloned,
            message: "no online machine has herder cloned".into(),
        }
    );
    // A member on none of the machines waits for one that has them.
    let bob = hub.member("bob").await;
    let bobs = place(&bob, spec.clone()).await;
    assert!(
        matches!(
            bobs.state,
            PlacementState::Waiting {
                reason: WaitReason::NoMachine,
                ..
            }
        ),
        "{bobs:?}"
    );

    // The most headroom goes first; refused, the request goes to the next by the rules, the
    // fewest running sessions, then the same pick every time: the devbox.
    let asked = place(&hub.client, spec).await;
    assert_eq!(
        asked.state,
        PlacementState::Starting {
            host_id: HostId::new("roomy")
        }
    );
    let HubMessage::StartPlacedSession(start) = next_message(&mut roomy).await else {
        panic!("the roomiest machine was sent nothing");
    };
    assert_eq!(start.placement_id, asked.placement_id);
    assert_eq!(start.spec.prompt.as_deref(), Some(PROMPT));
    say(
        &mut roomy,
        &HostMessage::PlacedSessionStarted(PlacedSessionResult {
            placement_id: start.placement_id,
            outcome: PlacedSessionOutcome::Refused {
                message: "not today".into(),
            },
        }),
    )
    .await;
    let placed = placement_when(&hub, &asked.placement_id, |state| {
        matches!(state, PlacementState::Placed { .. })
    })
    .await;
    let PlacementState::Placed {
        host_id,
        session_id,
    } = placed.state
    else {
        unreachable!();
    };
    assert_eq!(host_id, HostId::new("devbox"));
    assert_eq!(devbox.sessions().await, std::slice::from_ref(&session_id));
    devbox.status_when(&session_id, SessionStatus::Idle).await;
    assert!(laptop.sessions().await.is_empty());

    // Cancelled, a waiting request is no longer listed.
    let CommandResult::Applied = hub
        .send(CommandBody::CancelPlacement {
            placement_id: elsewhere.placement_id.clone(),
        })
        .await
    else {
        panic!("not cancelled");
    };
    let CommandResult::Placements { placements } = hub.send(CommandBody::ListPlacements).await
    else {
        panic!("no placement list");
    };
    assert!(
        placements
            .iter()
            .all(|p| p.placement_id != elsewhere.placement_id)
    );

    // Once one of alice's machines is marked 24/7, it takes her sessions, though the others
    // have more room.
    let mut steady = replicating(&hub, "steady").await;
    say(&mut steady, &HostMessage::HostFacts(facts(&hub, 5))).await;
    hub.online(&["steady"]).await;
    let marked = place(&hub.client, best_machine(project())).await;
    assert_eq!(
        marked.state,
        PlacementState::Starting {
            host_id: HostId::new("steady")
        }
    );
    let HubMessage::StartPlacedSession(start) = next_message(&mut steady).await else {
        panic!("the 24/7 machine was sent nothing");
    };
    assert_eq!(start.placement_id, marked.placement_id);
    drop((spare, steady));
}

/// A session's first prompt carries the images and files it was asked for with, text or none;
/// what a prompt could not carry is refused at once, not sent to one machine after another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_placed_session_starts_with_its_images_and_files() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        "alice",
        unmarked(),
        hub.host_config("devbox"),
    )
    .await;
    hub.online(&["devbox"]).await;

    let png = b"\x89PNG\r\n\x1a\nscreenshot".to_vec();
    let image = |data: Vec<u8>| Image {
        media_type: "image/png".into(),
        data: Bytes(data),
    };
    for prompt in [Some(PROMPT.to_owned()), None] {
        let asked = place(
            &hub.client,
            PlacementSpec {
                prompt: prompt.clone(),
                images: vec![image(png.clone())],
                files: vec![PromptFile {
                    name: "notes.txt".into(),
                    data: Bytes(b"8pt, not 12".to_vec()),
                }],
                ..best_machine(project())
            },
        )
        .await;
        let placed = placement_when(&hub, &asked.placement_id, |state| {
            matches!(state, PlacementState::Placed { .. })
        })
        .await;
        let PlacementState::Placed { session_id, .. } = placed.state else {
            unreachable!();
        };
        let (text, attachments) = devbox.first_prompt(&session_id).await;
        assert_eq!(text, prompt.unwrap_or_default());
        let kept: Vec<_> = attachments
            .iter()
            .map(|kept| (kept.name.as_deref(), kept.size))
            .collect();
        assert_eq!(kept, [(None, png.len() as u64), (Some("notes.txt"), 11)]);
    }

    let refused = hub
        .client
        .send(
            HostId::new("hub"),
            CommandBody::PlaceSession {
                spec: PlacementSpec {
                    images: vec![image(b"not a png".to_vec())],
                    ..best_machine(project())
                },
            },
        )
        .await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info })
            if info.code == ErrorCode::BadRequest),
        "{refused:?}"
    );
    assert_eq!(devbox.sessions().await.len(), 2);
}

/// A machine too old to take a session's images and files is not sent it, which would start
/// without them; one that takes them is. What the hub holds for those waiting is bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_with_files_waits_for_a_machine_that_takes_them() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let mut old = replicating(&hub, "old").await;
    let too_old = HostFacts {
        placed_attachments: false,
        image_providers: Vec::new(),
        ..facts(&hub, 90)
    };
    say(&mut old, &HostMessage::HostFacts(too_old)).await;
    hub.online(&["old"]).await;
    let with_file = |bytes: usize| PlacementSpec {
        files: vec![PromptFile {
            name: "notes.txt".into(),
            data: Bytes(vec![b'n'; bytes]),
        }],
        ..best_machine(project())
    };

    let waiting = place(&hub.client, with_file(11)).await;
    assert!(
        matches!(&waiting.state, PlacementState::Waiting { reason: WaitReason::Needs, message }
            if message.contains("update herder")),
        "{:?}",
        waiting.state
    );
    // Text alone still goes there: the first thing it is sent.
    let text = place(&hub.client, best_machine(project())).await;
    let HubMessage::StartPlacedSession(start) = next_message(&mut old).await else {
        panic!("the old machine was sent nothing");
    };
    assert_eq!(start.placement_id, text.placement_id);

    let mut current = replicating(&hub, "current").await;
    say(&mut current, &HostMessage::HostFacts(facts(&hub, 5))).await;
    let HubMessage::StartPlacedSession(start) = next_message(&mut current).await else {
        panic!("the machine that takes files was sent nothing");
    };
    assert_eq!(start.placement_id, waiting.placement_id);
    assert_eq!(start.spec.files, with_file(11).files);
    drop(current);
    hub.online(&["old"]).await;

    // 60 MB waits; 10 more is over what the hub holds, and text is not.
    let ask = |spec| {
        hub.client
            .send(HostId::new("hub"), CommandBody::PlaceSession { spec })
    };
    for _ in 0..6 {
        ask(with_file(10 * 1024 * 1024)).await.unwrap();
    }
    let refused = ask(with_file(10 * 1024 * 1024)).await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info })
            if info.code == ErrorCode::Unavailable),
        "{refused:?}"
    );
    ask(best_machine(project())).await.unwrap();
}

/// A host that answers after the hub gave up on it still started the session: the request is
/// placed there, and sent to no host again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_started_late_is_still_placed() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let mut slow = replicating(&hub, "slow").await;
    say(&mut slow, &HostMessage::HostFacts(facts(&hub, 90))).await;
    hub.online(&["slow"]).await;
    let asked = place(&hub.client, best_machine(project())).await;
    let HubMessage::StartPlacedSession(start) = next_message(&mut slow).await else {
        panic!("the machine was sent nothing");
    };
    assert_eq!(start.placement_id, asked.placement_id);
    placement_when(&hub, &asked.placement_id, |state| {
        matches!(state, PlacementState::Waiting { .. })
    })
    .await;

    let session_id = SessionId::new("late");
    say(
        &mut slow,
        &HostMessage::PlacedSessionStarted(PlacedSessionResult {
            placement_id: start.placement_id,
            outcome: PlacedSessionOutcome::Started {
                session_id: session_id.clone(),
            },
        }),
    )
    .await;
    let placed = placement_when(&hub, &asked.placement_id, |state| {
        matches!(state, PlacementState::Placed { .. })
    })
    .await;
    assert_eq!(
        placed.state,
        PlacementState::Placed {
            host_id: HostId::new("slow"),
            session_id,
        }
    );
}
