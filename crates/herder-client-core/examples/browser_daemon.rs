//! A daemon with the fake adapter for the browser test (`tests/browser.rs`), which runs in a
//! headless browser and so cannot start one itself.
//!
//! It puts the person `alice` on the daemon with the recorded test passkey, as their owner,
//! the person `bob` as a member, and a session, all through native clients. A `codex` account
//! logs in with a stand-in for a vendor's device login, which prints a URL and asks for the
//! code `ABCD`. Its second account, `account-2`, runs `fixtures/web_turn.jsonl` for the session
//! the web app starts. Beside it runs a hub, which alice owns by the same passkey; the daemon is
//! linked to it and fetches its secrets there, so the web app can keep a bot's tokens on the
//! hub and put the bot on the daemon. The daemon runs no bot: nothing connects to a chat. Its
//! skill library is a folder of its own, which the web app writes skills to. The hub's
//! CLIProxyAPI is a stand-in whose sign-in takes a redirect address with the code `good`. It then writes
//! what the browser needs as `NAME=value` lines to the file its one argument names, and serves
//! until killed. The file appears whole, so whoever waits for it reads every line:
//!
//! - `HERDER_BROWSER_TUNNEL`: the `ws://` address of the daemon's tunnel listener;
//! - `HERDER_BROWSER_FINGERPRINT`: the daemon's certificate fingerprint;
//! - `HERDER_BROWSER_PASSKEY`: alice's passkey, as the test authenticator exports it;
//! - `HERDER_BROWSER_MEMBER_PASSKEY`: bob's;
//! - `HERDER_BROWSER_SESSION`: the session's id;
//! - `HERDER_BROWSER_HUB_TUNNEL`: the `ws://` address of the hub's tunnel listener;
//! - `HERDER_BROWSER_HUB_FINGERPRINT`: the hub's certificate fingerprint.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_daemon::auth::authenticator::{self, Authenticator};
use herder_daemon::auth::{Auth, PAIRING_TTL};
use herder_daemon::bots::Bots;
use herder_daemon::config::{HubConfig, Retention};
use herder_daemon::hub::cliproxyapi::Management;
use herder_daemon::hub::{
    self, ClientKeys, HubStore, LIVENESS_TIMEOUT, Link, LinkSetup, SecretsKey, WakeOnEvent,
};
use herder_daemon::login::{LoginProgram, LoginStatus, Logins};
use herder_daemon::session::{AccountConfig, Accounts, Adapters, SessionManager, Setup};
use herder_daemon::settings::Settings;
use herder_daemon::skills::{Skills, SkillsSink};
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Server, Tls};
use herder_daemon::{Fanout, session};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, FailoverSettings, HostId, PermissionMode, Provider,
    Role, SecretValue, TurnId,
};
use herder_store::Store;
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
    let created = client
        .send(
            machine.host_id,
            CommandBody::CreateSession {
                repo: Some(repo(&tmp.path().join("app"))?),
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

    // Written beside the file, then renamed over it: the file is never seen half written.
    let env = format!(
        "HERDER_BROWSER_TUNNEL=ws://{tunnel}\n\
         HERDER_BROWSER_FINGERPRINT={fingerprint}\n\
         HERDER_BROWSER_PASSKEY={passkey}\n\
         HERDER_BROWSER_MEMBER_PASSKEY={member_passkey}\n\
         HERDER_BROWSER_SESSION={session_id}\n\
         HERDER_BROWSER_HUB_TUNNEL=ws://{}\n\
         HERDER_BROWSER_HUB_FINGERPRINT={}\n",
        hub.tunnel, hub.fingerprint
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

/// Starts a daemon in `dir` with two accounts of fake providers, linked to `hub`: its address,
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
    ] {
        let provider = Provider::Other(provider.into());
        adapters.register(
            provider.clone(),
            Arc::new(FakeAdapter::new(fixtures.join(script))),
        );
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
    let setup = Setup {
        store: Store::open(dir.join("herder.db"))?,
        adapters,
        accounts,
        sink: Arc::new(WakeOnEvent {
            next: Arc::clone(&fanout) as Arc<dyn session::EventSink>,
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
    // The skill library, which the web app writes to.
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
            secrets: Arc::default(),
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
    // Owners list, put and remove bots; none starts.
    server.manage_bots(Arc::new(Bots::new(&config)))?;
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

/// A git repository with one commit, for the session to work on.
fn repo(dir: &Path) -> anyhow::Result<String> {
    std::fs::create_dir(dir)?;
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["commit", "--quiet", "--allow-empty", "-m", "init"],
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
