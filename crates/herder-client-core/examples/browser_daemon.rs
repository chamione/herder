//! A daemon with the fake adapter for the browser test (`tests/browser.rs`), which runs in a
//! headless browser and so cannot start one itself.
//!
//! It puts the person `alice` on the daemon with the recorded test passkey, as their owner,
//! the person `bob` as a member, and a session, all through native clients. A `codex` account
//! logs in with a stand-in for a vendor's device login, which prints a URL and asks for the
//! code `ABCD`. Its second account, `account-2`, runs `fixtures/web_turn.jsonl` for the session
//! the web app starts. Beside it runs a hub, which alice owns by the same passkey; the daemon is
//! linked to it and fetches its secrets there, so the web app can keep a bot's tokens on the
//! hub and put the bot on the daemon. Its bots never get their tokens, so nothing connects to a
//! chat, but their memory works. The session's repository is a project of the daemon's, whose
//! settings the web app changes. Its skill library is a folder of its own, which the web app writes skills to. The hub's
//! CLIProxyAPI is a stand-in whose sign-in takes a redirect address with the code `good`. The
//! library starts with the skill `review`. The daemon discovers projects, and a folder holds the
//! repository `web` for the web app to add as one, whose session runs
//! `fixtures/web_skill.jsonl` on `account-5`.
//!
//! It also leaves a session with every part a session shows, the tour: on `account-3`
//! (`fixtures/web_tour.jsonl`) it ran a sub-agent and replied, then got a pull request
//! linked, published an artifact and started a child on `account-4`
//! (`fixtures/web_child.jsonl`, for the tour as its `PRIMARY`), which reported back, all
//! through herder's MCP server as its CLI would; its second turn stays open, waiting on the
//! secret it requested, which the web app stores on the hub.
//!
//! It then writes what the browser needs as `NAME=value` lines to the file its one argument
//! names, and serves until killed. The file appears whole, so whoever waits for it reads every
//! line:
//!
//! - `HERDER_BROWSER_TUNNEL`: the `ws://` address of the daemon's tunnel listener;
//! - `HERDER_BROWSER_FINGERPRINT`: the daemon's certificate fingerprint;
//! - `HERDER_BROWSER_PASSKEY`: alice's passkey, as the test authenticator exports it;
//! - `HERDER_BROWSER_MEMBER_PASSKEY`: bob's;
//! - `HERDER_BROWSER_SESSION`: the session's id;
//! - `HERDER_BROWSER_HUB_TUNNEL`: the `ws://` address of the hub's tunnel listener;
//! - `HERDER_BROWSER_HUB_FINGERPRINT`: the hub's certificate fingerprint;
//! - `HERDER_BROWSER_TOUR`: the tour's id;
//! - `HERDER_BROWSER_FOLDERS`: the folder that holds the repository `web`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_daemon::auth::authenticator::{self, Authenticator};
use herder_daemon::auth::{Auth, PAIRING_TTL};
use herder_daemon::bots::{Bots, Runtime};
use herder_daemon::config::{HubConfig, Retention};
use herder_daemon::hub::cliproxyapi::Management;
use herder_daemon::hub::{
    self, ClientKeys, HostSecrets, HubStore, LIVENESS_TIMEOUT, Link, LinkSetup, SecretsKey,
    WakeOnEvent,
};
use herder_daemon::login::{LoginProgram, LoginStatus, Logins};
use herder_daemon::mcp;
use herder_daemon::projects::{self, Discovery, OnSessionsChanged, Overrides};
use herder_daemon::prs::{self, Fetched, GetFuture, GitHub, GraphqlFuture};
use herder_daemon::session::{AccountConfig, Accounts, Adapters, SessionManager, Setup};
use herder_daemon::settings::Settings;
use herder_daemon::skills::{Skills, SkillsSink};
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Server, Tls};
use herder_daemon::{Fanout, session};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, EventBody, FailoverSettings, HostId, PermissionMode,
    Provider, Role, SecretValue, SessionId, TurnId,
};
use herder_store::Store;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let env_file = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("usage: browser_daemon <env file>"))?;
    let tmp = tempfile::tempdir()?;
    let hub = start_hub(&tmp.path().join("hub")).await?;
    let dir = tmp.path().join("daemon");
    let (addr, tunnel, fingerprint, auth) = start(&dir, &hub).await?;

    let client = Client::open(
        tmp.path().join("client").display().to_string(),
        "herder-browser-fixture/0".into(),
    )?;
    let machine = authenticator::sign_in(
        &auth,
        &client,
        vec![addr.to_string()],
        &fingerprint,
        "alice",
    )
    .await?;
    let app = repo(&tmp.path().join("app"), "app")?;
    // The repository is a project of the daemon's too, whose settings the web app changes.
    let added = client
        .send(
            machine.host_id.clone(),
            CommandBody::AddProject { path: app.clone() },
        )
        .await?;
    anyhow::ensure!(
        matches!(added, CommandResult::ProjectAdded { .. }),
        "expected a project, got {added:?}"
    );
    let created = client
        .send(
            machine.host_id.clone(),
            CommandBody::CreateSession {
                repo: Some(app),
                project_id: None,
                branch: None,
                account_id: Some(AccountId::new("account-1")),
                provider: None,
                model: None,
                permission_mode: Some(PermissionMode::Ask),
                failover_pin: None,
                chat: false,
            },
        )
        .await?;
    let CommandResult::SessionCreated { session_id } = created else {
        anyhow::bail!("expected a session, got {created:?}");
    };
    let tour = tour(&client, &machine.host_id, &dir, &tmp.path().join("tour")).await?;
    drop(client);
    // A member: the daemon has an owner, so a new person joins as one.
    let member = Client::open(
        tmp.path().join("member").display().to_string(),
        "herder-browser-fixture/0".into(),
    )?;
    authenticator::sign_in(&auth, &member, vec![addr.to_string()], &fingerprint, "bob").await?;
    drop(member);
    let exported = |name: &str| {
        Authenticator::of(&auth, name)
            .map(|passkey| passkey.export())
            .ok_or_else(|| anyhow::anyhow!("{name} is not on the daemon"))
    };
    let passkey = exported("alice")?;
    let member_passkey = exported("bob")?;
    let folders = tmp.path().join("folders");
    std::fs::create_dir(&folders)?;
    repo(&folders.join("web"), "web")?;
    std::fs::create_dir(folders.join("notes"))?;

    // Written beside the file, then renamed over it: the file is never seen half written.
    let env = format!(
        "HERDER_BROWSER_TUNNEL=ws://{tunnel}\n\
         HERDER_BROWSER_FINGERPRINT={fingerprint}\n\
         HERDER_BROWSER_PASSKEY={passkey}\n\
         HERDER_BROWSER_MEMBER_PASSKEY={member_passkey}\n\
         HERDER_BROWSER_SESSION={session_id}\n\
         HERDER_BROWSER_HUB_TUNNEL=ws://{}\n\
         HERDER_BROWSER_HUB_FINGERPRINT={}\n\
         HERDER_BROWSER_TOUR={tour}\n\
         HERDER_BROWSER_FOLDERS={}\n",
        hub.tunnel,
        hub.fingerprint,
        folders.display()
    );
    let partial = env_file.with_extension("partial");
    std::fs::write(&partial, env)?;
    std::fs::rename(&partial, &env_file)?;
    std::future::pending::<()>().await;
    Ok(())
}

