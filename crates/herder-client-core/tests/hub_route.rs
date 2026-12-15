//! A machine reached through its hub: the client adds the route once the hub says it
//! relays to the machine, falls back to it when the machine's own address stops answering,
//! works through it as it does directly, and moves back once the address answers again.
//!
//! The hub and the host are `herder_daemon::hub::serve` and `herder_daemon::serve`, the
//! functions `herder daemon` runs, in this process. The client reaches the host through
//! [`Door`], a forwarder that can be shut, as a network the device left.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herder_client_core::{Client, ConnectionState, FleetMachine, Machine};
use herder_daemon::auth::authenticator::Join;
use herder_daemon::auth::control::{self, Request, Response};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, EventBody, HostId, PermissionMode, Provider, SessionId,
    Timestamp,
};
use herder_store::{NewEvent, Store};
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

    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_out_of_reach_is_reached_through_its_hub_until_it_answers_again() {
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

    // The device is signed in to both: to the hub at its address, to the host through a
    // door, the network they share for now.
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (_, on_hub) = Join::claim(code)
        .join(&client, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let door = Door::to(addresses[0].clone()).await;
    let at_door = door.addr.to_string();
    let (_, on_host) = Join::claim(code)
        .join(&client, vec![at_door.clone()], &fingerprint, "alice")
        .await;
    let (hub_id, host_id) = (on_hub.host_id.clone(), on_host.host_id.clone());
    let through = format!("hub://{hub_id}");
    let host_when = |ready: fn(&Machine) -> bool| {
        let host_id = host_id.clone();
        machine_when(&client, move |m| m.host_id == host_id && ready(m))
    };
    host_when(|m| m.role.is_some()).await;
    machine_when(&client, |m| m.host_id == hub_id && m.role.is_some()).await;

    // Until the hub relays to the host, the host has no route through it.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        host_when(|_| true).await.addresses,
        std::slice::from_ref(&at_door)
    );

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
    // Linked, the route is added, last: the host's own address still comes first, and the
    // connection stays on it.
    let routed = host_when(|m| m.addresses.len() == 2).await;
    assert_eq!(routed.addresses, [at_door.clone(), through.clone()]);
    assert_eq!(routed.address, Some(at_door.clone()));
    // It is saved, for the next launch away from the host's network.
    let profile = std::fs::read_to_string(tmp.path().join("client/machines.json")).unwrap();
    assert!(profile.contains(&through), "{profile}");

    // The device leaves the host's network: the host is reached through the hub, and
    // works as before.
    door.shut();
    let relayed = machine_when(&client, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through)
    })
    .await;
    assert!(
        relayed
            .sessions
            .iter()
            .any(|s| s.session_id.as_str() == "s1")
    );
    let linked = send(&client, &host_id, CommandBody::GetHubLink).await;
    assert!(
        matches!(&linked, CommandResult::HubLink { hub: Some(_), .. }),
        "{linked:?}"
    );
    let journal = client.subscribe_session(host_id.clone(), SessionId::new("s1"));
    let journal = journal.unwrap();
    // The first update is what the client had cached, which is nothing.
    let events = loop {
        let update = tokio::time::timeout(TIMEOUT, journal.next()).await.unwrap();
        let events = update.unwrap().events;
        if !events.is_empty() {
            break events;
        }
    };
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(events[0].body, EventBody::SessionCreated { .. }));

    // Back on the host's network, a wake finds its own address answering and moves there.
    door.open();
    client.wake();
    let direct = machine_when(&client, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&at_door)
    })
    .await;
    assert_eq!(direct.addresses, [at_door.clone(), through.clone()]);

    // A device that leaves the hub reaches nothing through it.
    client.forget(hub_id.clone()).unwrap();
    assert_eq!(
        host_when(|m| m.addresses.len() == 1).await.addresses,
        [at_door]
    );

    drop(client);
    host.stop().await;
    hub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_device_signs_in_to_the_hub_first_then_through_it_to_a_machine_it_cannot_reach() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = Daemon::start(&tmp.path().join("hub"), true).await;
    let host = Daemon::start(&tmp.path().join("host"), false).await;
    let open = |name: &str| {
        Client::open(
            tmp.path().join(name).to_str().unwrap().to_owned(),
            "herder-test".into(),
        )
        .unwrap()
    };

    // The person's first device claims both and links the host to the hub.
    let mac = open("mac");
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (hub_passkey, on_hub) = Join::claim(code)
        .join(&mac, addresses, &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let door = Door::to(addresses[0].clone()).await;
    let at_door = door.addr.to_string();
    let (host_passkey, on_host) = Join::claim(code)
        .join(&mac, vec![at_door.clone()], &fingerprint, "alice")
        .await;
    let (hub_id, host_id) = (on_hub.host_id.clone(), on_host.host_id.clone());
    machine_when(&mac, |m| m.host_id == hub_id && m.role.is_some()).await;
    machine_when(&mac, |m| m.host_id == host_id && m.role.is_some()).await;
    let pairing = CommandBody::PairHubHost {
        host_name: "devbox".into(),
    };
    let CommandResult::HostPairing { code, .. } = send(&mac, &hub_id, pairing).await else {
        panic!("no host code");
    };
    let linking = CommandBody::LinkHub {
        addresses: on_hub.addresses.clone(),
        fingerprint: on_hub.fingerprint.clone(),
        pairing_code: code,
        backup: true,
        secrets: true,
    };
    assert_eq!(send(&mac, &host_id, linking).await, CommandResult::Applied);
    let through = format!("hub://{hub_id}");
    machine_when(&mac, |m| {
        m.host_id == host_id && m.addresses.contains(&through)
    })
    .await;

    // A fresh device, away from the host's network: the host answers only through the hub.
    door.shut();
    let phone = open("phone");
    let hub_machine = FleetMachine {
        hosts: on_hub.addresses.clone(),
        fingerprint: on_hub.fingerprint.clone(),
        name: Some("home".into()),
        host_id: None,
        pass: None,
    };
    let host_machine = FleetMachine {
        hosts: vec![at_door.clone(), through.clone()],
        fingerprint: on_host.fingerprint.clone(),
        name: Some("devbox".into()),
        host_id: Some(host_id.clone()),
        pass: None,
    };

    // Before it is signed in to the hub, the host cannot be reached, and says why.
    let early = phone
        .sign_in_shared(host_machine.clone(), Vec::new())
        .await
        .err()
        .unwrap();
    assert!(
        early.to_string().contains("sign in to your hub first"),
        "{early}"
    );

    // The hub first, then the host through it.
    for (machine, passkey) in [(hub_machine, &hub_passkey), (host_machine, &host_passkey)] {
        let pending = tokio::time::timeout(TIMEOUT, phone.sign_in_shared(machine, Vec::new()))
            .await
            .unwrap()
            .unwrap();
        let assertion = passkey.assert(&pending.challenge());
        pending
            .finish(herder_protocol::SignIn::Passkey { assertion })
            .await
            .unwrap();
    }
    let hub_view = machine_when(&phone, |m| {
        m.host_id == hub_id && m.connection == ConnectionState::Connected
    })
    .await;
    assert!(hub_view.role.is_some());
    let host_view = machine_when(&phone, |m| {
        m.host_id == host_id
            && m.connection == ConnectionState::Connected
            && m.address.as_ref() == Some(&through)
    })
    .await;
    assert!(host_view.role.is_some());

    drop((mac, phone));
    host.stop().await;
    hub.stop().await;
}

