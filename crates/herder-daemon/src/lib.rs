//! Daemon runtime: the WebSocket server and the agent sessions it hosts.

pub mod accounts;
pub mod artifact_web;
pub mod auth;
pub mod bots;
mod browse;
pub mod config;
pub mod data_dir;
pub mod fanout;
pub mod handoff;
pub mod hub;
mod listen;
pub mod logging;
pub mod login;
pub mod mcp;
mod migrate;
mod models;
mod needs;
pub mod projects;
pub mod providers;
pub mod prs;
pub mod resources;
pub mod service;
pub mod session;
pub mod settings;
pub mod skills;
pub mod stalls;
mod telemetry;
pub mod terminal;
pub mod trackers;
pub mod update;
pub mod usage;
pub mod worktree;
pub mod ws;

use std::sync::Arc;

use anyhow::{Context, Result};
use herder_protocol::HostId;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

pub use config::Config;
pub use data_dir::DataDir;
pub use fanout::Fanout;

/// rustls's *ring* provider, which herder uses everywhere.
///
/// rustls 0.23.48 deprecated it for lacking post-quantum key exchange, with no undeprecated
/// *ring* replacement; the only alternative, aws-lc-rs, builds C with cmake, which herder's
/// static musl, iOS and Flatpak builds avoid.
#[expect(deprecated)]
pub(crate) fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// How the daemon stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// On SIGTERM or Ctrl-C.
    Stopped,
    /// An owner asked it to start again ([`settings`]).
    Restart,
    /// An owner updated its binary ([`update`]): it starts again on the new one, and so does
    /// the service of the hub or daemon next to it.
    Updated,
}

/// Runs the daemon until SIGTERM, Ctrl-C or an owner's restart or update, then shuts down
/// cleanly.
pub fn run(config: Config) -> Result<Exit> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the tokio runtime")?
        .block_on(async {
            let shutdown = CancellationToken::new();
            let mut sigterm =
                signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
            let token = shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = sigterm.recv() => info!("received SIGTERM, shutting down"),
                    result = tokio::signal::ctrl_c() => match result {
                        Ok(()) => info!("received Ctrl-C, shutting down"),
                        Err(err) => error!("cannot listen for Ctrl-C, shutting down: {err}"),
                    },
                }
                token.cancel();
            });
            if config.mode == config::Mode::Hub {
                hub::serve(&config, shutdown).await?;
            } else {
                let adapters = accounts::adapters(&config.binaries, &config.clis);
                let probes = accounts::probes(&config.binaries, &config.clis);
                let local_hub = hub::install::LocalHub::system()
                    .inspect_err(|err| warn!("cannot run a hub on this machine: {err:#}"))
                    .ok();
                let accounts = config.accounts.clone();
                serve(&config, adapters, probes, accounts, local_hub, shutdown).await?;
            }
            Ok(if update::updated() {
                Exit::Updated
            } else if settings::restart_requested() {
                Exit::Restart
            } else {
                Exit::Stopped
            })
        })
}