/// The hub, running.
struct Hub {
    addr: SocketAddr,
    tunnel: SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
}

/// Starts a hub in `dir` that keeps secrets, with alice its owner.
async fn start_hub(dir: &Path) -> anyhow::Result<Hub> {
    std::fs::create_dir_all(dir.join("tls"))?;
    let tls = Tls::load_or_create(&dir.join("tls"), "browser-test-hub")?;
    let fingerprint = tls.fingerprint().to_owned();
    let auth = Arc::new(Auth::open(dir)?);
    authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-hub");
    let server = hub::Server::new(
        tls,
        Arc::clone(&auth),
        HubStore::open(dir.join("hub.db"))?,
        Host {
            name: "browser-hub".into(),
            id: HostId::new("browser-hub"),
        },
        LIVENESS_TIMEOUT,
        Retention::default(),
        Some(SecretsKey::new(&[7; 32])),
    );
    let secret = SecretValue::new("management-secret")
        .ok_or_else(|| anyhow::anyhow!("an empty management secret"))?;
    server.use_cliproxyapi(ClientKeys::new(
        Management::new(&fake_cliproxyapi()?, secret),
        None,
    )?)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let tunnel = TcpListener::bind("127.0.0.1:0").await?;
    let tunnel_addr = tunnel.local_addr()?;
    tokio::spawn(server.run_tunneled(vec![listener], Some(tunnel), CancellationToken::new()));
    Ok(Hub {
        addr,
        tunnel: tunnel_addr,
        fingerprint,
        auth,
    })
}

