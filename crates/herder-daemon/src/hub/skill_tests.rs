//! Skills on the hub (P41.2), end to end: a hub and two hosts, each host a daemon with its own
//! skill library, linked to the hub over real replication connections.

use std::path::{Path, PathBuf};

use herder_protocol::{Bytes, CommandBody, ErrorCode, ErrorInfo, Provider, SkillFile, TurnId};

use super::*;
use crate::skills::{Skills, SkillsSink};

/// Waits up to twenty seconds for `check` to hold.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

fn put(name: &str, description: &str) -> CommandBody {
    CommandBody::PutSkill {
        name: name.into(),
        files: vec![SkillFile {
            path: "SKILL.md".into(),
            data: Bytes(
                format!("---\nname: {name}\ndescription: {description}\n---\n").into_bytes(),
            ),
            executable: false,
        }],
    }
}

/// The skills linked for the CLIs in the data dir `dir`.
fn linked(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("skill-links/enabled"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The hub's library, read from its database: each skill and whether it is enabled.
fn on_hub(db: &Path) -> Vec<(String, bool)> {
    HubStore::open(db)
        .unwrap()
        .skills()
        .unwrap()
        .into_iter()
        .map(|skill| (skill.name, skill.enabled))
        .collect()
}

struct Hub {
    addr: std::net::SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    db: PathBuf,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

async fn hub(root: &Path) -> Hub {
    std::fs::create_dir_all(root.join("db")).unwrap();
    std::fs::create_dir_all(root.join("tls")).unwrap();
    let tls = Tls::load_or_create(&root.join("tls"), "hub").unwrap();
    let fingerprint = tls.fingerprint().to_owned();
    let auth = Arc::new(Auth::open(root).unwrap());
    let db = root.join("db/hub.db");
    let server = Server::new(
        tls,
        Arc::clone(&auth),
        HubStore::open(&db).unwrap(),
        Host {
            id: HostId::new("hub"),
            name: "hub".into(),
        },
        LIVENESS_TIMEOUT,
        Retention::default(),
        None,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(server.run_tunneled(vec![listener], None, stop.clone()));
    Hub {
        addr,
        fingerprint,
        auth,
        db,
        stop,
        task,
    }
}

/// A host daemon's skill library, in `dir`; not linked yet.
struct HostDaemon {
    name: String,
    dir: PathBuf,
    skills: Arc<Skills>,
    sessions: crate::session::SessionManager,
    stop: CancellationToken,
}

async fn host(name: &str, dir: &Path) -> HostDaemon {
    std::fs::create_dir_all(dir).unwrap();
    let stop = CancellationToken::new();
    let fanout = Arc::new(Fanout::default());
    let sessions = crate::session::SessionManager::open(
        crate::session::Setup {
            store: herder_store::Store::open(dir.join("host.db")).unwrap(),
            adapters: crate::session::Adapters::new(),
            accounts: crate::session::Accounts::new(),
            sink: Arc::clone(&fanout) as Arc<dyn crate::session::EventSink>,
            turn_ids: Box::new(|| TurnId::new(ulid::Ulid::generate().to_string())),
            worktrees: crate::worktree::Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        },
        stop.clone(),
    )
    .await
    .unwrap();
    let skills =
        Arc::new(Skills::open(dir, &[Provider::Claude], fanout as Arc<dyn SkillsSink>).unwrap());
    sessions.deliver_skills(Arc::clone(&skills)).unwrap();
    HostDaemon {
        name: name.into(),
        dir: dir.to_owned(),
        skills,
        sessions,
        stop,
    }
}

impl HostDaemon {
    /// Links the host to `hub` and replicates to it, as `Link` does.
    fn link(&self, hub: &Hub) {
        let code = hub
            .auth
            .mint_host(&self.name, auth::PAIRING_TTL)
            .unwrap()
            .code;
        let mut config = crate::config::HubConfig::new(
            hub.addr.to_string(),
            hub.fingerprint.clone(),
            Some(code),
        );
        config.relay = false;
        self.skills.set_linked(true);
        tokio::spawn(
            Replicator {
                hub: config,
                device: Replicator::device_key(&self.dir).unwrap(),
                host: Host {
                    id: HostId::new(self.name.clone()),
                    name: self.name.clone(),
                },
                sessions: self.sessions.clone(),
                changed: Arc::new(tokio::sync::Notify::new()),
                secrets: Arc::new(HostSecrets::default()),
                commands: Arc::default(),
                relayed: Arc::default(),
                route: route::HubRoute::new(self.dir.clone(), None),
            }
            .run(self.stop.child_token()),
        );
    }

    async fn run(&self, command: CommandBody) -> Result<(), ErrorInfo> {
        self.skills.command(command).await.map(|_| ())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skills_on_the_hub_reach_every_host_and_stay_while_it_is_down() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(&tmp.path().join("hub")).await;
    let a = host("laptop", &tmp.path().join("laptop")).await;
    let b = host("studio", &tmp.path().join("studio")).await;

    // Before linking, the laptop has skills of its own, one of them off.
    a.run(put("grilling", "Grill the plan")).await.unwrap();
    a.run(put("notes", "Take notes")).await.unwrap();
    a.run(CommandBody::SetSkillEnabled {
        name: "notes".into(),
        enabled: false,
    })
    .await
    .unwrap();
    a.link(&hub);
    until("the laptop's skills are on the hub", || {
        on_hub(&hub.db) == [("grilling".into(), true), ("notes".into(), false)]
    })
    .await;
    // The studio has its own skill of the same name: the hub's copy wins.
    b.run(put("grilling", "The studio's own")).await.unwrap();
    b.link(&hub);
    // The disabled skill is kept, unlinked. The mirror writes skills one by one, so wait for
    // all of it.
    until("the studio mirrors the hub", || {
        linked(&b.dir) == ["grilling"]
            && b.dir.join("skills/notes").is_dir()
            && std::fs::read_to_string(b.dir.join("skills/grilling/SKILL.md"))
                .is_ok_and(|text| text.contains("Grill the plan"))
    })
    .await;

    // A put through the laptop is on the laptop when answered, then on the hub and the studio.
    a.run(put("deploy", "Ship it")).await.unwrap();
    assert_eq!(linked(&a.dir), ["deploy", "grilling"]);
    assert!(on_hub(&hub.db).contains(&("deploy".into(), true)));
    until("the studio links the laptop's new skill", || {
        linked(&b.dir) == ["deploy", "grilling"]
    })
    .await;

    // Turned off through the studio, it is off everywhere.
    b.run(CommandBody::SetSkillEnabled {
        name: "deploy".into(),
        enabled: false,
    })
    .await
    .unwrap();
    assert_eq!(linked(&b.dir), ["grilling"]);
    assert!(on_hub(&hub.db).contains(&("deploy".into(), false)));
    until("the laptop unlinks the skill turned off", || {
        linked(&a.dir) == ["grilling"]
    })
    .await;

    // The hub refuses what it would refuse its own client, and the host passes it on.
    let refused = a
        .run(CommandBody::DeleteSkill {
            name: "missing".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotFound);

    // With the hub down, a write fails as unavailable and the hosts keep their skills.
    hub.stop.cancel();
    hub.task.await.unwrap();
    let refused = a.run(put("later", "After the hub")).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unavailable, "{}", refused.message);
    assert!(!a.dir.join("skills/later").exists());
    assert_eq!(linked(&a.dir), ["grilling"]);
    assert_eq!(linked(&b.dir), ["grilling"]);
    assert!(
        a.skills.linked(),
        "still the hub's library, as last mirrored"
    );
    a.stop.cancel();
    b.stop.cancel();
}
