//! The fleet as the web app lists it: every machine this browser is signed in to, and every
//! host a hub of theirs lists, each with its sessions, read-only.

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{HostId, ProjectId, SessionHead, SessionStatus};

/// A machine of the fleet, as a row and a section of the fleet page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The machine's host id.
    pub host_id: HostId,
    /// Its name.
    pub name: String,
    /// What it is: a machine, a hub, or a machine this browser sees through a hub.
    pub kind: Kind,
    /// Whether it is reached.
    pub reach: Reach,
    /// Its sessions, live work first.
    pub sessions: Vec<SessionRow>,
}

/// What a [`Place`] is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A machine this browser is signed in to.
    Machine,
    /// A hub this browser is signed in to.
    Hub,
    /// A machine a hub lists, named.
    BehindHub(String),
}

/// Whether a [`Place`] is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Connected, or seen online by its hub.
    Online,
    /// Connecting.
    Connecting,
    /// Not reached, with why when this browser knows.
    Offline(Option<String>),
}

/// A session, as a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    /// The session's id.
    pub id: String,
    /// The machine this browser is signed in to that lists it, which opens it: its own
    /// machine, or the hub it is seen through.
    pub via: HostId,
    /// Its title, its task's label, or "Untitled session".
    pub title: String,
    /// Where it stands.
    pub status: SessionStatus,
}

impl Place {
    /// The count of sessions waiting for the person, as the sidebar's amber badge shows.
    pub fn waiting(&self) -> usize {
        self.sessions
            .iter()
            .filter(|row| {
                matches!(
                    row.status,
                    SessionStatus::NeedsYou | SessionStatus::NeedsLogin
                )
            })
            .count()
    }

    /// The count of running sessions, as the sidebar's blue badge shows.
    pub fn running(&self) -> usize {
        self.sessions
            .iter()
            .filter(|row| row.status == SessionStatus::Running)
            .count()
    }
}

/// Every place of `machines`: each machine signed in to, in their order, each hub followed by
/// the hosts it lists that this browser is not signed in to.
pub fn places(machines: &[Machine]) -> Vec<Place> {
    let signed_in: Vec<&HostId> = machines.iter().map(|machine| &machine.host_id).collect();
    let mut places = Vec::new();
    for machine in machines {
        let hub = !machine.hosts.is_empty();
        let own = |head: &&SessionHead| {
            head.host_id
                .as_ref()
                .is_none_or(|host| host == &machine.host_id)
        };
        places.push(Place {
            host_id: machine.host_id.clone(),
            name: machine.name.clone(),
            kind: if hub { Kind::Hub } else { Kind::Machine },
            reach: match &machine.connection {
                ConnectionState::Connected => Reach::Online,
                ConnectionState::Connecting => Reach::Connecting,
                ConnectionState::Disconnected { error } => Reach::Offline(Some(error.clone())),
            },
            sessions: rows(machine.sessions.iter().filter(own), &machine.host_id),
        });
        for host in &machine.hosts {
            if host.host_id == machine.host_id || signed_in.contains(&&host.host_id) {
                continue;
            }
            places.push(Place {
                host_id: host.host_id.clone(),
                name: host.host_name.clone(),
                kind: Kind::BehindHub(machine.name.clone()),
                reach: if host.online {
                    Reach::Online
                } else {
                    Reach::Offline(None)
                },
                sessions: rows(
                    machine
                        .sessions
                        .iter()
                        .filter(|head| head.host_id.as_ref() == Some(&host.host_id)),
                    &machine.host_id,
                ),
            });
        }
    }
    places
}

/// The top-level sessions of `heads` worth listing, live work first: needs you, then running,
/// then the rest, each newest first. Archived and moved sessions are left out.
fn rows<'a>(heads: impl Iterator<Item = &'a SessionHead>, via: &HostId) -> Vec<SessionRow> {
    let mut rows: Vec<SessionRow> = heads
        .filter(|head| head.parent.is_none())
        .filter(|head| !matches!(head.status, SessionStatus::Archived | SessionStatus::Moved))
        .map(|head| SessionRow {
            id: head.session_id.to_string(),
            via: via.clone(),
            title: head
                .title
                .clone()
                .or_else(|| head.task.clone())
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Untitled session".to_owned()),
            status: head.status,
        })
        .collect();
    // Session ids are ULIDs: newest sorts last.
    rows.sort_by(|a, b| rank(a.status).cmp(&rank(b.status)).then(b.id.cmp(&a.id)));
    rows
}

fn rank(status: SessionStatus) -> u8 {
    match status {
        SessionStatus::NeedsYou | SessionStatus::NeedsLogin => 0,
        SessionStatus::Running | SessionStatus::WaitingForCapacity => 1,
        SessionStatus::Error => 2,
        _ => 3,
    }
}