/// A stand-in for a CLIProxyAPI's management API on localhost: its URL. It keeps the client
/// keys the hub puts there and the logins it holds; a sign-in waits for the address the
/// provider sent the browser to, and one with the code `good` signs in `ada@example.com`.
fn fake_cliproxyapi() -> anyhow::Result<String> {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        let mut keys = serde_json::json!([]);
        let mut credentials: Vec<serde_json::Value> = Vec::new();
        let mut waiting: HashMap<String, serde_json::Value> = HashMap::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut reader = std::io::BufReader::new(clone);
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                continue;
            }
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let mut words = head.split_whitespace();
            let method = words.next().unwrap_or_default().to_owned();
            let target = url::Url::parse(&format!("http://proxy{}", words.next().unwrap_or("/")));
            let Ok(target) = target else { continue };
            let param = |key: &str| {
                target
                    .query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            };
            let route = target
                .path()
                .strip_prefix("/v8/management")
                .unwrap_or_default();
            let answer = match (method.as_str(), route) {
                ("GET", "/config/access/api-keys") => keys.clone(),
                ("PUT", "/config/access/api-keys") => {
                    keys = body;
                    serde_json::json!({ "status": "ok" })
                }
                ("GET", "/credentials") => serde_json::json!({ "files": credentials }),
                ("DELETE", "/credentials") => {
                    let name = param("name");
                    credentials.retain(|c| c["name"] != name.as_str());
                    serde_json::json!({ "status": "ok" })
                }
                ("PATCH", "/credentials/fields") => {
                    if let Some(entry) = credentials.iter_mut().find(|c| c["name"] == body["name"])
                        && let Some(fields) = body.as_object()
                    {
                        for (field, value) in fields {
                            entry[field] = value.clone();
                        }
                    }
                    serde_json::json!({ "status": "ok" })
                }
                ("GET", "/oauth/auth-url") => {
                    let provider = param("provider");
                    let state = format!("state{}", waiting.len() + 1);
                    waiting.insert(
                        state.clone(),
                        serde_json::json!({ "status": "wait", "provider": provider }),
                    );
                    serde_json::json!({
                        "status": "ok",
                        "state": state,
                        "url": format!("https://{provider}.example/oauth?state={state}"),
                    })
                }
                ("POST", "/oauth/callback") => {
                    let state = body["state"].as_str().unwrap_or_default().to_owned();
                    let good = body["redirect_url"]
                        .as_str()
                        .and_then(|address| url::Url::parse(address).ok())
                        .is_some_and(|address| {
                            address.query_pairs().any(|(k, v)| k == "code" && v == "good")
                        });
                    if let Some(login) = waiting.get_mut(&state) {
                        let provider = login["provider"].clone();
                        *login = if good {
                            // The proxy keeps a login in a file named for it: signed in again,
                            // the same account replaces its file.
                            let name = format!(
                                "{}-ada@example.com.json",
                                provider.as_str().unwrap_or_default()
                            );
                            credentials.retain(|c| c["name"] != name.as_str());
                            credentials.push(serde_json::json!({
                                "name": name,
                                "provider": provider,
                                "email": "ada@example.com",
                                "status": "active",
                            }));
                            serde_json::json!({ "status": "ok" })
                        } else {
                            serde_json::json!({ "status": "error", "error": "Bad request" })
                        };
                    }
                    serde_json::json!({ "status": "ok" })
                }
                ("GET", "/oauth/status") => waiting.get(&param("state")).cloned().unwrap_or_else(
                    || serde_json::json!({ "status": "error", "error": "unknown or expired state" }),
                ),
                ("DELETE", "/oauth/session") => {
                    waiting.remove(&param("state"));
                    serde_json::json!({ "status": "ok" })
                }
                _ => serde_json::json!({ "error": "not_found" }),
            };
            let answer = answer.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    Ok(url)
}

