//! What the window lists, built from plain [`Machine`] values and each session as its
//! subscription built it ([`Session`]), as the Mac app's `Lists` builds them: the Board, the
//! chats and each project's tasks, by day of last activity, each task tree's children under
//! it and the archived ones last; the requests waiting on the user; and what the sidebar
//! counts.

use std::collections::{HashMap, HashSet};

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    ApprovalId, BotId, HostId, ItemBody, ProjectId, QuestionId, SessionHead, SessionId,
    SessionOrigin, SessionStatus, Timestamp,
};

use crate::session::{Entry, Session, first_line};

/// A session on a machine.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub host_id: HostId,
    pub session_id: SessionId,
}

/// What the list pane shows: a section of the sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Section {
    /// Every task across all machines.
    #[default]
    Board,
    /// The sessions about no project.
    Chats,
    /// The bots' conversations: every bot's, or one bot's, on the machine that holds it.
    Bots(Option<(HostId, BotId)>),
    /// One project's tasks, on every machine that has it.
    Project(ProjectId),
    /// Hub: the hubs and machines, with their state.
    Hub,
    /// Integrations: the machines' bots and the catalog.
    Integrations,
    /// Skills: the library, the accounts' and the projects' skills.
    Skills,
    /// Tasks: the Basecamp to-dos and Jira issues assigned to the user and to the agent.
    Tasks,
}

/// A project as the sidebar lists it, merged across machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEntry {
    pub project_id: ProjectId,
    pub name: String,
    /// Tasks waiting for the user, and running.
    pub waiting: usize,
    pub running: usize,
}

/// A bot with conversations, as the sidebar lists it under Bots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotEntry {
    /// The machine that holds the bot, and the bot.
    pub host_id: HostId,
    pub bot_id: BotId,
    /// Tasks waiting for the user, and running.
    pub waiting: usize,
    pub running: usize,
}

/// A request waiting on the user: an approval or a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub key: SessionKey,
    /// The session's title, and the machine it runs on.
    pub title: String,
    pub machine: String,
    pub kind: RequestKind,
    pub since: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Approval {
        id: ApprovalId,
        summary: String,
        /// An agent's `store_secret` or `request_secret`, which only the session's own card
        /// answers with Allow: it puts the value on the hub.
        secret: bool,
    },
    Question {
        id: QuestionId,
        text: String,
        choices: Vec<String>,
        multi_select: bool,
    },
}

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

/// When a session was created, from its ULID: its first ten characters are milliseconds
/// since 1970 in Crockford's base 32. `None` for an id that is not a ULID.
pub fn created(id: &SessionId) -> Option<Timestamp> {
    const DIGITS: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let id = id.as_str();
    if id.len() != 26 {
        return None;
    }
    let mut millis: i64 = 0;
    for c in id[..10].chars() {
        let digit = DIGITS.find(c.to_ascii_uppercase())?;
        millis = millis.checked_mul(32)?.checked_add(digit as i64)?;
    }
    Timestamp::from_millisecond(millis).ok()
}

/// A task's row: a session and the agents of its task tree under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub key: SessionKey,
    pub title: String,
    pub status: SessionStatus,
    /// Whether a request of its waits on the user.
    pub waiting: bool,
    /// What it is doing, or last did.
    pub activity: String,
    pub project: Option<String>,
    /// For a bot's conversation, who wrote to the bot and where: "Sam · #general".
    pub origin: Option<String>,
    pub branch: String,
    pub machine: String,
    /// What it is about, in a sentence or two, once its daemon wrote it.
    pub summary: Option<String>,
    /// Its last event, for its age and its day.
    pub at: Option<Timestamp>,
    /// When it was created, as its id says.
    pub created: Option<Timestamp>,
    pub children: Vec<Task>,
}

impl Task {
    /// How the task tree stands, for the agents line: whether one of them waits, runs.
    pub fn children_state(&self) -> Option<&'static str> {
        if self.children.is_empty() {
            return None;
        }
        Some(if self.children.iter().any(|child| child.waiting) {
            "Needs you"
        } else if self
            .children
            .iter()
            .any(|child| child.status == SessionStatus::Running)
        {
            "Running"
        } else {
            "Done"
        })
    }
}

/// The list pane's content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub requests: Vec<Request>,
    /// Sections as the sort makes them: a heading and its tasks. A day each, newest first;
    /// a project each, by name; or one untitled.
    pub days: Vec<(String, Vec<Task>)>,
    pub archived: Vec<Task>,
    /// The person's personal agent, pinned at the top of the Board and the chats; its helpers
    /// are its children, which no list shows.
    pub agent: Option<Task>,
}

/// The listed sessions, without the copies a hub keeps of a machine this device is paired
/// with too: following both would show every such session twice.
pub fn keys(machines: &[Machine]) -> HashSet<SessionKey> {
    let direct: HashSet<(&HostId, &SessionId)> = machines
        .iter()
        .filter(|machine| machine.hosts.is_empty())
        .flat_map(|machine| {
            machine
                .sessions
                .iter()
                .map(move |head| (&machine.host_id, &head.session_id))
        })
        .collect();
    machines
        .iter()
        .flat_map(|machine| {
            machine.sessions.iter().filter_map(|head| {
                let shadowed = head
                    .host_id
                    .as_ref()
                    .is_some_and(|host| direct.contains(&(host, &head.session_id)));
                (!shadowed).then(|| key(machine, head))
            })
        })
        .collect()
}

/// The host that runs a listed session: a hub lists its hosts' sessions.
fn runs_on<'h>(machine: &'h Machine, head: &'h SessionHead) -> &'h HostId {
    head.host_id.as_ref().unwrap_or(&machine.host_id)
}

fn key(machine: &Machine, head: &SessionHead) -> SessionKey {
    SessionKey {
        host_id: machine.host_id.clone(),
        session_id: head.session_id.clone(),
    }
}

/// A connection's state in words.
pub fn connection(state: &ConnectionState) -> &str {
    match state {
        ConnectionState::Connected => "Connected",
        ConnectionState::Connecting => "Connecting…",
        ConnectionState::Disconnected { .. } => "Offline",
    }
}

