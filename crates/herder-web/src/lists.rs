//! What the window lists, as the Linux app's `lists` builds them: the Board, the chats and
//! each project's tasks, in the sections their sort makes, what waits for the person first;
//! the person's own agent pinned apart; the projects the sidebar lists; and the machines whose
//! open work stalled.
//!
//! A browser follows only the sessions it opens, so it knows when the others last did
//! something only from what it saw of them: [`Recency`] notes when a session's events grew
//! while the page was open, and a session it has not seen work since counts from its creation.

use std::collections::HashMap;

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{ProjectId, Seq, SessionStatus, Timestamp};

use crate::fleet::{Place, SessionRow};

/// How a task list orders its tasks, as the Mac's sort menu picks it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// By last activity, a section a day.
    Recent,
    /// By creation, a section a day: a task keeps its place while its sessions work.
    #[default]
    Created,
    /// A section a project, each newest created first.
    Project,
    /// By title, in one section.
    Name,
}

impl Sort {
    /// The Board's choices.
    pub const BOARD: [Sort; 3] = [Sort::Recent, Sort::Created, Sort::Project];
    /// A project's list's and Chats' choices.
    pub const SESSIONS: [Sort; 3] = [Sort::Recent, Sort::Created, Sort::Name];

    pub fn title(self) -> &'static str {
        match self {
            Sort::Recent => "Recent",
            Sort::Created => "Created",
            Sort::Project => "Project",
            Sort::Name => "Name",
        }
    }

    /// The sort titled `title`, as it is kept.
    pub fn named(title: &str) -> Option<Sort> {
        [Sort::Recent, Sort::Created, Sort::Project, Sort::Name]
            .into_iter()
            .find(|sort| sort.title() == title)
    }
}

/// Which tasks a list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum List {
    /// Every task that is no chat, across all machines.
    Board,
    /// The sessions about no project.
    Chats,
    /// One project's tasks, on every machine that has it.
    Project(ProjectId),
}

/// A section of a list: its heading, empty for none, and its tasks, each with its machine's
/// name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    /// Whether it holds what waits for the person.
    pub waiting: bool,
    pub tasks: Vec<(SessionRow, String)>,
}

/// A list's content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    /// The person's own agent, pinned at the top of the Board and the chats, with its
    /// machine's name.
    pub agent: Option<(SessionRow, String)>,
    pub sections: Vec<Section>,
}

impl Listed {
    /// Whether it shows nothing.
    pub fn is_empty(&self) -> bool {
        self.agent.is_none() && self.sections.is_empty()
    }
}

/// When this browser saw each session last do something: its events grew while the page was
/// open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recency(HashMap<String, (Seq, Option<Timestamp>)>);

impl Recency {
    /// Notes, at `now`, the sessions of `places` whose events grew since they were last seen.
    pub fn observe(&mut self, places: &[Place], now: Timestamp) {
        for row in places.iter().flat_map(|place| &place.sessions) {
            match self.0.get_mut(&row.id) {
                Some((seq, at)) if row.head_seq > *seq => {
                    *seq = row.head_seq;
                    *at = Some(now);
                }
                Some(_) => {}
                None => {
                    self.0.insert(row.id.clone(), (row.head_seq, None));
                }
            }
        }
    }

    /// When `row` last did something, as far as this browser knows: when it was seen working,
    /// else when it was created.
    pub fn at(&self, row: &SessionRow) -> Option<Timestamp> {
        let seen = self.0.get(&row.id).and_then(|(_, at)| *at);
        seen.max(row.created)
    }
}

/// Whether a task waits for the person: an approval, a question, a login or a failed turn.
fn waits(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::NeedsYou | SessionStatus::NeedsLogin | SessionStatus::Error
    )
}