/// Starts a daemon in `dir` with four accounts of fake providers, linked to `hub`: its address,
/// its tunnel listener's, its certificate's fingerprint and its auth.
async fn start(
    dir: &Path,
    hub: &Hub,
) -> anyhow::Result<(SocketAddr, SocketAddr, String, Arc<Auth>)> {
    std::fs::create_dir_all(dir.join("tls"))?;
    let tls = Tls::load_or_create(&dir.join("tls"), "browser-test-host")?;
    let auth = Arc::new(Auth::open(dir)?);
    // alice, by the passkey that makes her the same person on the hub.
    authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-daemon");
    let fanout = Arc::new(Fanout::default());
    let changed = Arc::new(Notify::new());
    fanout.set_failover(FailoverSettings { pin: true });
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut adapters = Adapters::new();
    let mut accounts = Accounts::new();
    for (n, provider, script) in [
        (1, "fake", "mid_turn.jsonl"),
        (2, "fake-web", "web_turn.jsonl"),
        (3, "fake-tour", "web_tour.jsonl"),
        (4, "fake-child", "web_child.jsonl"),
        (5, "fake-skill", "web_skill.jsonl"),
    ] {
        let provider = Provider::Other(provider.into());
        // The child's script names its primary, which `tour` writes once it has one.
        let script = match n {
            4 => dir.join(script),
            _ => fixtures.join(script),
        };
        adapters.register(provider.clone(), Arc::new(FakeAdapter::new(script)));
        accounts.insert(
            AccountId::new(format!("account-{n}")),
            AccountConfig {
                provider,
                label: format!("Account {n}"),
                config_dir: Some(dir.join(format!("account-{n}"))),
                fallback: false,
                endpoint: None,
            },
        );
    }
    let sessions_changed = Arc::new(Notify::new());
    let setup = Setup {
        store: Store::open(dir.join("herder.db"))?,
        adapters,
        accounts,
        sink: Arc::new(WakeOnEvent {
            next: Arc::new(OnSessionsChanged {
                next: Arc::clone(&fanout) as Arc<dyn session::EventSink>,
                notify: Arc::clone(&sessions_changed),
            }),
            notify: Arc::clone(&changed),
        }),
        // Each session here runs one turn at most, which its script names `turn-1`; so does a
        // session a rerun of the browser test starts against the same daemon.
        turn_ids: Box::new(|| TurnId::new("turn-1")),
        worktrees: Worktrees::new(dir.join("worktrees")),
        attachments: dir.join("attachments"),
        chats: dir.join("chats"),
    };
    let shutdown = CancellationToken::new();
    let sessions = SessionManager::open(setup, shutdown.clone()).await?;
    // The tour's CLI calls herder's tools; its secrets come from the hub, as the daemon's do.
    sessions.serve_mcp(mcp::Config {
        data_dir: dir.to_owned(),
        herder: PathBuf::from("herder"),
    })?;
    let secrets = Arc::new(HostSecrets::default());
    sessions.use_secrets(Arc::clone(&secrets))?;
    sessions
        .track_prs(prs::Config {
            data_dir: dir.to_owned(),
            herder: PathBuf::from("herder"),
            github: Arc::new(FakeGitHub),
            fast: prs::FAST,
            slow: prs::SLOW,
            follow_ups: false,
        })
        .await?;
    // Projects, as a person adds them; none is declared, and no folder is scanned.
    let projects = Arc::new(Overrides::new(
        dir.join("daemon.toml"),
        dir.join("project-icons"),
        projects::ProjectsConfig::default(),
    ));
    sessions.manage_projects(HostId::new("browser-host"), Arc::clone(&projects))?;
    tokio::spawn(
        Discovery {
            host: HostId::new("browser-host"),
            config: projects,
            fanout: Arc::clone(&fanout),
            sessions: sessions.clone(),
            sessions_changed,
            data_dir: dir.to_owned(),
        }
        .run(shutdown.clone()),
    );
    // The skill library, which the web app writes to, with one skill.
    let review = dir.join("skills/review");
    std::fs::create_dir_all(&review)?;
    std::fs::write(
        review.join("SKILL.md"),
        "---\nname: review\ndescription: Review the change for bugs\n---\n\nReview it.\n",
    )?;
    let skills = Arc::new(Skills::open(
        dir,
        &sessions.providers(),
        Arc::clone(&fanout) as Arc<dyn SkillsSink>,
    )?);
    sessions.deliver_skills(Arc::clone(&skills))?;
    skills.refresh().await;
    let me = Host {
        name: "browser-test".into(),
        id: HostId::new("browser-host"),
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
            secrets,
            local: None,
        },
        Some(HubConfig::new(
            hub.addr.to_string(),
            hub.fingerprint.clone(),
            Some(hub.auth.mint_host("browser-host", PAIRING_TTL)?.code),
        )),
    )?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let tunnel = TcpListener::bind("127.0.0.1:0").await?;
    let tunnel_addr = tunnel.local_addr()?;
    let fingerprint = tls.fingerprint().to_owned();
    let terminals = Terminals::new(Arc::clone(&fanout), PathBuf::from("/bin/sh"));
    let logins = Logins::new(
        // The login is fake; the account it adds is a real provider's, as the config holds.
        HashMap::from([(Provider::Codex, fake_login())]),
        dir.join("daemon.toml"),
        sessions.clone(),
    );
    let bot_sessions = sessions.clone();
    let server = Server::new(
        tls,
        Arc::clone(&auth),
        Arc::clone(&fanout),
        sessions,
        terminals,
        logins,
        me,
    );
    server.link_hub(Arc::new(link))?;
    let config = herder_daemon::Config::load_file(&dir.join("daemon.toml"))?;
    let settings = Settings::new(&config, None, shutdown.clone());
    server.manage_settings(Arc::new(settings))?;
    // Owners list, put and remove bots, and change what they remember. The bots run on host
    // secrets no hub fills, so none ever reaches its chat: each waits for the hub.
    let bots = Arc::new(Bots::new(&config));
    let (events, _) = tokio::sync::broadcast::channel(herder_daemon::bots::EVENTS);
    bots.start(
        Runtime {
            host: herder_daemon::bots::runner::Host {
                host_id: HostId::new("browser-host"),
                sessions: bot_sessions,
                names: Arc::new(|_| None),
            },
            secrets: Arc::new(HostSecrets::default()),
            events,
            shutdown: shutdown.clone(),
        },
        &config.bots,
    )?;
    server.manage_bots(bots)?;
    tokio::spawn(server.run_tunneled(vec![listener], Some(tunnel), shutdown));
    Ok((addr, tunnel_addr, fingerprint, auth))
}

