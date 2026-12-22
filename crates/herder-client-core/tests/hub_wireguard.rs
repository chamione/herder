//! herder's WireGuard on the hub: its owner turns it on, a device enrolls on its own and
//! then reaches the hub through it alone, and every machine through the hub; a key the
//! hub does not have gets no answer, and revoking the device takes its key away. A device
//! added with a fleet link signs in through the hub's sign-in pass from anywhere.
//!
//! The hub and the host are `herder_daemon::hub::serve` and `herder_daemon::serve`, in this
//! process. The client reaches the host through [`Door`], a forwarder that can be shut, as a
//! network the device left.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herder_client_core::{
    Client, ConnectionState, FleetLink, FleetMachine, Machine, RouteKind, WireGuardKind, route_kind,
};
use herder_daemon::auth::authenticator::{Authenticator, Join};
use herder_daemon::auth::control::{self, Request, Response};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, DeviceId, EventBody, HostId, PermissionMode, Provider,
    RemoteAccessSettings, SessionId, SignIn, Timestamp, WireGuardSettings,
};
use herder_store::{NewEvent, Store};
use herder_wireguard::{Key, Tunnel, TunnelConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A daemon's data dir and the task serving it.
struct Daemon {
    data_dir: PathBuf,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Daemon {
    /// Starts a daemon on `dir`; a hub if `hub`.
    async fn start(dir: &Path, hub: bool) -> Self {
        let data_dir = dir.join("data");
        let config = dir.join("daemon.toml");
        let mode = if hub { "mode = \"hub\"\n" } else { "" };
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            &config,
            format!(
                "listen = \"127.0.0.1:0\"\ndata_dir = {:?}\n{mode}\n[projects]\ndir = {:?}\n",
                data_dir.to_str().unwrap(),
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

    /// The code that claims the daemon, the addresses it listens on and its fingerprint.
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

/// Forwards connections to a daemon while open; shut, it ends the ones it carries and takes
/// no more, as the network of a machine the device left.
struct Door {
    addr: SocketAddr,
    open: Arc<AtomicBool>,
    carried: Arc<Mutex<CancellationToken>>,
}

impl Door {
    async fn to(daemon: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let open = Arc::new(AtomicBool::new(true));
        let carried = Arc::new(Mutex::new(CancellationToken::new()));
        tokio::spawn({
            let (open, carried) = (Arc::clone(&open), Arc::clone(&carried));
            async move {
                loop {
                    let Ok((mut near, _)) = listener.accept().await else {
                        return;
                    };
                    if !open.load(Ordering::SeqCst) {
                        continue;
                    }
                    let cut = carried.lock().unwrap().clone();
                    let daemon = daemon.clone();
                    tokio::spawn(async move {
                        let Ok(mut far) = TcpStream::connect(daemon).await else {
                            return;
                        };
                        let _ = (near.set_nodelay(true), far.set_nodelay(true));
                        tokio::select! {
                            () = cut.cancelled() => {}
                            _ = tokio::io::copy_bidirectional(&mut near, &mut far) => {}
                        }
                    });
                }
            }
        });
        Self {
            addr,
            open,
            carried,
        }
    }

    fn shut(&self) {
        self.open.store(false, Ordering::SeqCst);
        let carried = std::mem::take(&mut *self.carried.lock().unwrap());
        carried.cancel();
    }
}

/// Puts one session in a host's journal before its daemon starts.
fn seed(data_dir: &Path, session: &str) {
    std::fs::create_dir_all(data_dir.join("db")).unwrap();
    let mut store = Store::open(data_dir.join("db/herder.db")).unwrap();
    store
        .append(NewEvent {
            session_id: SessionId::new(session),
            at: Timestamp::now(),
            by: None,
            body: EventBody::SessionCreated {
                repo: "/home/dev/app".into(),
                worktree: "/home/dev/worktrees/s1".into(),
                branch: Some("herder/s1".into()),
                provider: Provider::Claude,
                account_id: AccountId::new("main"),
                model: "m0".into(),
                permission_mode: PermissionMode::Ask,
                parent: None,
                parent_host: None,
                task: None,
                failover_pin: None,
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            },
        })
        .unwrap();
}

async fn machine_when(client: &Client, ready: impl Fn(&Machine) -> bool) -> Machine {
    let changes = client.changes();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        if let Some(machine) = client.machines().into_iter().find(&ready) {
            return machine;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        // The profile is followed on a timer, which changes nothing a client is told of.
        let _ = tokio::time::timeout(left.min(Duration::from_millis(100)), changes.next()).await;
        let shown = |m: Machine| (m.name, m.addresses, m.address, m.connection);
        assert!(
            tokio::time::Instant::now() < deadline,
            "the client never saw it: {:?}",
            client.machines().into_iter().map(shown).collect::<Vec<_>>()
        );
    }
}

async fn send(client: &Client, machine: &HostId, command: CommandBody) -> CommandResult {
    tokio::time::timeout(TIMEOUT, client.send(machine.clone(), command))
        .await
        .unwrap()
        .unwrap()
}

/// A UDP port free now, for the hub's WireGuard.
async fn free_udp_port() -> u16 {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.local_addr().unwrap().port()
}

/// A tunnel to the hub's endpoint `endpoint`, whose public key is `hub_key`, under `key`
/// at `address` inside.
async fn tunnel(endpoint: &str, hub_key: &str, key: Key, address: &str) -> Tunnel {
    Tunnel::open(TunnelConfig {
        private_key: key,
        peer_public_key: hub_key.parse().unwrap(),
        preshared_key: None,
        endpoint: endpoint.to_owned(),
        addresses: vec![(address.parse().unwrap(), 32)],
        persistent_keepalive: herder_wireguard::KEEPALIVE,
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reaches_every_machine_through_the_hubs_wireguard() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Daemon::start(&tmp.path().join("hub"), true).await;
    let host_dir = tmp.path().join("host");
    seed(&host_dir.join("data"), "s1");
    let host = Daemon::start(&host_dir, false).await;
    let client = Client::open(
        tmp.path().join("client").to_str().unwrap().to_owned(),
        "herder-test".into(),
    )
    .unwrap();
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (_, on_hub) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let door = Door::to(addresses[0].clone()).await;
    let (_, on_host) = Join::claim(code)
        .join(&client, vec![door.addr.to_string()], &fingerprint, "alice")
        .await;
    let (hub_id, host_id) = (on_hub.host_id.clone(), on_host.host_id.clone());
    machine_when(&client, |m| m.host_id == hub_id && m.role.is_some()).await;
    machine_when(&client, |m| m.host_id == host_id && m.role.is_some()).await;
    let pairing = CommandBody::PairHubHost {
        host_name: "devbox".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&client, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: on_hub.addresses.clone(),
        fingerprint: on_hub.fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: true,
    };
    assert_eq!(
        send(&client, &host_id, linking).await,
        CommandResult::Applied
    );
    let through_hub = format!("hub://{hub_id}");
    machine_when(&client, |m| {
        m.host_id == host_id && m.addresses.contains(&through_hub)
    })
    .await;

    // Off, the hub offers no WireGuard.
    let CommandResult::RemoteAccess { remote_access } =
        send(&client, &hub_id, CommandBody::GetRemoteAccess).await
    else {
        panic!("no remote access");
    };
    assert_eq!(remote_access.wireguard, None);

    // The owner turns it on, and with nothing more the device enrolls: the hub has a route
    // through its WireGuard.
    let port = free_udp_port().await;
    let endpoint = format!("127.0.0.1:{port}");
    let wireguard = |on: bool| CommandBody::SetRemoteAccess {
        settings: Box::new(RemoteAccessSettings {
            wireguard: on.then(|| WireGuardSettings {
                port,
                endpoint: endpoint.clone(),
            }),
            cloudflare: None,
        }),
    };
    let through_wireguard = |m: &Machine| m.addresses.iter().any(|a| a.starts_with("wg://hub/"));
    send(&client, &hub_id, wireguard(true)).await;
    machine_when(&client, |m| m.host_id == hub_id && through_wireguard(m)).await;

    // Turned off, the device forgets its enrollment; on again, it enrolls again.
    send(&client, &hub_id, wireguard(false)).await;
    machine_when(&client, |m| m.host_id == hub_id && !through_wireguard(m)).await;
    assert!(client.wireguard_tunnels().unwrap().is_empty());
    send(&client, &hub_id, wireguard(true)).await;
    let on = machine_when(&client, |m| m.host_id == hub_id && through_wireguard(m)).await;
    let wireguard_route = on
        .addresses
        .iter()
        .find(|a| a.starts_with("wg://hub/"))
        .unwrap()
        .clone();
    assert!(
        wireguard_route.starts_with("wg://hub/10.247.0.1:"),
        "{wireguard_route}"
    );
    assert_eq!(route_kind(wireguard_route.clone()), RouteKind::HubWireGuard);
    let CommandResult::RemoteAccess { remote_access } =
        send(&client, &hub_id, CommandBody::GetRemoteAccess).await
    else {
        panic!("no remote access");
    };
    assert!(remote_access.wireguard.unwrap().enrolled);
    let tunnels = client.wireguard_tunnels().unwrap();
    assert_eq!(
        tunnels[0].kind,
        WireGuardKind::Hub {
            host_id: hub_id.clone()
        }
    );

    // Away from everything else: the hub only through its WireGuard, the host only through
    // the hub.
    client
        .set_addresses(hub_id.clone(), vec![wireguard_route.clone()])
        .unwrap();
    door.shut();
    machine_when(&client, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&wireguard_route)
    })
    .await;
    let relayed = machine_when(&client, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through_hub)
    })
    .await;
    assert!(
        relayed
            .sessions
            .iter()
            .any(|s| s.session_id.as_str() == "s1")
    );
    assert!(client.wireguard_tunnels().unwrap()[0].up);

    // A key the hub does not have gets no answer.
    let hub_key = tunnels_hub_key(&tmp.path().join("client"));
    let stranger = tunnel(&endpoint, &hub_key, Key::generate().unwrap(), "10.247.0.99").await;
    let refused = stranger
        .connect(wireguard_route["wg://hub/".len()..].parse().unwrap())
        .await;
    assert!(refused.is_err());

    // Revoked, the device's key is gone with it: the same key gets no answer.
    let saved_key = enrolled_key(&tmp.path().join("client"));
    let device = enrolled_device(&hub.data_dir);
    let data_dir = hub.data_dir.clone();
    let revoked = tokio::task::spawn_blocking(move || {
        control::request(&data_dir, &Request::Revoke { device_id: device })
    });
    assert!(matches!(revoked.await.unwrap().unwrap(), Response::Revoked));
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (address, private_key) = saved_key;
    let revoked_tunnel = tunnel(&endpoint, &hub_key, private_key, &address).await;
    assert!(
        revoked_tunnel
            .connect(wireguard_route["wg://hub/".len()..].parse().unwrap())
            .await
            .is_err()
    );

    drop(client);
    host.stop().await;
    hub.stop().await;
}

/// A host away from its hub's network, whose hub runs herder's WireGuard: it enrolled a key
/// of its own while it reached the hub's address, and once that address fails it reaches the
/// hub through the tunnel, so the hub still relays clients to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_reaches_its_hub_through_the_hubs_wireguard_when_its_address_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Daemon::start(&tmp.path().join("hub"), true).await;
    let host_dir = tmp.path().join("host");
    seed(&host_dir.join("data"), "s1");
    let host = Daemon::start(&host_dir, false).await;
    let client = Client::open(
        tmp.path().join("client").to_str().unwrap().to_owned(),
        "herder-test".into(),
    )
    .unwrap();
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (_, on_hub) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let to_host = Door::to(addresses[0].clone()).await;
    let (_, on_host) = Join::claim(code)
        .join(
            &client,
            vec![to_host.addr.to_string()],
            &fingerprint,
            "alice",
        )
        .await;
    let (hub_id, host_id) = (on_hub.host_id.clone(), on_host.host_id.clone());
    machine_when(&client, |m| m.host_id == hub_id && m.role.is_some()).await;
    machine_when(&client, |m| m.host_id == host_id && m.role.is_some()).await;

    // The owner turns the hub's WireGuard on, then links the host, which reaches the hub's
    // address through a door it will leave.
    let port = free_udp_port().await;
    let set = CommandBody::SetRemoteAccess {
        settings: Box::new(RemoteAccessSettings {
            wireguard: Some(WireGuardSettings {
                port,
                endpoint: format!("127.0.0.1:{port}"),
            }),
            cloudflare: None,
        }),
    };
    assert!(matches!(
        send(&client, &hub_id, set).await,
        CommandResult::RemoteAccess { .. }
    ));
    let to_hub = Door::to(on_hub.addresses[0].clone()).await;
    let pairing = CommandBody::PairHubHost {
        host_name: "devbox".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&client, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: vec![to_hub.addr.to_string()],
        fingerprint: on_hub.fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: true,
    };
    assert_eq!(
        send(&client, &host_id, linking).await,
        CommandResult::Applied
    );
    let through_hub = format!("hub://{hub_id}");
    machine_when(&client, |m| {
        m.host_id == host_id && m.addresses.contains(&through_hub)
    })
    .await;
    let saved = host.data_dir.join("hub-wireguard.json");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while !std::fs::read_to_string(&saved).is_ok_and(|text| text.contains("\"enrolled\"")) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the host never enrolled"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The host leaves the hub's network, and the client reaches the host only through the
    // hub: that works only while the host reaches the hub, now through its WireGuard.
    to_hub.shut();
    to_host.shut();
    let relayed = machine_when(&client, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through_hub)
    })
    .await;
    assert!(
        relayed
            .sessions
            .iter()
            .any(|s| s.session_id.as_str() == "s1")
    );

    drop(client);
    host.stop().await;
    hub.stop().await;
}

