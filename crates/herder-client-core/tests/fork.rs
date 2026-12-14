//! Handing a session off between machines: real daemons, with the fake adapter, over TLS on
//! localhost, each with a clone of one repository. The client relays a session's history from
//! its machine to another, whether that one has a hub or not. Once the session's machine is
//! offline, a hub the client reaches relays it, else the destination's hub is the only way.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use herder_adapters::fake::FakeAdapter;
use herder_adapters::{Adapter, StartFuture, StartRequest};
use herder_client_core::{Client, ConnectionState, Error};
use herder_daemon::Fanout;
use herder_daemon::auth::authenticator;
use herder_daemon::auth::{Auth, PAIRING_TTL};
use herder_daemon::config::{HubConfig, Retention};
use herder_daemon::hub::{HubStore, LIVENESS_TIMEOUT, Link, LinkSetup};
use herder_daemon::login::Logins;
use herder_daemon::projects::{Discovery, OnSessionsChanged, Overrides, ProjectsConfig};
use herder_daemon::session::{AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup};
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::{Worktrees, checkpoint};
use herder_daemon::ws::{Host, Server, Tls};
use herder_protocol::{
    AccountId, Bytes, CommandBody, CommandResult, ErrorCode, Event, EventBody, HostId, Image,
    ItemBody, PermissionMode, ProjectId, Provider, SessionId, SessionStatus, TurnId,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

fn account() -> AccountId {
    AccountId::new("account-1")
}

fn project() -> ProjectId {
    ProjectId::new("github.com/acme/app")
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

/// A bare origin with one commit, cloned at `<dir>/app` for each of `dirs`. Each clone's
/// origin is `acme/app` on GitHub, which git rewrites to the bare one, so checkpoints reach it.
fn clones(root: &Path, dirs: &[&Path]) -> PathBuf {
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
    let github = "git@github.com:acme/app.git";
    for dir in dirs {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["clone", "--quiet", origin.to_str().unwrap(), "app"]);
        let app = dir.join("app");
        git(&app, &["remote", "set-url", "origin", github]);
        let rewrite = format!("url.{}.insteadOf", origin.display());
        git(&app, &["config", &rewrite, github]);
    }
    origin
}

/// The fake adapter, taking images.
struct Seeing(FakeAdapter);

impl Adapter for Seeing {
    fn accepts_images(&self) -> bool {
        true
    }

    fn start(&self, request: StartRequest) -> StartFuture {
        self.0.start(request)
    }
}

/// A running daemon.
/// Where a client signs in to a machine as its owner, the person `alice`.
struct Entry {
    auth: Arc<Auth>,
    hosts: Vec<String>,
    fingerprint: String,
}

impl Entry {
    async fn sign_in(&self, client: &Client) {
        authenticator::sign_in(
            &self.auth,
            client,
            self.hosts.clone(),
            &self.fingerprint,
            "alice",
        )
        .await
        .unwrap();
    }
}

struct Daemon {
    entry: Entry,
    repo: String,
    shutdown: CancellationToken,
}

/// Starts a daemon on `<dir>/app`, with project discovery, checkpoints and `hub` as its
/// `[hub]`; a client signs in as its owner at its entry.
async fn daemon(dir: &Path, id: &str, hub: Option<HubConfig>) -> Daemon {
    let shutdown = CancellationToken::new();
    std::fs::create_dir_all(dir.join("tls")).unwrap();
    let tls = Tls::load_or_create(&dir.join("tls"), id).unwrap();
    let auth = Arc::new(Auth::open(dir).unwrap());
    let fanout = Arc::new(Fanout::default());
    let fake = Provider::Other("fake".into());
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../herder-daemon/fixtures/session/fork_a.jsonl");
    let mut adapters = Adapters::new();
    adapters.register(fake.clone(), Arc::new(Seeing(FakeAdapter::new(script))));
    let mut accounts = Accounts::new();
    accounts.insert(
        account(),
        AccountConfig {
            provider: fake,
            label: "Account 1".into(),
            config_dir: Some(dir.join("account")),
            fallback: false,
            endpoint: None,
        },
    );
    let sessions_changed = Arc::new(tokio::sync::Notify::new());
    let setup = Setup {
        store: herder_store::Store::open(dir.join("herder.db")).unwrap(),
        adapters,
        accounts,
        sink: Arc::new(OnSessionsChanged {
            next: Arc::clone(&fanout) as Arc<dyn EventSink>,
            notify: Arc::clone(&sessions_changed),
        }),
        turn_ids: {
            let turns = AtomicU64::new(0);
            Box::new(move || {
                TurnId::new(format!("turn-{}", turns.fetch_add(1, Ordering::SeqCst) + 1))
            })
        },
        worktrees: Worktrees::new(dir.join("worktrees")),
        attachments: dir.join("attachments"),
        chats: dir.join("chats"),
    };
    let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
    sessions
        .checkpoint_turns(checkpoint::Config {
            dir: dir.join("checkpoints"),
            keep: checkpoint::KEEP,
            push_timeout: TIMEOUT,
        })
        .unwrap();
    let host = Host {
        id: HostId::new(id),
        name: id.into(),
    };
    tokio::spawn(
        Discovery {
            host: host.id.clone(),
            config: Arc::new(Overrides::new(
                dir.join("daemon.toml"),
                dir.join("project-icons"),
                ProjectsConfig::default(),
            )),
            fanout: Arc::clone(&fanout),
            sessions: sessions.clone(),
            sessions_changed,
            data_dir: dir.join("data"),
        }
        .run(shutdown.clone()),
    );
    let link = Link::start(
        LinkSetup {
            config_file: dir.join("daemon.toml"),
            host: host.clone(),
            sessions: sessions.clone(),
            changed: Arc::new(tokio::sync::Notify::new()),
            data_dir: dir.to_owned(),
            profile_dir: None,
            shutdown: shutdown.clone(),
            secrets: Default::default(),
            local: None,
        },
        hub,
    )
    .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fingerprint = tls.fingerprint().to_owned();
    let terminals = Terminals::new(Arc::clone(&fanout), PathBuf::from("/bin/sh"));
    let logins = Logins::new(HashMap::new(), dir.join("daemon.toml"), sessions.clone());
    let server = Server::new(
        tls,
        Arc::clone(&auth),
        fanout,
        sessions,
        terminals,
        logins,
        host,
    );
    server.link_hub(Arc::new(link)).unwrap();
    tokio::spawn(server.run(vec![listener], shutdown.clone()));
    Daemon {
        entry: Entry {
            auth,
            hosts: vec![addr.to_string()],
            fingerprint,
        },
        repo: dir.join("app").to_str().unwrap().to_owned(),
        shutdown,
    }
}

/// A hub nothing answers at.
fn dead_hub() -> HubConfig {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    HubConfig::new(address, "00".repeat(32), None)
}

/// A running hub that backs up images.
struct Hub {
    entry: Entry,
    config: HubConfig,
    auth: Arc<Auth>,
    shutdown: CancellationToken,
}

impl Hub {
    /// Starts a hub on `dir`; a client signs in as its owner at its entry.
    async fn start(dir: &Path) -> Self {
        std::fs::create_dir_all(dir.join("tls")).unwrap();
        let tls = Tls::load_or_create(&dir.join("tls"), "hub").unwrap();
        let auth = Arc::new(Auth::open(dir).unwrap());
        let store = HubStore::open(dir.join("hub.db")).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let fingerprint = tls.fingerprint().to_owned();
        let host = Host {
            id: HostId::new("hub"),
            name: "hub".into(),
        };
        let server = herder_daemon::hub::Server::new(
            tls,
            Arc::clone(&auth),
            store,
            host,
            LIVENESS_TIMEOUT,
            Retention::default(),
            None,
        );
        let shutdown = CancellationToken::new();
        tokio::spawn(server.run(vec![listener], shutdown.clone()));
        let entry = Entry {
            auth: Arc::clone(&auth),
            hosts: vec![addr.clone()],
            fingerprint: fingerprint.clone(),
        };
        let config = HubConfig {
            attachments: true,
            ..HubConfig::new(addr, fingerprint, None)
        };
        Self {
            entry,
            config,
            auth,
            shutdown,
        }
    }

    /// Where `host` replicates to, as the host-only device a host linked from a client is:
    /// the hub refuses it reads of other hosts' sessions.
    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig {
            pairing_code: Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
            ..self.config.clone()
        }
    }
}

