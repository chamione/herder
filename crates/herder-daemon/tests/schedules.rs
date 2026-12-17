//! Scheduled jobs (`docs/specs/scheduled-jobs.md`): a hub whose clock the test moves on, and
//! host daemons running the fake adapter, each on its own runtime, over TLS on localhost. A
//! cron job and a one-shot job run on the eligible host; a restarted hub keeps its jobs and
//! catches up once; a fire during an active run is skipped and a run no host takes is missed;
//! a host with Run work from hub off, or another person's, never gets work; and placement
//! prefers the host whose accounts have the most room.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_client_core::auth::{DeviceKey, client_config};
use herder_daemon::Fanout;
use herder_daemon::auth::{Auth, PAIRING_TTL, authenticator};
use herder_daemon::config::{HubConfig, HubWorkConfig, Retention};
use herder_daemon::hub::{HubStore, LIVENESS_TIMEOUT, Replicator, Server, WakeOnEvent};
use herder_daemon::session::hub_work::HubWork;
use herder_daemon::session::{AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup};
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountHeadroom, AccountId, CommandBody, CommandResult, ErrorCode, HostFacts, HostHello,
    HostId, HostMessage, HubMessage, PermissionMode, Project, ProjectId, Provider,
    REPLICATION_VERSION, Role, RunState, ScheduleId, ScheduleRun, ScheduleSpec, ScheduleTime,
    SessionId, Timestamp, TurnId,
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

    /// Where a host replicates to, pairing as the host-only device `host`.
    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig::new(
            self.addr.to_string(),
            self.fingerprint.clone(),
            Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        )
    }

    async fn send(&self, command: CommandBody) -> CommandResult {
        self.client.send(HostId::new("hub"), command).await.unwrap()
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
}

impl HostDaemon {
    async fn start(
        dir: &Path,
        host: &str,
        owner: &str,
        work: HubWorkConfig,
        hub: HubConfig,
    ) -> Self {
        let runtime = Runtime::new();
        let (dir, host) = (dir.to_owned(), host.to_owned());
        let repo = dir.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let auth = Arc::new(Auth::open(&dir).unwrap());
        authenticator::enroll_known(&auth, owner, Role::Owner, &format!("fp-{owner}-{host}"));
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/session/scheduled_run.jsonl");
        let sessions = runtime
            .run(async move {
                let mut adapters = Adapters::new();
                adapters.register(fake(), Arc::new(FakeAdapter::new(script)));
                let mut accounts = Accounts::new();
                accounts.insert(
                    AccountId::new("main"),
                    AccountConfig {
                        provider: fake(),
                        label: "Main".into(),
                        config_dir: Some(dir.join("account")),
                        fallback: false,
                        endpoint: None,
                    },
                );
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
                sessions
                    .run_hub_work(Arc::new(HubWork::new(auth, work)))
                    .unwrap();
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
                    relayed: Arc::default(),
                    route: herder_daemon::hub::route::HubRoute::new(dir.clone(), None),
                };
                tokio::spawn(replicator.run(shutdown));
                sessions
            })
            .await;
        Self { runtime, sessions }
    }

    /// The host's sessions.
    async fn sessions(&self) -> Vec<SessionId> {
        let sessions = self.sessions.clone();
        self.runtime
            .run(async move { sessions.sessions().await.unwrap() })
            .await
            .into_iter()
            .map(|head| head.session_id)
            .collect()
    }
}

/// Takes work, in full access; Run work from hub on.
fn on() -> HubWorkConfig {
    HubWorkConfig::default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cron_job_and_a_one_shot_job_run_on_the_eligible_host() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&tmp.path().join("hub"), 0, &clock).await;
    let off = HubWorkConfig { run: false, ..on() };
    let laptop = HostDaemon::start(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        off,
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
    assert_eq!(devbox.sessions().await, [session]);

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
        "a host with Run work from hub off gets no work"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_hub_keeps_its_jobs_and_catches_up_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    let clock = TestClock::at("2027-01-15T02:59:00Z");
    let hub = Hub::start(&dir, 0, &clock).await;
    let port = hub.addr.port();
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
    // One host has Run work from hub off; the other is bob's, not the hub owner's.
    let off = HubWorkConfig { run: false, ..on() };
    let laptop = HostDaemon::start(
        &tmp.path().join("laptop"),
        "laptop",
        "alice",
        off,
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
    let config = client_config(&hub.fingerprint, &device).unwrap();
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
        addresses: Vec::new(),
        fingerprint: None,
        replication_version: REPLICATION_VERSION,
        host_id: HostId::new(host),
        host_name: host.into(),
        build: "test".into(),
        pairing_code: Some(hub.auth.mint_host(host, PAIRING_TTL).unwrap().code),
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
                if !matches!(message, HubMessage::ProviderLogins { .. }) {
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
        run_hub_work: true,
        max_permission: PermissionMode::AutoEdit,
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