/// The machines' state in a few words, as the Board's header says it.
pub fn fleet_status(machines: &[Machine]) -> String {
    let connected = machines
        .iter()
        .filter(|machine| machine.connection == ConnectionState::Connected)
        .count();
    match machines.len() {
        0 => "No machines yet".to_owned(),
        1 if connected == 1 => "Connected".to_owned(),
        total if connected == total => format!("All {total} machines connected"),
        total => format!("{connected} of {total} machines connected"),
    }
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

/// What a request's card says it asks, and what it shows under that: "Allow Bash?" over
/// the command, as the agent's `Tool: detail` summary gives them; a secret, a question, or an
/// approval with no tool to name says so plainly, over the whole summary.
pub fn request_ask(kind: &RequestKind) -> (String, Option<String>) {
    match kind {
        RequestKind::Question { .. } => ("Question".to_owned(), None),
        RequestKind::Approval {
            summary,
            secret: true,
            ..
        } => ("Store a secret?".to_owned(), Some(summary.clone())),
        RequestKind::Approval { summary, .. } => match summary.split_once(": ") {
            Some((tool, detail)) if !detail.trim().is_empty() => {
                (format!("Allow {tool}?"), Some(detail.trim().to_owned()))
            }
            _ => ("Allow this?".to_owned(), Some(summary.clone())),
        },
    }
}

/// `text` with no line break inside its tokens: a word joiner on each side of every character
/// that is not a letter, a digit or a space, so a command wraps at its spaces and a path or
/// branch never breaks after a slash. Only for display: never for text a user copies.
pub fn unbroken(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_alphanumeric() || c.is_whitespace() {
            out.push(c);
        } else {
            out.push('\u{2060}');
            out.push(c);
            out.push('\u{2060}');
        }
    }
    out
}

/// How long ago `at` was, as a row says it: `now`, `4m`, `3h`, `2d`, `5w`.
pub fn age(at: Timestamp, now: Timestamp) -> String {
    let seconds = now.as_second().saturating_sub(at.as_second()).max(0);
    match seconds {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        86_400..604_800 => format!("{}d", seconds / 86_400),
        _ => format!("{}w", seconds / 604_800),
    }
}

/// The lists over the machines and what each session's events built.
pub struct Lists<'a> {
    pub machines: &'a [Machine],
    pub sessions: &'a HashMap<SessionKey, Session>,
}

impl<'a> Lists<'a> {
    /// Every project with a clone on a machine, merged by id, with its live counts; by name.
    pub fn projects(&self) -> Vec<ProjectEntry> {
        let mut projects: Vec<ProjectEntry> = Vec::new();
        for machine in self.machines {
            for project in &machine.projects {
                if !projects.iter().any(|p| p.project_id == project.project_id) {
                    projects.push(ProjectEntry {
                        project_id: project.project_id.clone(),
                        name: project.name.clone(),
                        waiting: 0,
                        running: 0,
                    });
                }
            }
        }
        for (machine, head) in self.heads() {
            // A bot's conversations count under Bots, not their project, and a job's runs in
            // the job.
            if self.origin(machine, head).is_some() || self.hidden_run(machine, head) {
                continue;
            }
            let Some(project) = self.project_of(machine, head) else {
                continue;
            };
            let Some(entry) = projects.iter_mut().find(|p| p.project_id == project) else {
                continue;
            };
            if self.waiting(&key(machine, head), head) {
                entry.waiting += 1;
            } else if head.status == SessionStatus::Running {
                entry.running += 1;
            }
        }
        projects.sort_by_key(|project| project.name.to_lowercase());
        projects
    }

    /// Every bot with a conversation, by id then machine, with its live counts.
    pub fn bots(&self) -> Vec<BotEntry> {
        let mut bots: Vec<BotEntry> = Vec::new();
        for (machine, head) in self.heads() {
            let Some((host_id, origin)) = self.origin(machine, head) else {
                continue;
            };
            let at = match bots
                .iter()
                .position(|b| b.host_id == host_id && b.bot_id == origin.bot_id)
            {
                Some(at) => at,
                None => {
                    bots.push(BotEntry {
                        host_id,
                        bot_id: origin.bot_id.clone(),
                        waiting: 0,
                        running: 0,
                    });
                    bots.len() - 1
                }
            };
            if self.waiting(&key(machine, head), head) {
                bots[at].waiting += 1;
            } else if head.status == SessionStatus::Running {
                bots[at].running += 1;
            }
        }
        bots.sort_by(|a, b| (&a.bot_id, &a.host_id).cmp(&(&b.bot_id, &b.host_id)));
        bots
    }

    /// The requests waiting on the user in `section`, oldest first.
    pub fn requests(&self, section: &Section) -> Vec<Request> {
        let mut requests = Vec::new();
        for (machine, head) in self.heads() {
            if !self.in_section(machine, head, section) {
                continue;
            }
            let key = key(machine, head);
            let Some(session) = self.sessions.get(&key) else {
                continue;
            };
            let title = self.title(head, Some(session));
            let machine = self.place(machine, head);
            for approval in session.approvals.iter().filter(|a| a.to_user()) {
                requests.push(Request {
                    key: key.clone(),
                    title: title.clone(),
                    machine: machine.clone(),
                    kind: RequestKind::Approval {
                        id: approval.id.clone(),
                        summary: approval.summary.clone(),
                        secret: approval.secret.is_some() || approval.secret_request.is_some(),
                    },
                    since: approval.since,
                });
            }
            for question in session.questions.iter().filter(|q| q.to_user()) {
                requests.push(Request {
                    key: key.clone(),
                    title: title.clone(),
                    machine: machine.clone(),
                    kind: RequestKind::Question {
                        id: question.id.clone(),
                        text: question.text.clone(),
                        choices: question.choices.clone(),
                        multi_select: question.multi_select,
                    },
                    since: question.since,
                });
            }
        }
        requests.sort_by_key(|request| request.since);
        requests
    }