/// Opens the data dir, the journal and the TLS identity, then serves clients until `shutdown`,
/// running sessions on `accounts` through `adapters` and reading their usage with `probes`.
/// `local_hub` is the hub an owner may run on this machine; `None` refuses that.
pub async fn serve(
    config: &Config,
    adapters: session::Adapters,
    probes: usage::Probes,
    accounts: session::Accounts,
    local_hub: Option<hub::install::LocalHub>,
    shutdown: CancellationToken,
) -> Result<()> {
    let data_dir = DataDir::open(&config.data_dir)?;
    migrate::start(config, data_dir.root())?;
    let host = ws::Host {
        id: HostId::new(data_dir.host_id().to_string()),
        name: host_name(),
    };
    let tls = ws::Tls::load_or_create(&data_dir.root().join("tls"), &host.name)?;
    let store_path = data_dir.root().join("db/herder.db");
    let store = herder_store::Store::open(&store_path)
        .with_context(|| format!("opening the journal {}", store_path.display()))?;
    let auth = Arc::new(auth::Auth::open(data_dir.root())?);
    for (id, account) in &accounts {
        match &account.config_dir {
            Some(dir) if !dir.is_dir() => warn!(
                account_id = %id,
                "config dir {} does not exist yet; log in to {} there first",
                dir.display(),
                account.provider.as_str()
            ),
            _ => info!(account_id = %id, provider = account.provider.as_str(), "account loaded"),
        }
    }
    let auth_names = Arc::clone(&auth);
    let fanout = Arc::new(Fanout::default());
    let terminals = terminal::Terminals::new(Arc::clone(&fanout), terminal::login_shell());
    let sessions_changed = Arc::new(tokio::sync::Notify::new());
    let mut sink: Arc<dyn session::EventSink> = Arc::new(terminal::KillOnArchive {
        next: Arc::new(projects::OnSessionsChanged {
            next: Arc::clone(&fanout) as Arc<dyn session::EventSink>,
            notify: Arc::clone(&sessions_changed),
        }),
        terminals: terminals.clone(),
    });
    // Always woken, as an owner may link a hub while the daemon runs.
    let journal_grew = Arc::new(tokio::sync::Notify::new());
    sink = Arc::new(hub::WakeOnEvent {
        next: sink,
        notify: Arc::clone(&journal_grew),
    });
    let (bot_events, _) = tokio::sync::broadcast::channel(bots::EVENTS);
    sink = Arc::new(bots::Watch {
        next: sink,
        events: bot_events.clone(),
    });
    let setup = session::Setup {
        store,
        adapters,
        accounts,
        sink,
        turn_ids: session::ulid_turn_ids(),
        worktrees: worktree::Worktrees::new(data_dir.root().join("worktrees")),
        attachments: data_dir.root().join("attachments"),
        chats: data_dir.chats(),
    };
    let sessions = session::SessionManager::open(setup, shutdown.clone()).await?;
    let projects = Arc::new(projects::Overrides::new(
        config.path.clone(),
        data_dir.root().join("project-icons"),
        config.projects.clone(),
    ));
    sessions.manage_projects(host.id.clone(), Arc::clone(&projects))?;
    tokio::spawn(sessions.clone().sweep_archived_worktrees(shutdown.clone()));
    sessions.checkpoint_turns(worktree::checkpoint::Config {
        dir: data_dir.root().join("checkpoints"),
        keep: worktree::checkpoint::KEEP,
        push_timeout: worktree::checkpoint::PUSH_TIMEOUT,
    })?;
    sessions.edit_artifacts(Arc::new(session::artifact_edit::ArtifactEdits::open(
        Arc::clone(&auth),
        data_dir.root(),
    )?))?;
    sessions.run_hub_work(Arc::new(session::hub_work::HubWork::new(
        Arc::clone(&auth),
        config.path.clone(),
        config.hub_work,
    )))?;
    let secrets = Arc::new(hub::HostSecrets::default());
    sessions.use_secrets(Arc::clone(&secrets))?;
    sessions
        .use_hub_logins(data_dir.root().join("hub-accounts"))
        .await?;
    let bots = Arc::new(bots::Bots::new(config));
    sessions.serve_bots(bots.lookup())?;
    bots.start(
        bots::Runtime {
            host: bots::runner::Host {
                host_id: host.id.clone(),
                sessions: sessions.clone(),
                names: Arc::new(move |user_id| auth_names.name(user_id)),
            },
            secrets: Arc::clone(&secrets),
            events: bot_events,
            shutdown: shutdown.clone(),
        },
        &config.bots,
    )?;
    // The machine's own VPN, as the apps and `herder vpn` on it imported it: the daemon's
    // connections to its hub, and those it opens for the clients on this machine, go through
    // it (`docs/remote-access.md`, The daemon is the brain).
    let own_vpn = config
        .profile_dir
        .clone()
        .map(|dir| Arc::new(herder_client_core::wireguard::Tunnels::new(dir)));
    if let Some(own_vpn) = &own_vpn {
        tokio::spawn({
            let (own_vpn, shutdown) = (Arc::clone(own_vpn), shutdown.clone());
            async move {
                let mut every = tokio::time::interval(std::time::Duration::from_secs(5));
                loop {
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        _ = every.tick() => own_vpn.close_idle(),
                    }
                }
            }
        });
    }
    let link = Arc::new(hub::Link::start(
        hub::LinkSetup {
            config_file: config.path.clone(),
            host: host.clone(),
            sessions: sessions.clone(),
            changed: journal_grew,
            data_dir: data_dir.root().to_owned(),
            own_vpn: own_vpn.clone(),
            shutdown: shutdown.clone(),
            secrets,
            local: local_hub,
        },
        config.hub.clone(),
    )?);
    tokio::spawn(
        projects::Discovery {
            host: host.id.clone(),
            config: projects,
            fanout: Arc::clone(&fanout),
            sessions: sessions.clone(),
            sessions_changed,
            data_dir: data_dir.root().to_owned(),
        }
        .run(shutdown.clone()),
    );
    let scopes = Arc::new(resources::Scopes::detect(config.resources.clone()).await);
    sessions.limit_resources(Arc::clone(&scopes))?;
    sessions.configure_failover(config.failover.clone())?;
    sessions.generate_titles(
        config.titles.clone(),
        accounts::title_clis(&config.binaries, &config.clis),
    )?;
    let docker = Arc::new(resources::Docker::new("docker"));
    sessions.track_containers(Arc::clone(&docker))?;
    fanout.set_failover(config.failover.settings());
    tokio::spawn({
        let fanout = Arc::clone(&fanout);
        let sessions = sessions.clone();
        let shutdown = shutdown.clone();
        let docker = Arc::clone(&docker);
        async move {
            let worktrees = || sessions.worktrees();
            resources::run_sampler(&scopes, &docker, worktrees, &fanout, shutdown).await;
        }
    });
    let admission = Arc::new(resources::Admission::new(
        config.resources.budget(resources::cores()),
        Box::new(resources::ProcHost::default()),
    ));
    sessions.admit_turns(Arc::clone(&admission))?;
    let settings = Arc::new(settings::Settings::new(
        config,
        Some(Arc::clone(&admission)),
        shutdown.clone(),
    ));
    sessions.use_mcp_servers(settings.mcp_servers())?;
    let budget = admission.budget();
    info!(
        max_turns = budget.max_turns,
        min_memory_available = budget.min_memory_available,
        max_memory_pressure = budget.max_memory_pressure,
        max_load = budget.max_load,
        "agent turns are admitted within this host's capacity"
    );
    tokio::spawn({
        let fanout = Arc::clone(&fanout);
        let shutdown = shutdown.clone();
        async move { admission.run(&fanout, shutdown).await }
    });
    let herder = herder_binary()?;
    sessions.serve_mcp(mcp::Config {
        data_dir: data_dir.root().to_owned(),
        herder: herder.clone(),
    })?;
    sessions
        .track_prs(prs::Config {
            data_dir: data_dir.root().to_owned(),
            herder,
            github: Arc::new(prs::GhCli),
            fast: prs::FAST,
            slow: prs::SLOW,
            follow_ups: config.follow_ups.pr_events,
        })
        .await?;
    sessions.watch_stalls(stalls::Config {
        after: std::time::Duration::from_secs(config.follow_ups.stall_after_secs),
        max_nudges: config.follow_ups.max_stall_nudges,
        pr_events: config.follow_ups.pr_events,
        interval: stalls::INTERVAL,
    })?;
    sessions.track_usage(usage::Config {
        probes,
        dir: data_dir.root().join("usage"),
        interval: usage::INTERVAL,
        fresh: usage::FRESH,
    })?;
    let skills = Arc::new(skills::Skills::open(
        data_dir.root(),
        &sessions.providers(),
        Arc::clone(&fanout) as Arc<dyn skills::SkillsSink>,
    )?);
    sessions.deliver_skills(Arc::clone(&skills))?;
    let listing = sessions.clone();
    tokio::spawn(async move {
        skills.pull().await;
        if let Err(err) = listing.list_skills().await {
            warn!("cannot list the sessions' skills: {err:#}");
        }
    });
    sessions.resume().await?;
    let listeners = listen::bind(&config.listen).await?;
    let listen = listen::local_addrs(&listeners)?;
    let tunnel = listen::bind_tunnel(config.tunnel).await?;
    let control = auth::control::bind(data_dir.root())?;
    tokio::spawn(auth::control::serve(
        control,
        Arc::clone(&auth),
        auth::control::Daemon {
            fingerprint: tls.fingerprint().to_owned(),
            listen: listen.clone(),
            public: settings.public_addresses(),
            hub: None,
            remote_access: None,
        },
        shutdown.clone(),
    ));
    info!(
        host_id = %data_dir.host_id(),
        data_dir = %data_dir.root().display(),
        listen = ?listen,
        tunnel = ?config.tunnel,
        tls_fingerprint = tls.fingerprint(),
        "herder daemon started"
    );
    let logins = login::Logins::new(
        login::programs(&config.binaries, &config.clis),
        config.path.clone(),
        sessions.clone(),
    );
    let providers = providers::Providers::new(config.binaries.clone(), config.clis.clone());
    providers.publish_to(Arc::clone(&fanout));
    tokio::spawn({
        let providers = providers.clone();
        let shutdown = shutdown.clone();
        async move { providers.run(shutdown).await }
    });
    tokio::spawn(models::run(
        data_dir.root().join("models.json"),
        providers.clone(),
        shutdown.clone(),
    ));
    let fingerprint = tls.fingerprint().to_owned();
    let server = ws::Server::new(
        tls,
        auth,
        fanout,
        sessions.clone(),
        terminals.clone(),
        logins,
        host,
    );
    server.manage_providers(providers)?;
    link.serve_relayed(server.relayed(shutdown.clone()))?;
    server.link_hub(link)?;
    if let Some(own_vpn) = own_vpn {
        // The apps on this machine find the daemon by this note, at any port it listens on:
        // they reach it at loopback.
        if let Some(port) = listen.first().map(std::net::SocketAddr::port) {
            let host_id = HostId::new(data_dir.host_id().to_string());
            if let Err(err) = own_vpn.announce(&host_id, port, &fingerprint) {
                warn!("the apps on this machine connect directly: {err:#}");
            }
        }
        server.serve_gateway(own_vpn)?;
    }
    server.manage_settings(settings)?;
    server.manage_bots(bots)?;
    sessions.serve_control(server.control())?;
    server.run_tunneled(listeners, tunnel, shutdown).await;
    terminals.close_all();
    info!("herder daemon stopped");
    Ok(())
}