/// Where a new session runs, as the new session page lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The project's name, or "Chat".
    pub title: String,
    /// The machine it runs on, and the project when there is one; else a chat, with no project.
    pub host_id: HostId,
    pub machine: String,
    pub project_id: Option<ProjectId>,
}

/// One target per project of each connected machine that runs sessions (not a hub), by name,
/// then a chat on each such machine.
pub fn targets(machines: &[Machine]) -> Vec<Target> {
    let runs = || {
        machines
            .iter()
            .filter(|m| m.hosts.is_empty() && m.connection == ConnectionState::Connected)
    };
    let mut targets: Vec<Target> = runs()
        .flat_map(|machine| {
            machine.projects.iter().map(|project| Target {
                title: project.name.clone(),
                host_id: machine.host_id.clone(),
                machine: machine.name.clone(),
                project_id: Some(project.project_id.clone()),
            })
        })
        .collect();
    targets.sort_by_key(|target| (target.title.to_lowercase(), target.machine.clone()));
    targets.extend(runs().map(|machine| Target {
        title: "Chat".to_owned(),
        host_id: machine.host_id.clone(),
        machine: machine.name.clone(),
        project_id: None,
    }));
    targets
}

/// A section of the Board: its heading and its tasks, each with its machine's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: &'static str,
    pub tasks: Vec<(SessionRow, String)>,
}

/// The Board: every machine's top-level sessions as tasks, in three sections as the Mac's
/// (docs/apple-design.md, the Board): waiting for you (an approval, a question, a login or a
/// failed turn), working, and the rest; each newest first. Empty sections are left out.
pub fn board(places: &[Place]) -> Vec<Section> {
    let mut sections = [
        ("Waiting for you", Vec::new()),
        ("Working", Vec::new()),
        ("Recent", Vec::new()),
    ];
    for place in places {
        for row in &place.sessions {
            let at = match row.status {
                SessionStatus::NeedsYou | SessionStatus::NeedsLogin | SessionStatus::Error => 0,
                SessionStatus::Running | SessionStatus::WaitingForCapacity => 1,
                _ => 2,
            };
            sections[at].1.push((row.clone(), place.name.clone()));
        }
    }
    sections
        .into_iter()
        .filter(|(_, tasks)| !tasks.is_empty())
        .map(|(heading, mut tasks)| {
            tasks.sort_by(|a: &(SessionRow, String), b| b.0.id.cmp(&a.0.id));
            Section { heading, tasks }
        })
        .collect()
}

/// A session's state, in words, beside its glyph.
pub fn status_text(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "Idle",
        SessionStatus::Running => "Running",
        SessionStatus::WaitingForCapacity => "Waiting for capacity",
        SessionStatus::NeedsYou => "Needs you",
        SessionStatus::NeedsLogin => "Needs a login",
        SessionStatus::Error => "Failed",
        SessionStatus::Archived => "Archived",
        SessionStatus::Moved => "Moved",
        _ => "Unknown",
    }
}