    /// The tasks of `section` whose title, branch, project or machine has `query`, in
    /// sections as `sort` makes them, days in the local time zone, and the archived ones
    /// apart, newest created first.
    pub fn view(
        &self,
        section: &Section,
        query: &str,
        sort: Sort,
        day: impl Fn(Timestamp) -> String,
    ) -> View {
        let query = query.trim().to_lowercase();
        let listed = keys(self.machines);
        let agent = self.agent();
        let mut tasks: Vec<Task> = Vec::new();
        for (machine, head) in self.heads() {
            let key = key(machine, head);
            if !listed.contains(&key)
                || !self.in_section(machine, head, section)
                || agent.as_ref().is_some_and(|agent| agent.key == key)
            {
                continue;
            }
            // A child shows under its parent when its parent is listed.
            if self.parent(machine, head).is_some() {
                continue;
            }
            tasks.push(self.task(machine, head));
        }
        tasks.retain(|task| query.is_empty() || matches(task, &query));
        newest(&mut tasks, |task| task.created);
        let (archived, mut live): (Vec<Task>, Vec<Task>) = tasks
            .into_iter()
            .partition(|task| task.status == SessionStatus::Archived);
        let mut days: Vec<(String, Vec<Task>)> = Vec::new();
        match sort {
            Sort::Recent | Sort::Created => {
                let at = |task: &Task| {
                    if sort == Sort::Recent {
                        task.at
                    } else {
                        task.created
                    }
                };
                newest(&mut live, at);
                for task in live {
                    let heading = at(&task).map(&day).unwrap_or_else(|| "Earlier".to_owned());
                    match days.last_mut() {
                        Some((last, tasks)) if *last == heading => tasks.push(task),
                        _ => days.push((heading, vec![task])),
                    }
                }
            }
            Sort::Project => {
                for task in live {
                    let heading = task
                        .project
                        .clone()
                        .unwrap_or_else(|| "No project yet".to_owned());
                    match days.iter_mut().find(|(title, _)| *title == heading) {
                        Some((_, tasks)) => tasks.push(task),
                        None => days.push((heading, vec![task])),
                    }
                }
                days.sort_by_key(|(title, _)| title.to_lowercase());
            }
            Sort::Name => {
                live.sort_by_key(|task| task.title.to_lowercase());
                if !live.is_empty() {
                    days.push((String::new(), live));
                }
            }
        }
        let mut requests = self.requests(section);
        requests.retain(|request| {
            query.is_empty()
                || [&request.title, &request.machine]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
        });
        let agent = agent.filter(|agent| {
            matches!(section, Section::Board | Section::Chats)
                && (query.is_empty() || matches(agent, &query))
        });
        View {
            requests,
            days,
            archived,
            agent,
        }
    }

    /// The person's personal agent: the newest live session a machine lists as the agent of
    /// the person this device is there, with its helpers as its children.
    pub fn agent(&self) -> Option<Task> {
        let (machine, head) = self
            .heads()
            .filter(|(machine, head)| {
                head.personal_agent.is_some()
                    && head.personal_agent == machine.person_id
                    && head.status != SessionStatus::Archived
            })
            .max_by(|(_, a), (_, b)| a.session_id.cmp(&b.session_id))?;
        Some(self.task(machine, head))
    }