/// The tasks of `list` across `places`, in sections: what waits for the person first, then
/// the rest as `sort` makes them, days as `day` names them; newest first within each. The
/// person's own agent is pinned apart, on the Board and the chats, and in no section.
pub fn list(
    places: &[Place],
    list: &List,
    sort: Sort,
    recency: &Recency,
    day: impl Fn(Timestamp) -> String,
) -> Listed {
    let mut tasks: Vec<(SessionRow, String)> = Vec::new();
    let mut agent: Option<(SessionRow, String)> = None;
    for place in places {
        for row in &place.sessions {
            if row.agent {
                if agent.as_ref().is_none_or(|(newest, _)| row.id > newest.id) {
                    agent = Some((row.clone(), place.name.clone()));
                }
                continue;
            }
            let listed = match list {
                List::Board => !row.chat,
                List::Chats => row.chat,
                List::Project(id) => row.project.as_ref().is_some_and(|(p, _)| p == id),
            };
            if listed {
                tasks.push((row.clone(), place.name.clone()));
            }
        }
    }
    let at = |row: &SessionRow| match sort {
        Sort::Recent => recency.at(row),
        _ => row.created,
    };
    // Newest first; ties, and tasks without a time, newest created first: ids are ULIDs.
    tasks.sort_by(|(a, _), (b, _)| at(b).cmp(&at(a)).then_with(|| b.id.cmp(&a.id)));
    let (waiting, rest): (Vec<_>, Vec<_>) =
        tasks.into_iter().partition(|(row, _)| waits(row.status));
    let mut sections = Vec::new();
    if !waiting.is_empty() {
        sections.push(Section {
            heading: "Waiting for you".to_owned(),
            waiting: true,
            tasks: waiting,
        });
    }
    let mut sorted: Vec<Section> = Vec::new();
    let mut put = |heading: String, task: (SessionRow, String)| match sorted
        .iter_mut()
        .find(|section| section.heading == heading)
    {
        Some(section) => section.tasks.push(task),
        None => sorted.push(Section {
            heading,
            waiting: false,
            tasks: vec![task],
        }),
    };
    match sort {
        Sort::Recent | Sort::Created => {
            for task in rest {
                let heading = at(&task.0).map_or_else(|| "Earlier".to_owned(), &day);
                put(heading, task);
            }
        }
        Sort::Project => {
            for task in rest {
                let heading = task
                    .0
                    .project
                    .as_ref()
                    .map_or_else(|| "No project yet".to_owned(), |(_, name)| name.clone());
                put(heading, task);
            }
            sorted.sort_by_key(|section| section.heading.to_lowercase());
        }
        Sort::Name => {
            let mut rest = rest;
            rest.sort_by_key(|(row, _)| row.title.to_lowercase());
            if !rest.is_empty() {
                sorted.push(Section {
                    heading: String::new(),
                    waiting: false,
                    tasks: rest,
                });
            }
        }
    }
    sections.extend(sorted);
    let agent = agent.filter(|_| matches!(list, List::Board | List::Chats));
    Listed { agent, sections }
}

/// A project as the sidebar lists it, merged across machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEntry {
    pub project_id: ProjectId,
    pub name: String,
    /// Tasks waiting for the person, and running.
    pub waiting: usize,
    pub running: usize,
}

/// Every project of `machines`, merged by id, with its live counts from `places`; by name.
pub fn projects(machines: &[Machine], places: &[Place]) -> Vec<ProjectEntry> {
    let mut projects: Vec<ProjectEntry> = Vec::new();
    for project in machines.iter().flat_map(|machine| &machine.projects) {
        if !projects.iter().any(|p| p.project_id == project.project_id) {
            projects.push(ProjectEntry {
                project_id: project.project_id.clone(),
                name: project.name.clone(),
                waiting: 0,
                running: 0,
            });
        }
    }
    for row in places.iter().flat_map(|place| &place.sessions) {
        let Some((id, _)) = &row.project else {
            continue;
        };
        let Some(entry) = projects.iter_mut().find(|p| p.project_id == *id) else {
            continue;
        };
        if waits(row.status) {
            entry.waiting += 1;
        } else if row.status == SessionStatus::Running {
            entry.running += 1;
        }
    }
    projects.sort_by_key(|project| project.name.to_lowercase());
    projects
}

/// The machines that run sessions, are offline, and had work open on them, with how many
/// sessions wait on each: a hub, one connecting, or one asleep with nothing open, say nothing.
pub fn stalled(machines: &[Machine]) -> Vec<(&Machine, usize)> {
    machines
        .iter()
        .filter(|m| {
            m.hosts.is_empty()
                && m.hub.is_none()
                && matches!(m.connection, ConnectionState::Disconnected { .. })
        })
        .map(|m| {
            let open = m
                .sessions
                .iter()
                .filter(|head| head.host_id.as_ref().is_none_or(|host| *host == m.host_id))
                .filter(|head| {
                    matches!(
                        head.status,
                        SessionStatus::Running
                            | SessionStatus::WaitingForCapacity
                            | SessionStatus::NeedsYou
                    )
                })
                .count();
            (m, open)
        })
        .filter(|(_, open)| *open > 0)
        .collect()
}

/// "devbox is offline · 2 sessions wait on it", or `None` when no open work waits.
pub fn stalled_line(machines: &[Machine]) -> Option<String> {
    let stalled = stalled(machines);
    let (first, _) = stalled.first()?;
    let work: usize = stalled.iter().map(|(_, open)| open).sum();
    let sessions = if work == 1 {
        "1 session waits".to_owned()
    } else {
        format!("{work} sessions wait")
    };
    Some(if stalled.len() == 1 {
        format!("{} is offline · {sessions} on it", first.name)
    } else {
        format!(
            "{} machines are offline · {sessions} on them",
            stalled.len()
        )
    })
}