/// A stand-in for a provider's device login: prints a URL, reads the code typed in the
/// terminal, and succeeds only for `ABCD`.
fn fake_login() -> LoginProgram {
    let script = r#"echo "Open https://example.com/device to log in"
printf 'Code: '
read code
[ "$code" = "ABCD" ] || exit 1
touch "$FAKE_CONFIG_DIR/logged-in"
echo "Logged in"
"#;
    LoginProgram {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        config_env: vec!["FAKE_CONFIG_DIR".into()],
        status: LoginStatus {
            args: vec!["-c".into(), r#"[ -e "$FAKE_CONFIG_DIR/logged-in" ]"#.into()],
            logged_in_field: None,
        },
    }
}

/// Leaves the tour on the machine `host`, whose data dir is `dir`, in a repository at `repo`:
/// see the crate docs. Its id.
async fn tour(
    client: &Client,
    host: &HostId,
    dir: &Path,
    repo_dir: &Path,
) -> anyhow::Result<SessionId> {
    let created = client
        .send(
            host.clone(),
            CommandBody::CreateSession {
                repo: Some(repo(repo_dir, "app")?),
                project_id: None,
                branch: None,
                account_id: Some(AccountId::new("account-3")),
                provider: None,
                model: None,
                permission_mode: Some(PermissionMode::FullAccess),
                failover_pin: None,
                chat: false,
            },
        )
        .await?;
    let CommandResult::SessionCreated { session_id: tour } = created else {
        anyhow::bail!("expected the tour, got {created:?}");
    };
    let child = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/web_child.jsonl"),
    )?;
    std::fs::write(
        dir.join("web_child.jsonl"),
        child.replace("PRIMARY", tour.as_str()),
    )?;
    let events = client.subscribe_session(host.clone(), tour.clone())?;
    let mut seen: Vec<EventBody> = Vec::new();
    let mut until = async |what: &str, done: &dyn Fn(&[EventBody]) -> bool| {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !done(&seen) {
                let Some(update) = events.next().await else {
                    anyhow::bail!("the tour's events ended");
                };
                seen.extend(update.events.into_iter().map(|event| event.body));
            }
            Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("the tour never {what}"))?
    };
    let prompt = |text: &str| CommandBody::SendPrompt {
        session_id: tour.clone(),
        text: text.into(),
        images: Vec::new(),
        files: Vec::new(),
    };
    let turns = |n: usize| {
        move |seen: &[EventBody]| {
            seen.iter()
                .filter(|body| matches!(body, EventBody::TurnCompleted { .. }))
                .count()
                >= n
        }
    };

    client.send(host.clone(), prompt("Show me around.")).await?;
    until("ended its first turn", &turns(1)).await?;
    client
        .send(
            host.clone(),
            CommandBody::LinkPr {
                session_id: tour.clone(),
                number: 7,
            },
        )
        .await?;
    until("linked its pull request", &|seen| {
        seen.iter()
            .any(|body| matches!(body, EventBody::PrLinked { .. }))
    })
    .await?;
    tool(
        dir,
        &tour,
        "publish",
        json!({ "title": "Tour notes", "html": "<h1>The tour</h1><p>Three crates.</p>" }),
    )
    .await?;
    tool(
        dir,
        &tour,
        "spawn",
        json!({ "task": "Check the docs", "prompt": "Read the docs.", "provider": "fake-child" }),
    )
    .await?;
    until("heard from its child", &|seen| {
        seen.iter()
            .any(|body| matches!(body, EventBody::ChildReported { .. }))
    })
    .await?;

    // The second turn stays open on the secret the agent asks for, which the browser answers.
    client
        .send(host.clone(), prompt("Now ask me for a secret."))
        .await?;
    until("started its second turn", &|seen| {
        seen.iter()
            .filter(|body| matches!(body, EventBody::TurnStarted { .. }))
            .count()
            >= 2
    })
    .await?;
    let (dir, asking) = (dir.to_owned(), tour.clone());
    tokio::spawn(async move {
        let request = json!({
            "set": "work",
            "name": "GITHUB_TOKEN",
            "description": "A token to read the organization's repositories: github.com/settings/tokens → Fine-grained tokens → Generate new token, read-only",
        });
        if let Err(err) = tool(&dir, &asking, "request_secret", request).await {
            eprintln!("request_secret: {err:#}");
        }
    });
    until("asked for its secret", &|seen| {
        seen.iter().any(|body| {
            matches!(
                body,
                EventBody::ApprovalRequested {
                    secret_request: Some(_),
                    ..
                }
            )
        })
    })
    .await?;
    Ok(tour)
}