/// With a hub, a new device signs in to the hub alone, then to every machine behind it, which
/// it reaches only through the hub, with one more assertion: one Face ID over a batch of their
/// challenges, each bound to its own connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_the_hub_one_assertion_signs_a_new_device_in_to_every_machine_behind_it() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let tmp = tempfile::tempdir().unwrap();
    let hub = Daemon::start(&tmp.path().join("hub"), true).await;
    let first = Daemon::start(&tmp.path().join("first"), false).await;
    let second = Daemon::start(&tmp.path().join("second"), false).await;
    let open = |name: &str| {
        Client::open(
            tmp.path().join(name).to_str().unwrap().to_owned(),
            "herder-test".into(),
        )
        .unwrap()
    };

    // The person's first device claims all three, as one person with one passkey: the hosts
    // are linked to the hub as they are claimed.
    let mac = open("mac");
    let (code, addresses, fingerprint) = hub.claim_code().await;
    let (passkey, on_hub) = Join::claim(code)
        .join(&mac, addresses, &fingerprint, "alice")
        .await;
    let on_hub = machine_when(&mac, |m| {
        m.host_id == on_hub.host_id && m.person_id.is_some()
    })
    .await;
    let mut behind = Vec::new();
    let mut doors = Vec::new();
    for (daemon, name) in [(&first, "first"), (&second, "second")] {
        let (code, addresses, fingerprint) = daemon.claim_code().await;
        let door = Door::to(addresses[0].clone()).await;
        // Claimed as the person the hub knows, with the same passkey, as an app claims a
        // machine once it has one.
        let pending = mac
            .sign_in(vec![door.addr.to_string()], fingerprint.clone(), Vec::new())
            .await
            .unwrap();
        let existing = herder_protocol::PersonPasskey::Existing {
            person_id: on_hub.person_id.clone().unwrap(),
            key: passkey.key(),
            assertion: passkey.assert(&pending.challenge()),
        };
        let claim = herder_protocol::SignIn::ClaimOwnership {
            devices: Vec::new(),
            code,
            person: herder_protocol::NewPerson {
                name: "alice".into(),
                passkey: existing,
            },
        };
        let on_host = pending.finish(claim).await.unwrap();
        machine_when(&mac, |m| m.host_id == on_host.host_id && m.role.is_some()).await;
        // Claimed by a device on the hub, it is linked to the hub, which relays to it.
        let through = format!("hub://{}", on_hub.host_id);
        machine_when(&mac, |m| {
            m.host_id == on_host.host_id && m.addresses.contains(&through)
        })
        .await;
        let machine = FleetMachine {
            hosts: vec![door.addr.to_string(), format!("hub://{}", on_hub.host_id)],
            fingerprint: on_host.fingerprint.clone(),
            name: Some(name.into()),
            host_id: Some(on_host.host_id.clone()),
            pass: None,
        };
        behind.push(machine);
        doors.push(door);
    }

    // A fresh device, away: the hosts answer only through the hub.
    for door in &doors {
        door.shut();
    }
    let phone = open("phone");
    let hub_machine = FleetMachine {
        hosts: on_hub.addresses.clone(),
        fingerprint: on_hub.fingerprint.clone(),
        name: Some("home".into()),
        host_id: None,
        pass: None,
    };
    let pending = phone.sign_in_shared(hub_machine, Vec::new()).await.unwrap();
    let assertion = passkey.assert(&pending.challenge());
    pending
        .finish(herder_protocol::SignIn::Passkey { assertion })
        .await
        .unwrap();

    // On the hub, each machine behind it asks its challenge through the hub; one assertion
    // signs them all.
    let mut pendings = Vec::new();
    for machine in &behind {
        let pending =
            tokio::time::timeout(TIMEOUT, phone.sign_in_shared(machine.clone(), Vec::new()))
                .await
                .unwrap()
                .unwrap();
        pendings.push(pending);
    }
    let mut batch = Vec::new();
    for pending in &pendings {
        batch.extend(
            URL_SAFE_NO_PAD
                .decode(pending.challenge().challenge)
                .unwrap(),
        );
    }
    let mut challenge = pendings[0].challenge();
    challenge.challenge = URL_SAFE_NO_PAD.encode(batch);
    let assertion = passkey.assert(&challenge);
    for pending in pendings {
        pending
            .finish(herder_protocol::SignIn::Passkey {
                assertion: assertion.clone(),
            })
            .await
            .unwrap();
    }
    for machine in &behind {
        let host_id = machine.host_id.clone().unwrap();
        let through = format!("hub://{}", on_hub.host_id);
        let view = machine_when(&phone, |m| {
            m.host_id == host_id
                && m.connection == ConnectionState::Connected
                && m.address.as_ref() == Some(&through)
        })
        .await;
        assert!(view.role.is_some());
    }

    drop((mac, phone));
    second.stop().await;
    first.stop().await;
    hub.stop().await;
}

