//! A daemon with the fake adapter for the browser test (`tests/browser.rs`), which runs in a
//! headless browser and so cannot start one itself.
//!
//! It puts the person `alice` on the daemon with the recorded test passkey, as their owner,
//! the person `bob` as a member, and a session, all through native clients. A `codex` account
//! logs in with a stand-in for a vendor's device login, which prints a URL and asks for the
//! code `ABCD`. Its second account, `account-2`, runs
//! `fixtures/web_turn.jsonl` for the session the web app starts. It then prints what the browser needs as
//! `NAME=value` lines and serves until killed:
//!
//! - `HERDER_BROWSER_TUNNEL`: the `ws://` address of the daemon's tunnel listener;
//! - `HERDER_BROWSER_FINGERPRINT`: the daemon's certificate fingerprint;
//! - `HERDER_BROWSER_PASSKEY`: alice's passkey, as the test authenticator exports it;
//! - `HERDER_BROWSER_MEMBER_PASSKEY`: bob's;
//! - `HERDER_BROWSER_SESSION`: the session's id.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_daemon::auth::Auth;
use herder_daemon::auth::authenticator::{self, Authenticator};
use herder_daemon::login::{LoginProgram, LoginStatus, Logins};
use herder_daemon::session::{AccountConfig, Accounts, Adapters, SessionManager, Setup};
use herder_daemon::settings::Settings;
use herder_daemon::terminal::Terminals;
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Server, Tls};
use herder_daemon::{Fanout, session};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, FailoverSettings, HostId, PermissionMode, Provider,
    TurnId,
};
use herder_store::Store;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("daemon");
    let (addr, tunnel, fingerprint, auth) = start(&dir).await?;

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

    println!("HERDER_BROWSER_TUNNEL=ws://{tunnel}");
    println!("HERDER_BROWSER_FINGERPRINT={fingerprint}");
    println!("HERDER_BROWSER_PASSKEY={passkey}");
    println!("HERDER_BROWSER_MEMBER_PASSKEY={member_passkey}");
    println!("HERDER_BROWSER_SESSION={session_id}");
    std::future::pending::<()>().await;
    Ok(())
}

/// Starts a daemon in `dir` with two accounts of fake providers: its address, its tunnel
/// listener's, its certificate's fingerprint and its auth.
async fn start(dir: &Path) -> anyhow::Result<(SocketAddr, SocketAddr, String, Arc<Auth>)> {
    std::fs::create_dir_all(dir.join("tls"))?;
    let tls = Tls::load_or_create(&dir.join("tls"), "browser-test-host")?;
    let auth = Arc::new(Auth::open(dir)?);
    let fanout = Arc::new(Fanout::default());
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
        sink: Arc::clone(&fanout) as Arc<dyn session::EventSink>,
        // Each session here runs one turn at most, which its script names `turn-1`; so does a
        // session a rerun of the browser test starts against the same daemon.
        turn_ids: Box::new(|| TurnId::new("turn-1")),
        worktrees: Worktrees::new(dir.join("worktrees")),
        attachments: dir.join("attachments"),
        chats: dir.join("chats"),
    };
    let shutdown = CancellationToken::new();
    let sessions = SessionManager::open(setup, shutdown.clone()).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let tunnel = TcpListener::bind("127.0.0.1:0").await?;
    let tunnel_addr = tunnel.local_addr()?;
    let fingerprint = tls.fingerprint().to_owned();
    let host = Host {
        name: "browser-test".into(),
        id: HostId::new("browser-host"),
    };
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
        host,
    );
    let config = herder_daemon::Config::load_file(&dir.join("daemon.toml"))?;
    let settings = Settings::new(&config, None, shutdown.clone());
    server.manage_settings(Arc::new(settings))?;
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