/// The connected hub the person's agent lives on: a machine with hosts that knows this
/// browser as a person.
pub fn agent_hub(machines: &[Machine]) -> Option<&Machine> {
    machines.iter().find(|machine| {
        !machine.hosts.is_empty()
            && machine.person_id.is_some()
            && machine.connection == ConnectionState::Connected
    })
}

/// The pinned agent's second line: why no agent runs, else what it is about, else where it
/// stands.
pub fn agent_line(agent: Option<&SessionRow>, waiting: Option<&str>) -> String {
    match (agent, waiting) {
        (None, Some(waiting)) => format!("Waiting: {waiting}"),
        (Some(row), _) => row
            .summary
            .clone()
            .unwrap_or_else(|| crate::fleet::status_text(row.status).to_owned()),
        (None, None) => "Starting…".to_owned(),
    }
}

/// Whether the window has something to show, so the launch splash goes: a machine answered,
/// none is still connecting, or the Board lists a task.
pub fn ready(machines: &[Machine], places: &[Place]) -> bool {
    machines
        .iter()
        .any(|m| m.connection == ConnectionState::Connected)
        || !machines
            .iter()
            .any(|m| m.connection == ConnectionState::Connecting)
        || places.iter().any(|place| !place.sessions.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder_protocol::HostId;

    use crate::fleet::{Kind, Reach};

    fn row(id: &str, status: SessionStatus, title: &str) -> SessionRow {
        SessionRow {
            id: id.to_owned(),
            via: HostId::new("devbox"),
            title: title.to_owned(),
            status,
            project: None,
            chat: false,
            agent: false,
            summary: None,
            created: crate::fleet::created(&herder_protocol::SessionId::new(id)),
            head_seq: 1,
        }
    }

    /// A ULID created `days` days after 2026-12-01, and `n` milliseconds.
    fn id(days: i64, n: i64) -> String {
        const DIGITS: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
        let start = Timestamp::from_second(1_796_083_200).unwrap_or_else(|err| panic!("{err}"));
        let mut millis = start.as_millisecond() + days * 86_400_000 + n;
        let mut time = [b'0'; 10];
        for at in (0..10).rev() {
            time[at] = DIGITS[usize::try_from(millis % 32).unwrap_or_default()];
            millis /= 32;
        }
        format!("{}0000000000000000", String::from_utf8_lossy(&time))
    }

    fn place(sessions: Vec<SessionRow>) -> Place {
        Place {
            host_id: HostId::new("devbox"),
            name: "devbox".to_owned(),
            kind: Kind::Machine,
            reach: Reach::Online,
            sessions,
        }
    }

    fn day(at: Timestamp) -> String {
        format!("day {}", (at.as_second() - 1_796_083_200) / 86_400)
    }

    fn shown(listed: &Listed) -> Vec<(String, Vec<String>)> {
        listed
            .sections
            .iter()
            .map(|s| {
                let titles = s.tasks.iter().map(|(row, _)| row.title.clone()).collect();
                (s.heading.clone(), titles)
            })
            .collect()
    }

    fn sections(list: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        list.iter()
            .map(|(heading, titles)| {
                (
                    (*heading).to_owned(),
                    titles.iter().map(|t| (*t).to_owned()).collect(),
                )
            })
            .collect()
    }

    fn web() -> Option<(ProjectId, String)> {
        Some((ProjectId::new("p-web"), "web".to_owned()))
    }

    #[test]
    fn the_board_puts_what_waits_first_then_sorts_the_rest() {
        let mut api = row(&id(1, 0), SessionStatus::Idle, "Api");
        api.project = web();
        let mut chat = row(&id(2, 5), SessionStatus::Idle, "A chat");
        chat.chat = true;
        let places = [place(vec![
            row(&id(0, 0), SessionStatus::Idle, "Old idea"),
            api,
            row(&id(1, 1), SessionStatus::NeedsYou, "Asks"),
            row(&id(2, 0), SessionStatus::Running, "Busy"),
            chat,
        ])];
        let recency = Recency::default();
        let created = list(&places, &List::Board, Sort::Created, &recency, day);
        assert_eq!(
            shown(&created),
            sections(&[
                ("Waiting for you", &["Asks"]),
                ("day 2", &["Busy"]),
                ("day 1", &["Api"]),
                ("day 0", &["Old idea"]),
            ])
        );
        let by_project = list(&places, &List::Board, Sort::Project, &recency, day);
        assert_eq!(
            shown(&by_project),
            sections(&[
                ("Waiting for you", &["Asks"]),
                ("No project yet", &["Busy", "Old idea"]),
                ("web", &["Api"]),
            ])
        );
        // The chat is in Chats, not on the Board.
        let chats = list(&places, &List::Chats, Sort::Name, &recency, day);
        assert_eq!(shown(&chats), sections(&[("", &["A chat"])]));
        let project = list(
            &places,
            &List::Project(ProjectId::new("p-web")),
            Sort::Created,
            &recency,
            day,
        );
        assert_eq!(shown(&project), sections(&[("day 1", &["Api"])]));
    }

    #[test]
    fn recent_counts_from_when_the_browser_saw_a_session_work() {
        let old = row(&id(0, 0), SessionStatus::Idle, "Old");
        let new = row(&id(1, 0), SessionStatus::Idle, "New");
        let mut recency = Recency::default();
        let now = Timestamp::from_second(1_796_083_200 + 5 * 86_400)
            .unwrap_or_else(|err| panic!("{err}"));
        recency.observe(&[place(vec![old.clone(), new.clone()])], now);
        let mut worked = old.clone();
        worked.head_seq = 9;
        recency.observe(&[place(vec![worked.clone(), new.clone()])], now);
        let places = [place(vec![worked, new])];
        let recent = list(&places, &List::Board, Sort::Recent, &recency, day);
        assert_eq!(
            shown(&recent),
            sections(&[("day 5", &["Old"]), ("day 1", &["New"])])
        );
        let created = list(&places, &List::Board, Sort::Created, &recency, day);
        assert_eq!(
            shown(&created),
            sections(&[("day 1", &["New"]), ("day 0", &["Old"])])
        );
    }

    #[test]
    fn the_persons_agent_is_pinned_on_the_board_and_the_chats_only() {
        let mut agent = row(&id(3, 0), SessionStatus::Running, "Agent");
        agent.agent = true;
        agent.chat = true;
        agent.summary = Some("Planning the week".to_owned());
        let places = [place(vec![
            agent,
            row(&id(1, 0), SessionStatus::Idle, "Task"),
        ])];
        let recency = Recency::default();
        let board = list(&places, &List::Board, Sort::Created, &recency, day);
        assert_eq!(board.agent.as_ref().map(|(r, _)| &*r.title), Some("Agent"));
        assert_eq!(shown(&board), sections(&[("day 1", &["Task"])]));
        let chats = list(&places, &List::Chats, Sort::Created, &recency, day);
        assert!(chats.sections.is_empty());
        assert!(!chats.is_empty());
        assert_eq!(
            agent_line(board.agent.as_ref().map(|(r, _)| r), None),
            "Planning the week"
        );
        assert_eq!(agent_line(None, Some("no account")), "Waiting: no account");
        let project = list(
            &places,
            &List::Project(ProjectId::new("p")),
            Sort::Created,
            &recency,
            day,
        );
        assert!(project.is_empty());
    }

    #[test]
    fn the_sidebar_counts_projects_and_names_machines_whose_open_work_stalled() {
        use crate::fleet::tests::{head, machine};
        let mut devbox = machine("devbox", "devbox");
        devbox.projects = vec![
            serde_json::from_value(serde_json::json!({
                "project_id": "p-web", "name": "web", "paths": ["/srv/web"]
            }))
            .unwrap_or_else(|err| panic!("a project: {err}")),
        ];
        let mut asks = head("01A", None, SessionStatus::NeedsYou, Some("Asks"));
        asks.project_id = Some(ProjectId::new("p-web"));
        let mut runs = head("01B", None, SessionStatus::Running, Some("Runs"));
        runs.project_id = Some(ProjectId::new("p-web"));
        devbox.sessions = vec![asks, runs];
        let places = crate::fleet::places(std::slice::from_ref(&devbox));
        let entries = projects(std::slice::from_ref(&devbox), &places);
        assert_eq!(
            entries,
            [ProjectEntry {
                project_id: ProjectId::new("p-web"),
                name: "web".to_owned(),
                waiting: 1,
                running: 1,
            }]
        );
        assert!(ready(std::slice::from_ref(&devbox), &places));
        assert_eq!(stalled_line(std::slice::from_ref(&devbox)), None);
        devbox.connection = ConnectionState::Disconnected {
            error: "timed out".to_owned(),
        };
        assert_eq!(
            stalled_line(std::slice::from_ref(&devbox)).as_deref(),
            Some("devbox is offline · 2 sessions wait on it")
        );
        let mut laptop = machine("laptop", "laptop");
        laptop.connection = ConnectionState::Connecting;
        assert!(!ready(std::slice::from_ref(&laptop), &[]));
        laptop.sessions = vec![head("01C", None, SessionStatus::Running, None)];
        laptop.connection = devbox.connection.clone();
        assert_eq!(
            stalled_line(&[devbox, laptop]).as_deref(),
            Some("2 machines are offline · 3 sessions wait on them")
        );
    }

    #[test]
    fn sorts_are_kept_by_title() {
        for sort in [Sort::Recent, Sort::Created, Sort::Project, Sort::Name] {
            assert_eq!(Sort::named(sort.title()), Some(sort));
        }
        assert_eq!(Sort::named("Size"), None);
    }
}