/// Calls herder's MCP tool `name` with `arguments` as the session `session`'s CLI would,
/// through the MCP socket in the data dir `dir`; fails when the tool does.
async fn tool(dir: &Path, session: &SessionId, name: &str, arguments: Value) -> anyhow::Result<()> {
    let (mut input, shim_input) = tokio::io::duplex(1 << 16);
    let (shim_output, output) = tokio::io::duplex(1 << 16);
    let (dir, session) = (dir.to_owned(), session.clone());
    let shim =
        tokio::spawn(async move { mcp::shim(&dir, &session, shim_input, shim_output).await });
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    input.write_all(format!("{request}\n").as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(output).read_line(&mut line).await?;
    drop(input);
    let response: Value = serde_json::from_str(&line)?;
    anyhow::ensure!(
        response["result"]["isError"] != json!(true) && response.get("error").is_none(),
        "{name} failed: {response}"
    );
    shim.await??;
    Ok(())
}

/// A GitHub with one pull request, #7 of `acme/app`, open and passing.
struct FakeGitHub;

impl GitHub for FakeGitHub {
    fn get<'a>(&'a self, _host: &'a str, path: &'a str, _etag: Option<&'a str>) -> GetFuture<'a> {
        let body = match path {
            "repos/acme/app/pulls/7" => Some(json!({
                "number": 7,
                "html_url": "https://github.com/acme/app/pull/7",
                "title": "Tour the session screens",
                "state": "open",
                "draft": false,
                "merged_at": null,
                "mergeable": true,
                "created_at": "2026-12-01T08:00:00Z",
                "head": {"sha": format!("{:040x}", 7), "ref": "herder/tour"},
            })),
            _ if path.starts_with("repos/acme/app/commits/") && path.contains("/check-runs") => {
                Some(json!({
                    "total_count": 1,
                    "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}],
                }))
            }
            _ if path.starts_with("repos/acme/app/commits/") => {
                Some(json!({ "state": "success", "total_count": 0, "statuses": [] }))
            }
            _ => None,
        };
        let fetched = match body {
            Some(body) => Fetched::Modified { etag: None, body },
            None => Fetched::NotFound,
        };
        Box::pin(async move { Ok(fetched) })
    }

    fn graphql<'a>(
        &'a self,
        _host: &'a str,
        _query: &'a str,
        _variables: &'a Value,
    ) -> GraphqlFuture<'a> {
        Box::pin(async {
            Ok(json!({"repository": {"pullRequest": {"reviewThreads": {"nodes": []}}}}))
        })
    }
}

/// A git repository with one commit whose `origin` is `acme/<name>` on GitHub, for a session
/// to work on.
fn repo(dir: &Path, name: &str) -> anyhow::Result<String> {
    let origin = format!("https://github.com/acme/{name}.git");
    std::fs::create_dir(dir)?;
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["commit", "--quiet", "--allow-empty", "-m", "init"],
        &["remote", "add", "origin", origin.as_str()],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
    }
    Ok(dir.display().to_string())
}