    /// The bots' conversations of `section` a search finds, a section a bot named by `name`,
    /// newest first, and the archived ones apart. Unlike the other lists it has no requests:
    /// a waiting conversation shows on the Board.
    // screen: bot-sessions
    pub fn bot_view(
        &self,
        section: &Section,
        query: &str,
        name: impl Fn(&HostId, &BotId) -> String,
    ) -> View {
        let query = query.trim().to_lowercase();
        let mut tasks: Vec<((HostId, BotId), Task)> = Vec::new();
        for (machine, head) in self.heads() {
            if !self.in_section(machine, head, section) || self.parent(machine, head).is_some() {
                continue;
            }
            let Some((host_id, origin)) = self.origin(machine, head) else {
                continue;
            };
            tasks.push(((host_id, origin.bot_id), self.task(machine, head)));
        }
        tasks.retain(|(_, task)| query.is_empty() || matches(task, &query));
        tasks.sort_by(|(a_bot, a), (b_bot, b)| {
            (&a_bot.1, &a_bot.0)
                .cmp(&(&b_bot.1, &b_bot.0))
                .then_with(|| b.at.cmp(&a.at))
                .then_with(|| a.title.cmp(&b.title))
        });
        let mut days: Vec<(String, Vec<Task>)> = Vec::new();
        let mut archived = Vec::new();
        let mut last: Option<(HostId, BotId)> = None;
        for (bot, task) in tasks {
            if task.status == SessionStatus::Archived {
                archived.push(task);
                continue;
            }
            if last.as_ref() == Some(&bot) {
                if let Some((_, tasks)) = days.last_mut() {
                    tasks.push(task);
                }
            } else {
                days.push((name(&bot.0, &bot.1), vec![task]));
                last = Some(bot);
            }
        }
        archived.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.title.cmp(&b.title)));
        // "trash-can  4", as the Mac app heads a bot's section.
        for (heading, tasks) in &mut days {
            *heading = format!("{heading}  {}", tasks.len());
        }
        View {
            requests: Vec::new(),
            days,
            archived,
            agent: None,
        }
    }

    /// How many requests wait on the user, and how many tasks run, across every machine.
    pub fn counts(&self, section: &Section) -> (usize, usize) {
        let mut running = 0;
        for (machine, head) in self.heads() {
            if self.in_section(machine, head, section) && head.status == SessionStatus::Running {
                running += 1;
            }
        }
        (self.requests(section).len(), running)
    }

    /// Every listed session head, with its machine.
    fn heads(&self) -> impl Iterator<Item = (&'a Machine, &'a SessionHead)> + use<'a> {
        let listed = keys(self.machines);
        self.machines.iter().flat_map(move |machine| {
            let listed = listed.clone();
            machine
                .sessions
                .iter()
                .filter(move |head| listed.contains(&key(machine, head)))
                .map(move |head| (machine, head))
        })
    }

    fn task(&self, machine: &Machine, head: &SessionHead) -> Task {
        let key = key(machine, head);
        let session = self.sessions.get(&key);
        let mut children: Vec<Task> = self
            .children(machine, head)
            .map(|(machine, child)| self.task(machine, child))
            .collect();
        children.sort_by(|a, b| a.key.session_id.cmp(&b.key.session_id));
        let project = self
            .project_of(machine, head)
            .map(|id| self.project_name(&id));
        let waiting = self.waiting(&key, head);
        Task {
            title: self.title(head, session),
            status: head.status,
            waiting,
            activity: session.map(activity).unwrap_or_default(),
            project,
            origin: self
                .origin(machine, head)
                .map(|(_, origin)| crate::bots::origin_line(&origin)),
            branch: session.map(|s| s.branch.clone()).unwrap_or_default(),
            machine: self.place(machine, head),
            summary: head.summary.clone(),
            at: session.and_then(|session| session.last_at),
            created: created(&key.session_id),
            children,
            key,
        }
    }

    /// The listed parent of a child session, with the machine that lists it: the child's own
    /// machine's, or another's when the parent runs on another machine.
    fn parent(
        &self,
        machine: &Machine,
        head: &SessionHead,
    ) -> Option<(&'a Machine, &'a SessionHead)> {
        let parent = head.parent.as_ref()?;
        let host = head
            .parent_host
            .as_ref()
            .unwrap_or_else(|| runs_on(machine, head));
        self.heads().find(|(other_machine, other)| {
            other.session_id == *parent && runs_on(other_machine, other) == host
        })
    }

    /// The listed copy of `wanted`'s parent, wherever it runs; `None` for a session that is no
    /// child, or whose parent is not listed.
    pub fn parent_of(&self, wanted: &SessionKey) -> Option<SessionKey> {
        let (machine, head) = self
            .heads()
            .find(|(machine, head)| key(machine, head) == *wanted)?;
        self.parent(machine, head)
            .map(|(machine, head)| key(machine, head))
    }

    /// The listed children of a session, wherever they run.
    fn children<'s>(
        &'s self,
        machine: &'s Machine,
        head: &'s SessionHead,
    ) -> impl Iterator<Item = (&'a Machine, &'a SessionHead)> + 's {
        let host = runs_on(machine, head);
        self.heads().filter(move |(child_machine, child)| {
            child.parent.as_ref() == Some(&head.session_id)
                && child
                    .parent_host
                    .as_ref()
                    .unwrap_or_else(|| runs_on(child_machine, child))
                    == host
        })
    }

    fn waiting(&self, key: &SessionKey, head: &SessionHead) -> bool {
        head.status == SessionStatus::NeedsYou
            || self.sessions.get(key).is_some_and(|session| {
                session.approvals.iter().any(|a| a.to_user())
                    || session.questions.iter().any(|q| q.to_user())
            })
    }

    /// Whether a session is listed in `section`. A bot's conversations are kept out of the
    /// projects and the chats; one waiting for the user still reaches the Board. A scheduled
    /// job's runs are listed nowhere while none of their tree waits for the user.
    fn in_section(&self, machine: &Machine, head: &SessionHead, section: &Section) -> bool {
        if self.hidden_run(machine, head) {
            return false;
        }
        let origin = self.origin(machine, head);
        match section {
            Section::Board if origin.is_some() => {
                let (machine, top) = self.top(machine, head);
                self.tree_waits(machine, top)
            }
            Section::Board => !head.chat,
            _ if origin.is_some() => match (section, origin) {
                (Section::Bots(None), _) => true,
                (Section::Bots(Some((host_id, bot_id))), Some((host, origin))) => {
                    host == *host_id && origin.bot_id == *bot_id
                }
                _ => false,
            },
            Section::Chats => head.chat,
            Section::Project(id) => self.project_of(machine, head).as_ref() == Some(id),
            Section::Bots(_)
            | Section::Hub
            | Section::Integrations
            | Section::Skills
            | Section::Tasks => false,
        }
    }

    /// The top of a session's task tree, with the machine that lists it.
    fn top<'m>(&self, machine: &'m Machine, head: &'m SessionHead) -> (&'m Machine, &'m SessionHead)
    where
        'a: 'm,
    {
        let mut top = (machine, head);
        let mut seen = HashSet::from([key(machine, head)]);
        while let Some(parent) = self.parent(top.0, top.1)
            && seen.insert(key(parent.0, parent.1))
        {
            top = parent;
        }
        top
    }

    /// The bot that started a session's task tree, with the machine that holds the bot: a
    /// child has the origin of its tree's top.
    fn origin(&self, machine: &Machine, head: &SessionHead) -> Option<(HostId, SessionOrigin)> {
        let (machine, top) = self.top(machine, head);
        let origin = top.origin.clone()?;
        Some((runs_on(machine, top).clone(), origin))
    }

    /// Whether a session belongs to a scheduled job's run that waits for no one: the job's
    /// run history opens it instead. A child follows its tree's top.
    fn hidden_run(&self, machine: &Machine, head: &SessionHead) -> bool {
        let (machine, top) = self.top(machine, head);
        top.schedule_run.is_some() && !self.tree_waits(machine, top)
    }

    /// Whether a session of the task tree under `head` waits for the user.
    fn tree_waits(&self, machine: &Machine, head: &SessionHead) -> bool {
        self.waiting(&key(machine, head), head)
            || self
                .children(machine, head)
                .any(|(machine, child)| self.tree_waits(machine, child))
    }

    /// A session's title: its own, else its task's, else its id's tail.
    fn title(&self, head: &SessionHead, session: Option<&Session>) -> String {
        head.title
            .clone()
            .or_else(|| head.task.clone())
            .or_else(|| session.and_then(|s| s.task.clone()))
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| {
                let id = head.session_id.as_str();
                format!("Session {}", &id[id.len().saturating_sub(6)..])
            })
    }

    /// The machine a session runs on: a hub's sessions run on one of its hosts.
    fn place(&self, machine: &Machine, head: &SessionHead) -> String {
        head.host_id
            .as_ref()
            .and_then(|host| machine.hosts.iter().find(|h| h.host_id == *host))
            .map_or_else(|| machine.name.clone(), |host| host.host_name.clone())
    }

    fn project_of(&self, machine: &Machine, head: &SessionHead) -> Option<ProjectId> {
        if let Some(id) = &head.project_id {
            return Some(id.clone());
        }
        // A child works in its parent's project.
        let (_, parent) = self.parent(machine, head)?;
        parent.project_id.clone()
    }

    fn project_name(&self, id: &ProjectId) -> String {
        self.machines
            .iter()
            .flat_map(|machine| &machine.projects)
            .find(|project| project.project_id == *id)
            .map_or_else(|| id.to_string(), |project| project.name.clone())
    }
}

