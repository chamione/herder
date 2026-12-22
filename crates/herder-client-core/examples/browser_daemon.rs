//! A daemon with the fake adapter for the browser test (`tests/browser.rs`), which runs in a
//! headless browser and so cannot start one itself.
//!
//! It puts the person `alice` on the daemon with the recorded test passkey, as their owner,
//! and a session, both through a native client; then prints what the browser needs as
//! `NAME=value` lines and serves until killed:
//!
//! - `HERDER_BROWSER_TUNNEL`: the `ws://` address of the daemon's tunnel listener;
//! - `HERDER_BROWSER_FINGERPRINT`: the daemon's certificate fingerprint;
//! - `HERDER_BROWSER_PASSKEY`: alice's passkey, as the test authenticator exports it;
//! - `HERDER_BROWSER_SESSION`: the session's id.
//!
//! The tunnel listener refuses any upgrade with an `Origin` header, which a browser always
//! sends, so the address printed is a proxy in front of it that drops that header and passes
//! everything else through, as a tunnel would once the daemon admits browsers.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_daemon::auth::Auth;
use herder_daemon::auth::authenticator::{self, Authenticator};
use herder_daemon::login::Logins;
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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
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
    let passkey = Authenticator::of(&auth, "alice")
        .ok_or_else(|| anyhow::anyhow!("alice is not on the daemon"))?
        .export();

    let proxy = TcpListener::bind("127.0.0.1:0").await?;
    println!("HERDER_BROWSER_TUNNEL=ws://{}", proxy.local_addr()?);
    println!("HERDER_BROWSER_FINGERPRINT={fingerprint}");
    println!("HERDER_BROWSER_PASSKEY={passkey}");
    println!("HERDER_BROWSER_SESSION={session_id}");
    loop {
        let (browser, _) = proxy.accept().await?;
        tokio::spawn(async move {
            if let Err(err) = without_origin(browser, tunnel).await {
                eprintln!("proxying a browser's connection: {err:#}");
            }
        });
    }
}

/// Passes `browser`'s connection to the tunnel listener at `tunnel`, without the `Origin`
/// header of its upgrade request.
async fn without_origin(mut browser: TcpStream, tunnel: SocketAddr) -> anyhow::Result<()> {
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(head.len() < 16 * 1024, "the upgrade request is too long");
        if browser.read(&mut byte).await? == 0 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8(head)?;
    let kept: String = head
        .split_inclusive("\r\n")
        .filter(|line| !line.to_ascii_lowercase().starts_with("origin:"))
        .collect();
    let mut daemon = TcpStream::connect(tunnel).await?;
    daemon.write_all(kept.as_bytes()).await?;
    tokio::io::copy_bidirectional(&mut browser, &mut daemon).await?;
    Ok(())
}

/// Starts a daemon in `dir` with one account of the fake provider: its address, its tunnel
/// listener's, its certificate's fingerprint and its auth.
async fn start(dir: &Path) -> anyhow::Result<(SocketAddr, SocketAddr, String, Arc<Auth>)> {
    std::fs::create_dir_all(dir.join("tls"))?;
    let tls = Tls::load_or_create(&dir.join("tls"), "browser-test-host")?;
    let auth = Arc::new(Auth::open(dir)?);
    let fanout = Arc::new(Fanout::default());
    fanout.set_failover(FailoverSettings { pin: true });
    let fake = Provider::Other("fake".into());
    let mut adapters = Adapters::new();
    adapters.register(
        fake.clone(),
        Arc::new(FakeAdapter::new(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/mid_turn.jsonl"),
        )),
    );
    let mut accounts = Accounts::new();
    accounts.insert(
        AccountId::new("account-1"),
        AccountConfig {
            provider: fake,
            label: "Account 1".into(),
            config_dir: Some(dir.join("account")),
            fallback: false,
            endpoint: None,
        },
    );
    let turns = std::sync::atomic::AtomicU64::new(0);
    let setup = Setup {
        store: Store::open(dir.join("herder.db"))?,
        adapters,
        accounts,
        sink: Arc::clone(&fanout) as Arc<dyn session::EventSink>,
        turn_ids: Box::new(move || {
            let turn = turns.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            TurnId::new(format!("turn-{turn}"))
        }),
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
    let logins = Logins::new(HashMap::new(), dir.join("daemon.toml"), sessions.clone());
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