/// The running herder binary, for session git hooks to call. After an update replaced it on
/// disk, Linux reports the old path with ` (deleted)`; the new binary is at that path.
pub(crate) fn herder_binary() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("locating the herder binary")?;
    let path = exe.to_string_lossy();
    Ok(match path.strip_suffix(" (deleted)") {
        Some(path) => path.into(),
        None => exe,
    })
}

/// This machine's host name, for display.
pub fn host_name() -> String {
    nix::unistd::gethostname()
        .ok()
        .and_then(|name| name.into_string().ok())
        .unwrap_or_else(|| "unknown".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serve_returns_once_shutdown_is_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let config = Config {
            path: tmp.path().join("daemon.toml"),
            listen: vec!["127.0.0.1:0".parse().unwrap()],
            tunnel: Some("127.0.0.1:0".parse().unwrap()),
            public_addresses: Vec::new(),
            data_dir: tmp.path().join("data"),
            profile_dir: None,
            log: config::LogConfig::default(),
            migrated: Vec::new(),
            accounts: session::Accounts::new(),
            binaries: Default::default(),
            clis: Default::default(),
            failover: Default::default(),
            titles: Default::default(),
            follow_ups: Default::default(),
            resources: Default::default(),
            projects: Default::default(),
            mode: config::Mode::Host,
            hub: None,
            hub_work: Default::default(),
            retention: Default::default(),
            cliproxyapi: None,
            cliproxyapi_endpoint: None,
            hub_web: None,
            hub_web_settings: None,
            mcp_servers: Vec::new(),
            bots: Vec::new(),
            self_update: None,
            telemetry: Default::default(),
        };
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                serve(
                    &config,
                    session::Adapters::new(),
                    usage::Probes::new(),
                    session::Accounts::new(),
                    None,
                    shutdown,
                )
                .await
            }
        });
        shutdown.cancel();
        task.await.unwrap().unwrap();
        assert!(tmp.path().join("data/host-id").is_file());
        assert!(tmp.path().join("data/db/herder.db").is_file());
        assert!(tmp.path().join("data/tls/cert.pem").is_file());
        assert!(tmp.path().join("data/control.sock").exists());
        assert!(tmp.path().join("data/mcp.sock").exists());
    }
}