/// `tasks` newest first by `at`; ties, and tasks without one, newest created first: session
/// ids are ULIDs, which sort by creation time.
fn newest(tasks: &mut [Task], at: impl Fn(&Task) -> Option<Timestamp>) {
    tasks.sort_by(|a, b| {
        at(b).cmp(&at(a)).then_with(|| {
            (&b.key.session_id, &b.key.host_id).cmp(&(&a.key.session_id, &a.key.host_id))
        })
    });
}

fn matches(task: &Task, query: &str) -> bool {
    [
        task.title.as_str(),
        task.branch.as_str(),
        task.machine.as_str(),
        task.project.as_deref().unwrap_or_default(),
        task.origin.as_deref().unwrap_or_default(),
    ]
    .iter()
    .any(|text| text.to_lowercase().contains(query))
        || task.children.iter().any(|child| matches(child, query))
}

/// What a session is doing, or last did, in a line: the request waiting, else its latest
/// item: a tool it called, what it said, or the prompt it was given.
pub fn activity(session: &Session) -> String {
    if let Some(approval) = session.approvals.first() {
        return first_line(&approval.summary).to_owned();
    }
    if let Some(question) = session.questions.first() {
        return first_line(&question.text).to_owned();
    }
    let streaming = session.streaming.iter().rev().map(|item| &item.body);
    let done = session
        .entries
        .iter()
        .rev()
        .filter_map(|entry| match entry {
            Entry::Item(item) => Some(&item.body),
            _ => None,
        });
    for body in streaming.chain(done) {
        let line = match body {
            ItemBody::AssistantMessage { text } | ItemBody::UserMessage { text, .. } => {
                first_line(text.trim()).to_owned()
            }
            ItemBody::ToolCall { name, input } => {
                let (label, target) = crate::tools::summary(name, input, None, &session.worktree);
                match (label.is_empty(), target.is_empty()) {
                    (true, true) => name.clone(),
                    (true, false) => target,
                    (false, true) => label,
                    (false, false) => format!("{label} {target}"),
                }
            }
            ItemBody::Reasoning { .. } | ItemBody::ToolResult { .. } | ItemBody::Unknown => {
                continue;
            }
        };
        if !line.is_empty() {
            return line;
        }
    }
    String::new()
}

#[cfg(test)]
pub mod tests {
    use herder_protocol::{
        AccountId, CiStatus, Event, EventBody, Mergeable, PermissionMode, PrState, Project,
        Provider, PullRequest, ReviewStatus, Role, Route,
    };

    use super::*;
    use herder_client_core::SessionUpdate;

    pub fn head(id: &str, project: Option<&str>) -> SessionHead {
        SessionHead {
            session_id: SessionId::new(id),
            host_id: None,
            head_seq: 0,
            status: SessionStatus::Idle,
            parent: None,
            parent_host: None,
            task: None,
            title: Some(format!("Title of {id}")),
            summary: None,
            project_id: project.map(ProjectId::new),
            chat: false,
            account_id: AccountId::new("claude-main"),
            children_need_you: 0,
            queue: Vec::new(),
            threads: Vec::new(),
            origin: None,
            personal_agent: None,
            schedule_run: None,
        }
    }

    pub fn project(id: &str, name: &str) -> Project {
        serde_json::from_value(serde_json::json!({
            "project_id": id,
            "name": name,
            "paths": [format!("/home/dev/src/{name}")],
        }))
        .expect("a project")
    }

    pub fn machine(host: &str, name: &str, sessions: Vec<SessionHead>) -> Machine {
        Machine {
            host_id: HostId::new(host),
            name: name.to_owned(),
            addresses: vec!["127.0.0.1:7447".to_owned()],
            address: None,
            fingerprint: "ab".repeat(32),
            connection: ConnectionState::Connected,
            quality: Default::default(),
            role: Some(Role::Owner),
            user_id: None,
            person_id: None,
            herder_version: None,
            sessions,
            hosts: Vec::new(),
            projects: Vec::new(),
            accounts: Vec::new(),
            failover: Default::default(),
            providers: Vec::new(),
            needs: Vec::new(),
            terminals: Vec::new(),
            resources: None,
            session_usage: Default::default(),
            hub: None,
            skills: None,
            session_skills: Default::default(),
            update: None,
            approvals: Vec::new(),
            placements: Vec::new(),
            address_headers: Default::default(),
            pinned_address: None,
            disabled_addresses: Vec::new(),
            front_doors: Vec::new(),
        }
    }

    pub fn update(session: &str, bodies: Vec<EventBody>) -> SessionUpdate {
        SessionUpdate {
            events: bodies
                .into_iter()
                .zip(1..)
                .map(|(body, seq)| Event {
                    session_id: SessionId::new(session),
                    seq,
                    at: Timestamp::from_second(1_000 + seq.cast_signed()).expect("a time"),
                    by: None,
                    body,
                })
                .collect(),
            streaming: Vec::new(),
        }
    }

    pub fn created(repo: &str, branch: &str) -> EventBody {
        EventBody::SessionCreated {
            repo: repo.to_owned(),
            worktree: format!("/srv/worktrees/{branch}"),
            branch: Some(branch.to_owned()),
            provider: Provider::Claude,
            account_id: AccountId::new("claude-main"),
            model: "claude-opus".to_owned(),
            permission_mode: PermissionMode::Ask,
            parent: None,
            parent_host: None,
            task: None,
            failover_pin: None,
            chat: false,
            origin: None,
            personal_agent: None,
            schedule_run: None,
        }
    }

    pub fn pr(number: u64, state: PrState, ci: CiStatus) -> PullRequest {
        PullRequest {
            number,
            url: format!("https://github.com/org/app/pull/{number}"),
            title: format!("PR {number}"),
            head_branch: None,
            head_sha: None,
            unresolved_threads: None,
            state,
            ci,
            review: ReviewStatus::None,
            mergeable: Mergeable::Clean,
        }
    }