/// Away from home, a device reaches its hub only through a WireGuard config it imported, as
/// the hub's home address goes unanswered: a machine behind the hub is reached through it all
/// the same. The relay stream goes the way the hub's own connection does, and does not wait on
/// the home address first, which would never answer in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_is_reached_through_a_hub_the_device_reaches_only_through_its_own_vpn() {
    use herder_wireguard::{Endpoint, IpCidr, Key, Peer};
    use std::net::Ipv4Addr;

    /// The hub's address at home, which only the tunnel reaches.
    const HOME: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
    /// The device's address inside the tunnel.
    const DEVICE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 2);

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

    // Signed in to both, and the host linked to the hub, which relays to it.
    let (code, hub_addresses, fingerprint) = hub.claim_code().await;
    let (_, on_hub) = Join::claim(code)
        .join(&client, hub_addresses.clone(), &fingerprint, "alice")
        .await;
    let (code, addresses, fingerprint) = host.claim_code().await;
    let (_, on_host) = Join::claim(code)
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
    let through = format!("hub://{hub_id}");
    machine_when(&client, |m| {
        m.host_id == host_id && m.addresses.contains(&through)
    })
    .await;

    // The device is away: the hub's home address goes unanswered, and the user's own
    // WireGuard server, whose config they imported, routes to it.
    let device = Key::generate().unwrap();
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
    let hub_at: SocketAddr = hub_addresses[0].parse().unwrap();
    let endpoint = Arc::new(endpoint);
    tokio::spawn({
        let endpoint = Arc::clone(&endpoint);
        async move {
            while let Some(accepted) = endpoint.accept().await {
                tokio::spawn(async move {
                    let Ok(mut far) = TcpStream::connect(hub_at).await else {
                        return;
                    };
                    let mut near = accepted.stream;
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                });
            }
        }
    });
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

    // The host is away too: only the hub reaches it.
    client
        .set_addresses(host_id.clone(), vec![through.clone()])
        .unwrap();
    let relayed = tokio::time::timeout(
        TIMEOUT,
        machine_when(&client, |m| {
            m.host_id == host_id
                && m.connection == ConnectionState::Connected
                && m.address.as_ref() == Some(&through)
        }),
    )
    .await
    .expect("the machine was never reached through the hub");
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