/// "Add a device" for a device away from home, without a VPN: the link starts with the hub and
/// carries its sign-in pass, so the new device, which reaches no machine's own address, signs
/// in to the hub through the pass's WireGuard peer, enrolls a key of its own there, and signs
/// in to the host through the hub. The pass's key is never saved.
/// A hub with herder's WireGuard on and a host behind it, both owned by `client`'s person,
/// and the link `client` shares of them: the hub first with its pass, the host also through
/// the hub. Each machine has, besides its real loopback address that links leave out, only a
/// home network address that no device reaches.
struct Shared {
    tmp: tempfile::TempDir,
    hub: Daemon,
    host: Daemon,
    client: Client,
    hub_passkey: Authenticator,
    host_passkey: Authenticator,
    hub_id: HostId,
    host_id: HostId,
    through_hub: String,
    link: FleetLink,
}

async fn shared() -> Shared {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Daemon::start(&tmp.path().join("hub"), true).await;
    let host_dir = tmp.path().join("host");
    seed(&host_dir.join("data"), "s1");
    let host = Daemon::start(&host_dir, false).await;
    let client = Client::open(
        tmp.path().join("client").to_str().unwrap().to_owned(),
        "herder-test".into(),
    )
    .unwrap();
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (hub_passkey, on_hub) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let (host_passkey, on_host) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (hub_id, host_id) = (on_hub.host_id.clone(), on_host.host_id.clone());
    machine_when(&client, |m| m.host_id == hub_id && m.role.is_some()).await;
    machine_when(&client, |m| m.host_id == host_id && m.role.is_some()).await;
    let pairing = CommandBody::PairHubHost {
        host_name: "devbox".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&client, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: on_hub.addresses.clone(),
        fingerprint: on_hub.fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: true,
    };
    assert_eq!(
        send(&client, &host_id, linking).await,
        CommandResult::Applied
    );
    let through_hub = format!("hub://{hub_id}");
    machine_when(&client, |m| {
        m.host_id == host_id && m.addresses.contains(&through_hub)
    })
    .await;

    // Without herder's WireGuard on, the hub gives no pass, and the link goes without one.
    let link = client.share().await.unwrap();
    assert!(link.machines.iter().all(|m| m.pass.is_none()), "{link:?}");

    let port = free_udp_port().await;
    let set = CommandBody::SetRemoteAccess {
        settings: Box::new(RemoteAccessSettings {
            wireguard: Some(WireGuardSettings {
                port,
                endpoint: format!("127.0.0.1:{port}"),
            }),
            cloudflare: None,
        }),
    };
    assert!(matches!(
        send(&client, &hub_id, set).await,
        CommandResult::RemoteAccess { .. }
    ));

    // Each machine as on a home network the new device is away from: a link leaves out the
    // loopback addresses they really have, and no device reaches these.
    let (hub_home, host_home) = ("192.0.2.1:7447".to_owned(), "192.0.2.2:7447".to_owned());
    let mut hub_addresses = on_hub.addresses.clone();
    hub_addresses.push(hub_home.clone());
    client.set_addresses(hub_id.clone(), hub_addresses).unwrap();
    let mut host_addresses = client
        .machines()
        .into_iter()
        .find(|m| m.host_id == host_id)
        .unwrap()
        .addresses;
    host_addresses.insert(1, host_home.clone());
    client
        .set_addresses(host_id.clone(), host_addresses)
        .unwrap();

    // The link: the hub first, with its pass; the host also by its route through the hub.
    let text = client.share().await.unwrap().to_string();
    assert!(text.len() < 1000, "{} bytes: {text}", text.len());
    let link: FleetLink = text.parse().unwrap();
    let (on_link_hub, on_link_host) = (&link.machines[0], &link.machines[1]);
    assert_eq!(on_link_hub.fingerprint, on_hub.fingerprint);
    assert_eq!(on_link_hub.hosts, [hub_home]);
    let pass = on_link_hub.pass.clone().expect("the hub's pass");
    assert!(pass.wireguard.is_some(), "a WireGuard peer");
    assert_eq!(pass.relay, None);
    assert_eq!(on_link_hub.host_id.as_ref(), Some(&hub_id));
    assert_eq!(on_link_host.hosts, [host_home, through_hub.clone()]);
    assert_eq!(on_link_host.host_id.as_ref(), Some(&host_id));

    Shared {
        tmp,
        hub,
        host,
        client,
        hub_passkey,
        host_passkey,
        hub_id,
        host_id,
        through_hub,
        link,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_device_signs_in_to_every_machine_through_the_hubs_sign_in_pass() {
    let Shared {
        tmp,
        hub,
        host,
        client,
        hub_passkey,
        host_passkey,
        hub_id,
        host_id,
        through_hub,
        link,
    } = shared().await;
    let (on_link_hub, on_link_host) = (&link.machines[0], &link.machines[1]);
    let peer = on_link_hub
        .pass
        .clone()
        .and_then(|pass| pass.wireguard)
        .unwrap();

    // A new device signs in to the hub through the pass alone.
    let other_dir = tmp.path().join("other");
    let other = Client::open(other_dir.to_str().unwrap().to_owned(), "herder-test".into()).unwrap();
    let pending = other
        .sign_in_shared(on_link_hub.clone(), link.person.passkeys.clone())
        .await
        .unwrap();
    let assertion = hub_passkey.assert(&pending.challenge());
    let signed_in = pending.finish(SignIn::Passkey { assertion }).await.unwrap();
    assert_eq!(signed_in.host_id, hub_id);

    // It enrolled a key of its own, at an address of its own, and kept nothing of the pass.
    let wireguard_route = format!("wg://hub/{}", peer.enrollment.hub_address);
    let profile = std::fs::read_to_string(other_dir.join("machines.json")).unwrap();
    assert!(
        !profile.contains(&peer.private_key),
        "the pass's key is saved"
    );
    let (address, _) = enrolled_key(&other_dir);
    assert_ne!(address, peer.enrollment.address);
    let on_other = machine_when(&other, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&wireguard_route)
    })
    .await;
    assert!(on_other.addresses.contains(&wireguard_route));

    // Then to the host, through the hub.
    let pending = other
        .sign_in_shared(on_link_host.clone(), link.person.passkeys.clone())
        .await
        .unwrap();
    let assertion = host_passkey.assert(&pending.challenge());
    pending.finish(SignIn::Passkey { assertion }).await.unwrap();
    machine_when(&other, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through_hub)
            && m.sessions.iter().any(|s| s.session_id.as_str() == "s1")
    })
    .await;

    drop((client, other));
    host.stop().await;
    hub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_no_passkey_joins_through_the_hubs_sign_in_pass_with_an_approved_code() {
    let Shared {
        tmp,
        hub,
        host,
        client,
        hub_passkey,
        host_passkey,
        hub_id,
        host_id,
        through_hub,
        link,
    } = shared().await;
    let (on_link_hub, on_link_host) = (&link.machines[0], &link.machines[1]);
    let peer = on_link_hub
        .pass
        .clone()
        .and_then(|pass| pass.wireguard)
        .unwrap();

    // A terminal or the Linux app, with no passkey, takes the link: it reaches the hub through
    // the pass alone, and the sharing device approves the code it shows.
    let other_dir = tmp.path().join("other");
    let other = Client::open(other_dir.to_str().unwrap().to_owned(), "herder-test".into()).unwrap();
    let on_hub = log_in(&other, on_link_hub, &client, &hub_id, &hub_passkey).await;
    assert_eq!(on_hub.host_id, hub_id);

    // It enrolled a key of its own, at an address of its own, and kept nothing of the pass.
    let wireguard_route = format!("wg://hub/{}", peer.enrollment.hub_address);
    let profile = std::fs::read_to_string(other_dir.join("machines.json")).unwrap();
    assert!(
        !profile.contains(&peer.private_key),
        "the pass's key is saved"
    );
    let (address, _) = enrolled_key(&other_dir);
    assert_ne!(address, peer.enrollment.address);
    machine_when(&other, |m| {
        m.host_id == hub_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&wireguard_route)
    })
    .await;

    // Then the host behind the hub, through the hub, with a code of its own.
    log_in(&other, on_link_host, &client, &host_id, &host_passkey).await;
    machine_when(&other, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through_hub)
            && m.sessions.iter().any(|s| s.session_id.as_str() == "s1")
    })
    .await;

    drop((client, other));
    host.stop().await;
    hub.stop().await;
}