    pub fn key(host: &str, session: &str) -> SessionKey {
        SessionKey {
            host_id: HostId::new(host),
            session_id: SessionId::new(session),
        }
    }

    pub fn approval(id: &str, summary: &str) -> EventBody {
        EventBody::ApprovalRequested {
            approval_id: ApprovalId::new(id),
            turn_id: herder_protocol::TurnId::new("t1"),
            tool_call_id: herder_protocol::ItemId::new("c1"),
            summary: summary.to_owned(),
            routed_to: Route::User,
            reason: None,
            secret: None,
            secret_request: None,
        }
    }

    /// `box` with a task tree in `api` and a chat; `nas` with an archived `api` session; and
    /// a hub that keeps a copy of `box`'s sessions.
    pub fn fleet() -> (Vec<Machine>, HashMap<SessionKey, Session>) {
        let child = SessionHead {
            parent: Some(SessionId::new("s1")),
            task: Some("write the tests".to_owned()),
            title: None,
            status: SessionStatus::Running,
            ..head("s2", Some("p-api"))
        };
        let chat = SessionHead {
            chat: true,
            ..head("s3", None)
        };
        let mut boxed = machine("h1", "box", vec![head("s1", Some("p-api")), child, chat]);
        boxed.projects = vec![project("p-api", "api")];
        let archived = SessionHead {
            status: SessionStatus::Archived,
            ..head("s4", Some("p-api"))
        };
        let mut nas = machine("h2", "nas", vec![archived]);
        nas.projects = vec![project("p-api", "api"), project("p-web", "web")];
        let mut hub = machine(
            "v1",
            "hub",
            vec![SessionHead {
                host_id: Some(HostId::new("h1")),
                ..head("s1", Some("p-api"))
            }],
        );
        hub.hosts = vec![
            serde_json::from_value(serde_json::json!({
                "host_id": "h1", "host_name": "box", "online": true,
                "last_seen": "2026-01-01T00:00:00Z",
            }))
            .expect("a host"),
        ];
        let mut sessions = HashMap::new();
        let mut s1 = Session::default();
        s1.apply(&update(
            "s1",
            vec![
                created("/src/api", "herder/api"),
                approval("a1", "Run cargo test"),
            ],
        ));
        sessions.insert(key("h1", "s1"), s1);
        let mut s4 = Session::default();
        s4.apply(&update("s4", vec![created("/src/api", "herder/old")]));
        sessions.insert(key("h2", "s4"), s4);
        (vec![boxed, nas, hub], sessions)
    }

    fn titles(view: &View) -> Vec<String> {
        view.days
            .iter()
            .flat_map(|(_, tasks)| tasks.iter().map(|task| task.title.clone()))
            .collect()
    }

    #[test]
    fn a_scheduled_run_is_listed_only_while_its_tree_waits_for_the_user() {
        let run = SessionHead {
            title: Some("Nightly herder improvements".to_owned()),
            status: SessionStatus::Running,
            schedule_run: Some(herder_protocol::RunRef {
                schedule_id: herder_protocol::ScheduleId::new("nightly"),
                run_id: herder_protocol::RunId::new("run-1"),
            }),
            ..head("r1", Some("p-api"))
        };
        let child = SessionHead {
            parent: Some(SessionId::new("r1")),
            task: Some("check the docs".to_owned()),
            title: None,
            status: SessionStatus::Running,
            ..head("r2", Some("p-api"))
        };
        let mut boxed = machine("h1", "box", vec![head("s1", Some("p-api")), run, child]);
        boxed.projects = vec![project("p-api", "api")];
        let mut machines = vec![boxed];
        let mut sessions = HashMap::new();
        let mut waiting = Session::default();
        waiting.apply(&update("r2", vec![approval("a1", "Push the branch")]));
        let listed = |machines: &[Machine], sessions: &HashMap<SessionKey, Session>| {
            let lists = Lists { machines, sessions };
            let sections = [Section::Board, Section::Project(ProjectId::new("p-api"))];
            let titles = sections.map(|section| {
                titles(&lists.view(&section, "", Sort::Recent, |_| "Today".to_owned()))
            });
            let running = lists.projects()[0].running;
            (titles, running)
        };

        // Running, it is reached from its job, not the lists, and its child with it.
        let (titles, running) = listed(&machines, &sessions);
        assert_eq!(titles, [["Title of s1"], ["Title of s1"]]);
        assert_eq!(running, 0, "nor does it count in its project");

        // Its child asks the user something: the run is listed, the child under it.
        sessions.insert(key("h1", "r2"), waiting);
        let (titles, _) = listed(&machines, &sessions);
        assert_eq!(titles[0], ["Title of s1", "Nightly herder improvements"]);
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let view = lists.view(&Section::Board, "", Sort::Name, |_| "Today".to_owned());
        assert_eq!(view.days[0].1[0].children[0].title, "check the docs");
        assert_eq!(view.requests.len(), 1, "and its request reaches the user");

        // Answered, and the run itself needing the user, it stays listed until it is not.
        sessions.clear();
        machines[0].sessions[1].status = SessionStatus::NeedsYou;
        let (titles, _) = listed(&machines, &sessions);
        assert_eq!(titles[1].len(), 2);
        machines[0].sessions[1].status = SessionStatus::Idle;
        let (titles, _) = listed(&machines, &sessions);
        assert_eq!(titles[1], ["Title of s1"]);
    }

    #[test]
    fn a_hubs_copy_of_a_paired_machines_session_is_not_followed() {
        let (machines, _) = fleet();
        let listed = keys(&machines);
        assert!(listed.contains(&key("h1", "s1")));
        assert!(!listed.contains(&key("v1", "s1")));
        assert_eq!(listed.len(), 4);
    }

    #[test]
    fn the_board_lists_task_trees_with_their_agents_and_archived_last() {
        let (machines, sessions) = fleet();
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let view = lists.view(&Section::Board, "", Sort::Recent, |_| "Today".to_owned());
        assert_eq!(titles(&view), ["Title of s1"]);
        let task = &view.days[0].1[0];
        assert_eq!(task.children.len(), 1);
        assert_eq!(task.children[0].title, "write the tests");
        assert_eq!(task.children_state(), Some("Running"));
        assert_eq!(task.branch, "herder/api");
        assert_eq!(task.project.as_deref(), Some("api"));
        assert!(task.waiting);
        assert_eq!(task.activity, "Run cargo test");
        assert_eq!(view.archived.len(), 1);
        assert_eq!(view.archived[0].machine, "nas");
    }

