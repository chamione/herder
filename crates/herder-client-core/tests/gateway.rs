//! The daemon is the brain: on a device that runs a herder daemon, that daemon owns every
//! outside connection. The client reaches its other machines through it, and a WireGuard
//! config imported once on the device serves both the client's connections and the daemon's
//! own to its hub. When the daemon stops, the client connects directly and says so.
//!
//! The daemons are `herder_daemon::serve` and `herder_daemon::hub::serve`, in this process.
//! The hub is reached only at a home address inside the user's WireGuard server,
//! `herder_wireguard::Endpoint`, which forwards each connection to it, as a router's server
//! routes it to the machine.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use herder_client_core::{Client, ConnectionState, GatewayState, Machine};
use herder_daemon::auth::authenticator::Join;
use herder_daemon::auth::control::{self, Request, Response};
use herder_protocol::{CommandBody, CommandResult, HostId};
use herder_wireguard::{Endpoint, IpCidr, Key, Peer};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(60);

/// The hub's address at home, which only the WireGuard server reaches.
const HOME: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
/// The device's address inside the tunnel.
const DEVICE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 2);

struct Daemon {
    data_dir: PathBuf,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Daemon {
    /// Starts a daemon on `dir`, a hub if `hub`, reading the machine's profile in `profile`.
    async fn start(dir: &Path, hub: bool, profile: &Path) -> Self {
        let data_dir = dir.join("data");
        let config = dir.join("daemon.toml");
        let mode = if hub { "mode = \"hub\"\n" } else { "" };
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            &config,
            format!(
                "listen = \"127.0.0.1:0\"\ndata_dir = {:?}\nprofile_dir = {:?}\n{mode}\n\
                 [projects]\ndir = {:?}\n",
                data_dir.to_str().unwrap(),
                profile.to_str().unwrap(),
                dir.join("Projects").to_str().unwrap()
            ),
        )
        .unwrap();
        let loaded = herder_daemon::Config::load(Some(&config)).unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                if hub {
                    return herder_daemon::hub::serve(&loaded, shutdown).await;
                }
                let (adapters, accounts) = (Default::default(), Default::default());
                herder_daemon::serve(
                    &loaded,
                    adapters,
                    Default::default(),
                    accounts,
                    None,
                    shutdown,
                )
                .await
            }
        });
        let socket = data_dir.join(control::SOCKET);
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        while !socket.exists() {
            assert!(tokio::time::Instant::now() < deadline, "no control socket");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self {
            data_dir,
            shutdown,
            task,
        }
    }

    async fn claim_code(&self) -> (String, Vec<String>, String) {
        let data_dir = self.data_dir.clone();
        let own = tokio::task::spawn_blocking(move || control::request(&data_dir, &Request::Own));
        let Response::Own(info) = own.await.unwrap().unwrap() else {
            panic!("no claim code");
        };
        (info.code, info.addresses, info.fingerprint)
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.task.await.unwrap().unwrap();
    }
}

/// The user's WireGuard server: it routes each connection to the home address to `daemon`.
async fn server(device: &Key, daemon: SocketAddr) -> Arc<Endpoint> {
    let endpoint = Endpoint::bind(
        "127.0.0.1:0".parse().unwrap(),
        Key::generate().unwrap(),
        IpCidr::new(HOME.into(), 24),
        SocketAddr::new(HOME.into(), 7447),
    )
    .await
    .unwrap();
    endpoint.set_peers(vec![Peer {
        public_key: device.public(),
        address: DEVICE.into(),
    }]);
    let endpoint = Arc::new(endpoint);
    tokio::spawn({
        let endpoint = Arc::clone(&endpoint);
        async move {
            while let Some(accepted) = endpoint.accept().await {
                tokio::spawn(async move {
                    let Ok(mut far) = TcpStream::connect(daemon).await else {
                        return;
                    };
                    let _ = far.set_nodelay(true);
                    let mut near = accepted.stream;
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                });
            }
        }
    });
    endpoint
}

async fn machine_when(client: &Client, ready: impl Fn(&Machine) -> bool) -> Machine {
    let changes = client.changes();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        if let Some(machine) = client.machines().into_iter().find(&ready) {
            return machine;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let _ = tokio::time::timeout(left.min(Duration::from_millis(100)), changes.next()).await;
        let shown = |m: Machine| (m.name, m.addresses, m.address, m.connection);
        assert!(
            tokio::time::Instant::now() < deadline,
            "the client never saw it: {:?} ({:?})",
            client.machines().into_iter().map(shown).collect::<Vec<_>>(),
            client.gateway()
        );
    }
}