/// A session state's class, for its glyph's colour and shape.
pub fn status_class(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::NeedsYou | SessionStatus::NeedsLogin => "needs-you",
        SessionStatus::Running | SessionStatus::WaitingForCapacity => "running",
        SessionStatus::Error => "failed",
        _ => "idle",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder_protocol::{AccountId, FleetHost, SessionId, Timestamp};

    fn machine(id: &str, name: &str) -> Machine {
        serde_json::from_value(serde_json::json!({
            "host_id": id,
            "name": name,
            "addresses": [],
            "address": null,
            "fingerprint": "",
            "connection": "Connected",
            "quality": herder_client_core::ConnectionQuality::default(),
            "role": null,
            "user_id": null,
            "person_id": null,
            "herder_version": null,
            "sessions": [],
            "hosts": [],
            "projects": [],
            "accounts": [],
            "failover": {"pin": false},
            "providers": [],
            "terminals": [],
            "resources": null,
            "session_usage": {},
            "hub": null,
            "skills": null,
            "session_skills": {},
            "update": null,
            "approvals": []
        }))
        .unwrap_or_else(|err| panic!("a machine: {err}"))
    }

    fn head(
        id: &str,
        host: Option<&str>,
        status: SessionStatus,
        title: Option<&str>,
    ) -> SessionHead {
        SessionHead {
            session_id: SessionId::new(id),
            host_id: host.map(HostId::new),
            head_seq: Default::default(),
            status,
            parent: None,
            parent_host: None,
            task: None,
            title: title.map(str::to_owned),
            summary: None,
            project_id: None,
            chat: false,
            account_id: AccountId::new("a"),
            children_need_you: 0,
            queue: Vec::new(),
            threads: Vec::new(),
            origin: None,
            personal_agent: None,
            schedule_run: None,
        }
    }

    fn host(id: &str, name: &str, online: bool) -> FleetHost {
        FleetHost {
            host_id: HostId::new(id),
            host_name: name.into(),
            online,
            last_seen: Timestamp::now(),
            usage: None,
            relay: false,
            fingerprint: None,
            addresses: Vec::new(),
        }
    }

    #[test]
    fn a_machine_lists_its_live_sessions_first() {
        let mut devbox = machine("devbox", "devbox");
        devbox.sessions = vec![
            head("01A", None, SessionStatus::Idle, Some("Old idea")),
            head("01B", None, SessionStatus::Running, None),
            head("01C", None, SessionStatus::NeedsYou, Some("Fix login")),
            head("01D", None, SessionStatus::Archived, Some("Done")),
        ];
        let places = places(&[devbox]);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].kind, Kind::Machine);
        assert_eq!(places[0].reach, Reach::Online);
        let titles: Vec<&str> = places[0].sessions.iter().map(|row| &*row.title).collect();
        assert_eq!(titles, ["Fix login", "Untitled session", "Old idea"]);
        assert_eq!((places[0].waiting(), places[0].running()), (1, 1));
    }

    #[test]
    fn a_hub_lists_the_hosts_behind_it_not_signed_in_to_directly() {
        let mut hub = machine("hub", "home hub");
        hub.hosts = vec![
            host("hub", "home hub", true),
            host("laptop", "laptop", false),
            host("devbox", "devbox", true),
        ];
        hub.sessions = vec![
            head(
                "01A",
                Some("laptop"),
                SessionStatus::Idle,
                Some("On the laptop"),
            ),
            head(
                "01B",
                Some("devbox"),
                SessionStatus::Running,
                Some("On devbox"),
            ),
        ];
        let devbox = machine("devbox", "devbox");
        let places = places(&[hub, devbox]);
        let names: Vec<(&str, &Kind)> = places.iter().map(|p| (&*p.name, &p.kind)).collect();
        assert_eq!(
            names,
            [
                ("home hub", &Kind::Hub),
                ("laptop", &Kind::BehindHub("home hub".into())),
                ("devbox", &Kind::Machine),
            ]
        );
        assert!(places[0].sessions.is_empty());
        assert_eq!(places[1].reach, Reach::Offline(None));
        assert_eq!(places[1].sessions[0].title, "On the laptop");
        // Seen through the hub, it opens through the hub.
        assert_eq!(places[1].sessions[0].via, HostId::new("hub"));
        assert_eq!(places[2].sessions.len(), 0);
    }

    #[test]
    fn a_new_session_runs_on_a_project_of_a_connected_machine_or_in_a_chat() {
        let mut devbox = machine("devbox", "devbox");
        devbox.projects = vec![
            serde_json::from_value(serde_json::json!({
                "project_id": "p-web", "name": "web", "paths": ["/srv/web"]
            }))
            .unwrap_or_else(|err| panic!("a project: {err}")),
        ];
        let mut hub = machine("hub", "hub");
        hub.hosts = vec![host("hub", "hub", true)];
        let mut away = machine("away", "away");
        away.connection = ConnectionState::Connecting;
        let shown: Vec<(String, String)> = targets(&[hub, devbox, away])
            .into_iter()
            .map(|t| (t.title, t.machine))
            .collect();
        assert_eq!(
            shown,
            [
                ("web".to_owned(), "devbox".to_owned()),
                ("Chat".to_owned(), "devbox".to_owned())
            ]
        );
    }

    #[test]
    fn the_board_puts_what_waits_for_the_person_first_newest_first() {
        let mut devbox = machine("devbox", "devbox");
        devbox.sessions = vec![
            head("01A", None, SessionStatus::Idle, Some("Old idea")),
            head("01B", None, SessionStatus::Error, Some("Broke")),
            head("01C", None, SessionStatus::Running, Some("Busy")),
            head("01D", None, SessionStatus::NeedsYou, Some("Asks")),
            head("01E", None, SessionStatus::Idle, Some("New idea")),
        ];
        let board = board(&places(&[devbox]));
        let shown: Vec<(&str, Vec<&str>)> = board
            .iter()
            .map(|section| {
                let titles = section.tasks.iter().map(|(row, _)| &*row.title).collect();
                (section.heading, titles)
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("Waiting for you", vec!["Asks", "Broke"]),
                ("Working", vec!["Busy"]),
                ("Recent", vec!["New idea", "Old idea"]),
            ]
        );
        assert_eq!(board[0].tasks[0].1, "devbox");
    }
}