    /// A session `bot` started for `by` in `place`.
    pub fn bot_head(
        id: &str,
        bot: &str,
        by: &str,
        place: herder_protocol::BotPlace,
    ) -> SessionHead {
        SessionHead {
            origin: Some(SessionOrigin {
                bot_id: BotId::new(bot),
                kind: herder_protocol::BotKind::Slack,
                by: by.to_owned(),
                place,
            }),
            ..head(id, Some("p-api"))
        }
    }

    #[test]
    fn a_bots_conversations_list_under_it_and_reach_the_board_only_waiting() {
        let (mut machines, mut sessions) = fleet();
        let child = SessionHead {
            parent: Some(SessionId::new("b2")),
            ..head("b3", Some("p-api"))
        };
        machines[0].sessions.extend([
            bot_head("b1", "trash-can", "Kim", herder_protocol::BotPlace::Direct),
            bot_head(
                "b2",
                "acme-ops",
                "Sam",
                herder_protocol::BotPlace::Channel {
                    name: "ops".to_owned(),
                },
            ),
            child,
        ]);
        // The child of acme-ops' conversation waits.
        let mut b3 = Session::default();
        b3.apply(&update("b3", vec![approval("a9", "Run kubectl")]));
        sessions.insert(key("h1", "b3"), b3);
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let names = |_: &HostId, bot: &BotId| format!("bot {bot}");
        let bots = lists.bot_view(&Section::Bots(None), "", names);
        let headings: Vec<&str> = bots.days.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(headings, ["bot acme-ops  1", "bot trash-can  1"]);
        assert_eq!(bots.days[0].1[0].origin.as_deref(), Some("Sam · #ops"));
        assert_eq!(bots.days[0].1[0].children.len(), 1);
        assert!(bots.requests.is_empty());
        let one = lists.bot_view(
            &Section::Bots(Some((HostId::new("h1"), BotId::new("trash-can")))),
            "",
            names,
        );
        assert_eq!(titles(&one), ["Title of b1"]);
        assert!(
            lists
                .bot_view(&Section::Bots(None), "nothing", names)
                .days
                .is_empty()
        );
        // Kept out of the project; the waiting one reaches the Board.
        let api = lists.view(
            &Section::Project(ProjectId::new("p-api")),
            "",
            Sort::default(),
            |_| "Today".to_owned(),
        );
        assert!(!titles(&api).contains(&"Title of b1".to_owned()));
        let board = lists.view(&Section::Board, "", Sort::default(), |_| "Today".to_owned());
        assert!(titles(&board).contains(&"Title of b2".to_owned()));
        assert!(!titles(&board).contains(&"Title of b1".to_owned()));
        let sidebar = lists.bots();
        assert_eq!(sidebar.len(), 2);
        assert_eq!(
            (sidebar[0].bot_id.as_str(), sidebar[0].waiting),
            ("acme-ops", 1)
        );
    }

    #[test]
    fn a_child_on_another_machine_lists_under_its_parent() {
        let (mut machines, sessions) = fleet();
        // box's s1 spawned s5 on nas, and s6 on a machine only the hub reaches; neither
        // child's machine lists a project for it yet.
        let remote = |id: &str| SessionHead {
            parent: Some(SessionId::new("s1")),
            parent_host: Some(HostId::new("h1")),
            ..head(id, None)
        };
        machines[1].sessions.push(remote("s5"));
        machines[2].sessions.push(SessionHead {
            host_id: Some(HostId::new("h3")),
            ..remote("s6")
        });
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let api = lists.view(
            &Section::Project(ProjectId::new("p-api")),
            "",
            Sort::default(),
            |_| "Today".to_owned(),
        );
        let s1 = api
            .days
            .iter()
            .flat_map(|(_, tasks)| tasks)
            .find(|task| task.key == key("h1", "s1"))
            .expect("s1 listed");
        let children: Vec<_> = s1.children.iter().map(|c| c.key.clone()).collect();
        assert_eq!(
            children,
            [key("h1", "s2"), key("h2", "s5"), key("v1", "s6")]
        );
        let board = lists.view(&Section::Board, "", Sort::default(), |_| "Today".to_owned());
        assert!(!titles(&board).contains(&"Title of s5".to_owned()));
        assert!(!titles(&board).contains(&"Title of s6".to_owned()));
        assert_eq!(lists.parent_of(&key("h2", "s5")), Some(key("h1", "s1")));
        assert_eq!(lists.parent_of(&key("v1", "s6")), Some(key("h1", "s1")));
    }