async fn gateway_when(client: &Client, ready: impl Fn(&GatewayState) -> bool) -> GatewayState {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let state = client.gateway();
        if ready(&state) {
            return state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the gateway stayed {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn send(client: &Client, machine: &HostId, command: CommandBody) -> CommandResult {
    tokio::time::timeout(TIMEOUT, client.send(machine.clone(), command))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_on_the_device_carries_every_connection_through_the_vpn_imported_once() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let tmp = tempfile::tempdir().unwrap();
    // The device's profile, which the client keeps and the daemon on the device reads.
    let profile = tmp.path().join("profile");
    let hub = Daemon::start(&tmp.path().join("hub"), true, &tmp.path().join("none")).await;
    let local = Daemon::start(&tmp.path().join("local"), false, &profile).await;
    let client = Client::open(profile.to_str().unwrap().to_owned(), "herder-test".into()).unwrap();
    assert_eq!(client.gateway(), GatewayState::Direct);

    let (code, addresses, fingerprint) = local.claim_code().await;
    let (_, on_local) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let hub_addr: SocketAddr = addresses[0].parse().unwrap();
    let (_, on_hub) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (local_id, hub_id) = (on_local.host_id.clone(), on_hub.host_id.clone());
    machine_when(&client, |m| m.host_id == local_id && m.role.is_some()).await;
    machine_when(&client, |m| m.host_id == hub_id && m.role.is_some()).await;

    // Away from home: the hub answers only inside the user's WireGuard, whose config the
    // user imports once, in the app.
    let device = Key::generate().unwrap();
    let endpoint = server(&device, hub_addr).await;
    let config = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {DEVICE}/32\n\n\
         [Peer]\nPublicKey = {}\nAllowedIPs = 10.77.0.0/24\nEndpoint = {}\n",
        device.to_base64(),
        endpoint.public_key().to_base64(),
        endpoint.local_addr()
    );
    client.import_wireguard("Home".into(), config).unwrap();
    let home = SocketAddr::new(HOME.into(), 7447).to_string();
    let through = format!("wg://home/{home}");
    client
        .set_addresses(hub_id.clone(), vec![home.clone()])
        .unwrap();

    // The client reaches the hub through the daemon on its device, which opened the tunnel.
    let reached = machine_when(&client, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through)
    })
    .await;
    assert_eq!(reached.addresses, [home.clone(), through.clone()]);
    assert_eq!(
        client.gateway(),
        GatewayState::Through {
            host_id: local_id.clone()
        }
    );
    assert!(client.wireguard_tunnels().unwrap()[0].up);

    // The daemon links to the hub at the same home address: its own connection to the hub
    // goes through the config imported in the app.
    let pairing = CommandBody::PairHubHost {
        host_name: "this-mac".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&client, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: vec![home.clone()],
        fingerprint: on_hub.fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: false,
    };
    assert_eq!(
        send(&client, &local_id, linking).await,
        CommandResult::Applied
    );
    machine_when(&client, |m| {
        m.host_id == hub_id && m.hosts.iter().any(|host| host.host_id == local_id)
    })
    .await;

    // The daemon stops: the connection it carried ends, and the client connects directly,
    // through the same config, saying why.
    local.stop().await;
    let down = gateway_when(&client, |state| matches!(state, GatewayState::Down { .. })).await;
    let GatewayState::Down { host_id, .. } = down else {
        unreachable!()
    };
    assert_eq!(host_id, local_id);
    machine_when(&client, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through)
    })
    .await;
    client.synced(hub_id.clone()).await.unwrap();

    drop(client);
    hub.stop().await;
}

/// A new Mac: its daemon runs and the user imported their WireGuard config, but the app has
/// signed in to nothing yet, its daemon included. Signing in to the hub, reachable only inside
/// the tunnel, goes through the daemon all the same: an app that opened the tunnel itself,
/// under the same key, would take the server's one peer from the daemon's tunnel, cutting both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_signing_in_to_its_first_machine_goes_through_the_daemon_on_its_device() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().join("profile");
    let hub = Daemon::start(&tmp.path().join("hub"), true, &tmp.path().join("none")).await;
    let local = Daemon::start(&tmp.path().join("local"), false, &profile).await;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while !profile.join("gateway.json").exists() {
        assert!(tokio::time::Instant::now() < deadline, "no gateway.json");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let note: serde_json::Value =
        serde_json::from_slice(&std::fs::read(profile.join("gateway.json")).unwrap()).unwrap();
    let local_id = HostId::new(note["host_id"].as_str().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(profile.join("gateway.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the gateway's key is the user's alone");
    }

    let client = Client::open(profile.to_str().unwrap().to_owned(), "herder-test".into()).unwrap();
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let hub_addr: SocketAddr = addresses[0].parse().unwrap();
    let device = Key::generate().unwrap();
    let endpoint = server(&device, hub_addr).await;
    let config = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {DEVICE}/32\n\n\
         [Peer]\nPublicKey = {}\nAllowedIPs = 10.77.0.0/24\nEndpoint = {}\n",
        device.to_base64(),
        endpoint.public_key().to_base64(),
        endpoint.local_addr()
    );
    client.import_wireguard("Home".into(), config).unwrap();
    let home = SocketAddr::new(HOME.into(), 7447).to_string();

    // Only its home address, inside the tunnel, as a hub away from home is.
    let (_, on_hub) = Join::claim(code)
        .join(&client, vec![home], &fingerprint, "alice")
        .await;
    assert_eq!(
        client.gateway(),
        GatewayState::Through {
            host_id: local_id.clone()
        }
    );
    let hub_id = on_hub.host_id.clone();
    machine_when(&client, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address
                .as_deref()
                .is_some_and(|address| address.starts_with("wg://home/"))
    })
    .await;
    assert!(
        !client.machines().iter().any(|m| m.host_id == local_id),
        "the app signed in to its own daemon"
    );

    drop(client);
    local.stop().await;
    hub.stop().await;
}