/// Signs `device` in to `machine` of a link without a passkey, approved from `approver`, whose
/// person has `passkey`, on `host_id`: the code `device` shows is the one the machine waits
/// for.
async fn log_in(
    device: &Client,
    machine: &FleetMachine,
    approver: &Client,
    host_id: &HostId,
    passkey: &Authenticator,
) -> Machine {
    let (shown, code) = tokio::sync::oneshot::channel();
    let login = {
        let (device, machine) = (device.clone(), machine.clone());
        tokio::spawn(async move {
            device
                .log_in(machine, move |code, _| {
                    let _ = shown.send(code.to_owned());
                })
                .await
        })
    };
    let code = tokio::time::timeout(TIMEOUT, code).await.unwrap().unwrap();
    let CommandResult::PasskeyChallenge { challenge, .. } =
        send(approver, host_id, CommandBody::PasskeyChallenge).await
    else {
        panic!("expected a passkey challenge");
    };
    let approve = CommandBody::ApproveLogin {
        code,
        assertion: Box::new(passkey.assert(&challenge)),
    };
    assert!(matches!(
        send(approver, host_id, approve).await,
        CommandResult::LoginApproved { .. }
    ));
    tokio::time::timeout(TIMEOUT, login)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

/// The hub's WireGuard public key, as this device saved its enrollment.
fn tunnels_hub_key(config_dir: &Path) -> String {
    let profile: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config_dir.join("machines.json")).unwrap()).unwrap();
    profile["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| m["wireguard"]["hub_public_key"].as_str())
        .unwrap()
        .to_owned()
}

/// This device's address and private key inside the hub's tunnel, as saved.
fn enrolled_key(config_dir: &Path) -> (String, Key) {
    let profile: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config_dir.join("machines.json")).unwrap()).unwrap();
    let enrollment = profile["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["wireguard"].is_object())
        .unwrap()["wireguard"]
        .clone();
    (
        enrollment["address"].as_str().unwrap().to_owned(),
        enrollment["private_key"].as_str().unwrap().parse().unwrap(),
    )
}

/// The device that enrolled a WireGuard key with the hub, as its auth file has it.
fn enrolled_device(data_dir: &Path) -> DeviceId {
    let auth: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data_dir.join("auth.json")).unwrap()).unwrap();
    let id = auth["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["wireguard"].is_object())
        .unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();
    DeviceId::new(id)
}