    #[test]
    fn chats_and_projects_list_their_own_sessions() {
        let (machines, sessions) = fleet();
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let chats = lists.view(&Section::Chats, "", Sort::Recent, |_| "Today".to_owned());
        assert_eq!(titles(&chats), ["Title of s3"]);
        let web = lists.view(
            &Section::Project(ProjectId::new("p-web")),
            "",
            Sort::Recent,
            |_| "Today".to_owned(),
        );
        assert!(web.days.is_empty() && web.archived.is_empty());
        let projects = lists.projects();
        let names: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["api", "web"]);
        assert_eq!((projects[0].waiting, projects[0].running), (1, 1));
    }

    #[test]
    fn requests_wait_on_the_user_and_the_search_filters_tasks() {
        let (machines, sessions) = fleet();
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let requests = lists.requests(&Section::Board);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].machine, "box");
        assert!(matches!(
            &requests[0].kind,
            RequestKind::Approval { summary, .. } if summary == "Run cargo test"
        ));
        assert_eq!(lists.counts(&Section::Board), (1, 1));
        // A child's title finds its tree.
        let found = lists.view(&Section::Board, "TESTS", Sort::Recent, |_| {
            "Today".to_owned()
        });
        assert_eq!(titles(&found), ["Title of s1"]);
        let none = lists.view(&Section::Board, "nothing", Sort::Recent, |_| {
            "Today".to_owned()
        });
        assert!(titles(&none).is_empty());
        assert!(none.requests.is_empty());
    }

    #[test]
    fn a_command_wraps_only_at_its_spaces() {
        assert_eq!(unbroken("cd ~/a"), "cd \u{2060}~\u{2060}\u{2060}/\u{2060}a");
        assert_eq!(unbroken("git push").replace('\u{2060}', ""), "git push");
    }

    #[test]
    fn a_request_card_says_what_it_asks() {
        let approval = |summary: &str, secret: bool| RequestKind::Approval {
            id: ApprovalId::new("a"),
            summary: summary.to_owned(),
            secret,
        };
        assert_eq!(
            request_ask(&approval("Bash: cargo test -p herder", false)),
            (
                "Allow Bash?".to_owned(),
                Some("cargo test -p herder".to_owned())
            )
        );
        assert_eq!(
            request_ask(&approval("cargo test --workspace", false)),
            (
                "Allow this?".to_owned(),
                Some("cargo test --workspace".to_owned())
            )
        );
        assert_eq!(
            request_ask(&approval("Store ~/key.p8 as KEY", true)).0,
            "Store a secret?"
        );
        let question = RequestKind::Question {
            id: QuestionId::new("q"),
            text: "Which?".to_owned(),
            choices: Vec::new(),
            multi_select: false,
        };
        assert_eq!(request_ask(&question), ("Question".to_owned(), None));
    }

    #[test]
    fn ages_and_the_fleet_status_read_short() {
        let at = |s| Timestamp::from_second(s).expect("a time");
        assert_eq!(age(at(0), at(30)), "now");
        assert_eq!(age(at(0), at(125)), "2m");
        assert_eq!(age(at(0), at(7200)), "2h");
        assert_eq!(age(at(0), at(3 * 86_400)), "3d");
        let (mut machines, _) = fleet();
        assert_eq!(fleet_status(&machines), "All 3 machines connected");
        machines[1].connection = ConnectionState::Disconnected {
            error: "refused".to_owned(),
        };
        assert_eq!(fleet_status(&machines), "2 of 3 machines connected");
        assert_eq!(fleet_status(&[]), "No machines yet");
    }

    #[test]
    fn activity_names_the_latest_tool_or_reply() {
        let mut session = Session::default();
        session.apply(&update(
            "s1",
            vec![
                created("/src/api", "herder/api"),
                crate::session::tests::item(
                    "c1",
                    ItemBody::ToolCall {
                        name: "Read".to_owned(),
                        input: serde_json::json!({"file_path": "/srv/worktrees/herder/api/src/lib.rs"}),
                    },
                ),
            ],
        ));
        assert_eq!(activity(&session), "Read src/lib.rs");
        session.apply(&update(
            "s1",
            vec![crate::session::tests::item(
                "m1",
                ItemBody::AssistantMessage {
                    text: "Done. The tests pass.\nMore.".to_owned(),
                },
            )],
        ));
        assert_eq!(activity(&session), "Done. The tests pass.");
        let _ = pr(1, PrState::Open, CiStatus::Passing);
    }

    #[test]
    fn a_ulid_says_when_its_session_was_created() {
        let at = super::created(&SessionId::new("01ARZ3NDEKTSV4RRFFQ69G5FAV")).expect("a ULID");
        assert_eq!(at.as_millisecond(), 1_469_922_850_259);
        assert_eq!(super::created(&SessionId::new("s1")), None);
    }

    #[test]
    fn each_sort_makes_its_sections() {
        let (mut machines, sessions) = fleet();
        let older = SessionHead {
            chat: true,
            title: Some("Alpha".to_owned()),
            ..head("01ARZ3NDEKTSV4RRFFQ69G5FAV", None)
        };
        let newer = SessionHead {
            chat: true,
            title: Some("Zulu".to_owned()),
            ..head("01JARZ3NDEKTSV4RRFFQ69G5FA", None)
        };
        machines[0].sessions.extend([older, newer]);
        let lists = Lists {
            machines: &machines,
            sessions: &sessions,
        };
        let day = |at: Timestamp| at.as_second().to_string();
        let created = lists.view(&Section::Chats, "", Sort::Created, day);
        // Newest created first, a section a day; one without a ULID is Earlier.
        let headings: Vec<&str> = created.days.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(headings.len(), 3, "{headings:?}");
        assert_eq!(created.days[0].1[0].title, "Zulu");
        assert_eq!(created.days[2].0, "Earlier");
        let named = lists.view(&Section::Chats, "", Sort::Name, day);
        assert_eq!(named.days.len(), 1);
        assert_eq!(named.days[0].0, "");
        let titles: Vec<&str> = named.days[0].1.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Alpha", "Title of s3", "Zulu"]);
        let projects = lists.view(&Section::Board, "", Sort::Project, day);
        let headings: Vec<&str> = projects.days.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(headings, ["api"]);
        assert_eq!(Sort::named("Name"), Some(Sort::Name));
        assert_eq!(Sort::default(), Sort::Created);
    }

    #[test]
    fn stalled_work_names_offline_machines_with_open_work() {
        let (mut machines, _) = fleet();
        assert_eq!(stalled_line(&machines), None);
        let offline = ConnectionState::Disconnected {
            error: "gone".to_owned(),
        };
        machines[0].connection = offline.clone();
        // box runs s2.
        assert_eq!(
            stalled_line(&machines).as_deref(),
            Some("box is offline · 1 session waits on it")
        );
        machines[0].sessions[0].status = SessionStatus::NeedsYou;
        assert_eq!(
            stalled_line(&machines).as_deref(),
            Some("box is offline · 2 sessions wait on it")
        );
        // nas has only an archived session; a hub says nothing.
        machines[1].connection = offline.clone();
        machines[2].connection = offline.clone();
        machines[2].sessions[0].status = SessionStatus::Running;
        assert_eq!(
            stalled_line(&machines).as_deref(),
            Some("box is offline · 2 sessions wait on it")
        );
        machines[1].sessions[0].status = SessionStatus::Running;
        assert_eq!(
            stalled_line(&machines).as_deref(),
            Some("2 machines are offline · 3 sessions wait on them")
        );
    }
}