async fn create(client: &Client, host: &str, repo: &str) -> SessionId {
    let command = CommandBody::CreateSession {
        repo: Some(repo.to_owned()),
        project_id: None,
        branch: None,
        account_id: Some(account()),
        provider: None,
        model: None,
        permission_mode: Some(PermissionMode::Ask),
        failover_pin: None,
        chat: false,
    };
    let created = client.send(HostId::new(host), command).await.unwrap();
    let CommandResult::SessionCreated { session_id } = created else {
        panic!("expected a session, got {created:?}");
    };
    session_id
}

/// Waits until `done` holds of the client's machines.
async fn until(client: &Client, what: &str, done: impl Fn(&[herder_client_core::Machine]) -> bool) {
    let changes = client.changes();
    tokio::time::timeout(TIMEOUT, async {
        while !done(&client.machines()) {
            assert!(changes.next().await);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

/// The whole journal of a session, as the client streams it.
async fn journal(client: &Client, host: &str, session_id: &SessionId) -> Vec<Event> {
    let host = HostId::new(host);
    let subscription = client
        .subscribe_session(host.clone(), session_id.clone())
        .unwrap();
    client.synced(host).await.unwrap();
    subscription.next().await.unwrap().events
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_hands_off_to_another_machine_through_the_client() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = ["a", "b", "c"].map(|name| tmp.path().join(name));
    let origin = clones(tmp.path(), &[&dirs[0], &dirs[1], &dirs[2]]);
    // A runs the session, B has no hub, and C's hub does not answer.
    let a = daemon(&dirs[0], "host-a", None).await;
    let b = daemon(&dirs[1], "host-b", None).await;
    let c = daemon(&dirs[2], "host-c", Some(dead_hub())).await;
    let client = Client::open(
        tmp.path().join("client").display().to_string(),
        "herder-tui/test".into(),
    )
    .unwrap();
    for daemon in [&a, &b, &c] {
        daemon.entry.sign_in(&client).await;
    }
    let session_id = create(&client, "host-a", &a.repo).await;
    // B and C know their clones of the project by a session of their own.
    create(&client, "host-b", &b.repo).await;
    create(&client, "host-c", &c.repo).await;
    until(&client, "every machine resolved its project", |machines| {
        machines.iter().all(|m| {
            !m.sessions.is_empty() && m.sessions.iter().all(|s| s.project_id == Some(project()))
        })
    })
    .await;

    // A turn with an image, checkpointed to origin.
    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()),
    };
    client
        .send(
            HostId::new("host-a"),
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text: "First.".into(),
                images: vec![image.clone()],
                files: Vec::new(),
            },
        )
        .await
        .unwrap();
    until(&client, "the turn ended", |machines| {
        machines[0].sessions.iter().any(|s| {
            s.session_id == session_id && s.head_seq > 3 && s.status == SessionStatus::Idle
        })
    })
    .await;
    let checkpoint = format!("refs/herder/{session_id}/turn-");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while !git(&origin, &["for-each-ref", "--format=%(refname)"]).contains(&checkpoint) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no checkpoint on origin"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let a_journal = journal(&client, "host-a", &session_id).await;

    // A is up: B, without a hub, and C, with one, both take the history relayed from A.
    for destination in ["host-b", "host-c"] {
        let forked = client
            .fork_session(
                HostId::new("host-a"),
                session_id.clone(),
                HostId::new(destination),
                None,
            )
            .await
            .unwrap();
        let CommandResult::SessionForked {
            session_id: fork,
            forked_from,
            from_host_id,
            ..
        } = forked
        else {
            panic!("expected a fork, got {forked:?}");
        };
        assert_eq!(
            (&forked_from, from_host_id.as_str()),
            (&session_id, "host-a")
        );
        let copy = journal(&client, destination, &fork).await;
        for (copied, original) in copy.iter().zip(&a_journal).skip(1) {
            assert_eq!((copied.seq, &copied.body), (original.seq, &original.body));
        }
        assert!(copy[a_journal.len()..].iter().any(|event| matches!(
            &event.body,
            EventBody::SessionForked { from_session, from_host }
                if *from_session == session_id && from_host.as_str() == "host-a"
        )));
        // The image came along.
        let attachment_id = copy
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
        let fetched = client
            .send(
                HostId::new(destination),
                CommandBody::GetAttachment {
                    session_id: fork.clone(),
                    attachment_id,
                    preview: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fetched,
            CommandResult::Attachment {
                media_type: image.media_type.clone(),
                data: image.data.clone(),
            }
        );
    }

    // A session forks onto its own machine from its own journal.
    let local = client
        .fork_session(
            HostId::new("host-a"),
            session_id.clone(),
            HostId::new("host-a"),
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(local, CommandResult::SessionForked { .. }),
        "{local:?}"
    );

    // A goes offline: no machine the client reaches holds the session, and neither B nor C
    // reads it from a hub of its own.
    a.shutdown.cancel();
    until(&client, "host-a is offline", |machines| {
        !matches!(machines[0].connection, ConnectionState::Connected)
    })
    .await;
    for destination in ["host-b", "host-c"] {
        let refused = client
            .fork_session(
                HostId::new("host-a"),
                session_id.clone(),
                HostId::new(destination),
                None,
            )
            .await
            .unwrap_err();
        let Error::Rejected { info } = refused else {
            panic!("expected a refusal, got {refused:?}");
        };
        assert_eq!(info.code, ErrorCode::NotFound);
        assert_eq!(
            info.message,
            "host-a is offline, and no other machine you are signed in to holds the session; \
             sign in to its hub to fork it from there"
        );
    }
    b.shutdown.cancel();
    c.shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_of_an_offline_machine_hands_off_through_a_hub_the_client_reaches() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = ["a", "b"].map(|name| tmp.path().join(name));
    clones(tmp.path(), &[&dirs[0], &dirs[1]]);
    // A and B replicate to the hub as host-only devices: neither reads the other there.
    let hub = Hub::start(&tmp.path().join("hub")).await;
    let a = daemon(&dirs[0], "host-a", Some(hub.host_config("host-a"))).await;
    let b = daemon(&dirs[1], "host-b", Some(hub.host_config("host-b"))).await;
    let client = Client::open(
        tmp.path().join("client").display().to_string(),
        "herder-tui/test".into(),
    )
    .unwrap();
    for entry in [&a.entry, &b.entry, &hub.entry] {
        entry.sign_in(&client).await;
    }
    let session_id = create(&client, "host-a", &a.repo).await;
    create(&client, "host-b", &b.repo).await;
    until(&client, "both hosts resolved their project", |machines| {
        machines[..2].iter().all(|m| {
            !m.sessions.is_empty() && m.sessions.iter().all(|s| s.project_id == Some(project()))
        })
    })
    .await;

    // A turn with an image, backed up to the hub.
    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()),
    };
    client
        .send(
            HostId::new("host-a"),
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text: "First.".into(),
                images: vec![image.clone()],
                files: Vec::new(),
            },
        )
        .await
        .unwrap();
    until(&client, "the turn ended", |machines| {
        machines[0].sessions.iter().any(|s| {
            s.session_id == session_id && s.head_seq > 3 && s.status == SessionStatus::Idle
        })
    })
    .await;
    let a_journal = journal(&client, "host-a", &session_id).await;
    let head_seq = a_journal.last().unwrap().seq;
    until(&client, "the hub has the whole session", |machines| {
        machines[2].sessions.iter().any(|s| {
            s.session_id == session_id
                && s.host_id == Some(HostId::new("host-a"))
                && s.head_seq == head_seq
                && s.project_id == Some(project())
        })
    })
    .await;
    let first_image = |journal: &[Event]| {
        journal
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
            .unwrap()
    };
    let get_image = CommandBody::GetAttachment {
        session_id: session_id.clone(),
        attachment_id: first_image(&a_journal),
        preview: false,
    };
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while client
        .send(HostId::new("hub"), get_image.clone())
        .await
        .is_err()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the image never reached the hub"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A goes offline: the client relays the session from the hub to B.
    a.shutdown.cancel();
    until(&client, "host-a is offline", |machines| {
        !matches!(machines[0].connection, ConnectionState::Connected)
    })
    .await;
    let forked = client
        .fork_session(
            HostId::new("host-a"),
            session_id.clone(),
            HostId::new("host-b"),
            None,
        )
        .await
        .unwrap();
    let CommandResult::SessionForked {
        session_id: fork,
        forked_from,
        from_host_id,
        ..
    } = forked
    else {
        panic!("expected a fork, got {forked:?}");
    };
    assert_eq!(
        (&forked_from, from_host_id.as_str()),
        (&session_id, "host-a")
    );
    let copy = journal(&client, "host-b", &fork).await;
    for (copied, original) in copy.iter().zip(&a_journal).skip(1) {
        assert_eq!((copied.seq, &copied.body), (original.seq, &original.body));
    }
    let fetched = client
        .send(
            HostId::new("host-b"),
            CommandBody::GetAttachment {
                session_id: fork.clone(),
                attachment_id: first_image(&copy),
                preview: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fetched,
        CommandResult::Attachment {
            media_type: image.media_type,
            data: image.data,
        }
    );
    b.shutdown.cancel();
    hub.shutdown.cancel();
}