/// An app on a device whose daemon is its gateway reaches its hub only through the WireGuard
/// config it imported, as the hub's home address goes unanswered away from home, and a
/// machine behind the hub only through the hub. The stream to that machine goes through the
/// gateway the way the hub's own connection does, `wg://`, and does not wait on the home
/// address first, which would never answer before the stream gives up: the relay opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_behind_a_hub_reached_through_the_gateways_vpn_is_relayed_to() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().join("profile");
    let none = tmp.path().join("none");
    let hub = Daemon::start(&tmp.path().join("hub"), true, &none).await;
    let local = Daemon::start(&tmp.path().join("local"), false, &profile).await;
    let host = Daemon::start(&tmp.path().join("host"), false, &tmp.path().join("none2")).await;
    let client = Client::open(profile.to_str().unwrap().to_owned(), "herder-test".into()).unwrap();

    let mut ids = Vec::new();
    let mut hub_at = None;
    let mut hub_fingerprint = String::new();
    for daemon in [&local, &hub, &host] {
        let (code, addresses, fingerprint) = daemon.claim_code().await;
        if std::ptr::eq(daemon, &hub) {
            hub_at = Some(addresses[0].parse::<SocketAddr>().unwrap());
            hub_fingerprint.clone_from(&fingerprint);
        }
        let (_, machine) = Join::claim(code)
            .join(&client, addresses, &fingerprint, "alice")
            .await;
        let host_id = machine.host_id.clone();
        machine_when(&client, |m| m.host_id == host_id && m.role.is_some()).await;
        ids.push(machine);
    }
    let (local_id, hub_id, host_id) = (
        ids[0].host_id.clone(),
        ids[1].host_id.clone(),
        ids[2].host_id.clone(),
    );

    // The host is linked to the hub at its real address, and the hub relays to it.
    let pairing = CommandBody::PairHubHost {
        host_name: "devbox".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&client, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: ids[1].addresses.clone(),
        fingerprint: hub_fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: false,
    };
    assert_eq!(
        send(&client, &host_id, linking).await,
        CommandResult::Applied
    );
    let relayed = format!("hub://{hub_id}");
    machine_when(&client, |m| {
        m.host_id == host_id && m.addresses.contains(&relayed)
    })
    .await;

    // Away from home: the hub answers only inside the user's WireGuard, imported once, which
    // the daemon on the device opens.
    let device = Key::generate().unwrap();
    let endpoint = server(&device, hub_at.unwrap()).await;
    let config = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {DEVICE}/32\n\n\
         [Peer]\nPublicKey = {}\nAllowedIPs = 10.77.0.0/24\nEndpoint = {}\n",
        device.to_base64(),
        endpoint.public_key().to_base64(),
        endpoint.local_addr()
    );
    client.import_wireguard("Home".into(), config).unwrap();
    let home = SocketAddr::new(HOME.into(), 7447).to_string();
    let tunnelled = format!("wg://home/{home}");
    client
        .set_addresses(hub_id.clone(), vec![home.clone()])
        .unwrap();
    machine_when(&client, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&tunnelled)
    })
    .await;
    assert_eq!(
        client.gateway(),
        GatewayState::Through {
            host_id: local_id.clone()
        }
    );

    // The host is away too: only the hub reaches it, and the relay opens.
    client
        .set_addresses(host_id.clone(), vec![relayed.clone()])
        .unwrap();
    machine_when(&client, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&relayed)
    })
    .await;
    client.synced(host_id.clone()).await.unwrap();

    drop(client);
    host.stop().await;
    local.stop().await;
    hub.stop().await;
}
