//! Fake client-core state for tests: machines, sessions and their events as plain values.

use herder_client_core::{ConnectionState, Machine, SessionUpdate};
use herder_protocol::{
    AccountId, CiStatus, Event, EventBody, FleetHost, HostId, Item, ItemBody, ItemId, Mergeable,
    PermissionMode, PrState, Provider, PullRequest, ReviewStatus, Role, SessionHead, SessionId,
    SessionStatus, Timestamp, TurnId,
};

use crate::app::{App, Msg};
use crate::session::SessionKey;

/// A session as its daemon lists it: idle on `claude-main`, top-level.
pub fn head(id: &str, project: Option<&str>) -> SessionHead {
    SessionHead {
        session_id: SessionId::new(id),
        host_id: None,
        head_seq: 0,
        status: SessionStatus::Idle,
        parent: None,
        parent_host: None,
        task: None,
        title: None,
        summary: None,
        project_id: project.map(herder_protocol::ProjectId::new),
        account_id: AccountId::new("claude-main"),
        children_need_you: 0,
        queue: Vec::new(),
        threads: Vec::new(),
        chat: false,
        origin: None,
        personal_agent: None,
        schedule_run: None,
    }
}

pub fn machine(host: &str, name: &str, sessions: &[&str]) -> Machine {
    Machine {
        host_id: HostId::new(host),
        name: name.to_owned(),
        addresses: vec!["127.0.0.1:7447".to_owned()],
        address: None,
        fingerprint: "ab".repeat(32),
        connection: ConnectionState::Connected,
        quality: Default::default(),
        role: Some(Role::Owner),
        herder_version: Some("0.14.0".to_owned()),
        user_id: None,
        person_id: None,
        sessions: sessions.iter().map(|id| head(id, None)).collect(),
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

pub fn key(host: &str, session: &str) -> SessionKey {
    SessionKey {
        host_id: HostId::new(host),
        session_id: SessionId::new(session),
    }
}

pub fn created(branch: &str, parent: Option<&str>, task: Option<&str>) -> EventBody {
    created_in("/home/ann/src/app", branch, parent, task)
}

pub fn created_in(repo: &str, branch: &str, parent: Option<&str>, task: Option<&str>) -> EventBody {
    EventBody::SessionCreated {
        repo: repo.to_owned(),
        worktree: format!("/home/ann/.herder/worktrees/{branch}"),
        branch: Some(branch.to_owned()),
        provider: Provider::Claude,
        account_id: AccountId::new("claude-main"),
        model: "claude-opus".to_owned(),
        permission_mode: PermissionMode::Ask,
        parent: parent.map(SessionId::new),
        parent_host: None,
        task: task.map(str::to_owned),
        failover_pin: None,
        chat: false,
        origin: None,
        personal_agent: None,
        schedule_run: None,
    }
}

pub fn status(status: SessionStatus) -> EventBody {
    EventBody::SessionStatusChanged {
        status,
        retry_at: None,
    }
}

pub fn item(id: &str, body: ItemBody) -> Item {
    Item {
        agent_message: None,
        follow_up: None,
        parent_call_id: None,
        id: ItemId::new(id),
        turn_id: TurnId::new("turn-1"),
        body,
    }
}

pub fn added(id: &str, body: ItemBody) -> EventBody {
    EventBody::ItemAdded {
        item: item(id, body),
    }
}

pub fn assistant(text: &str) -> ItemBody {
    ItemBody::AssistantMessage {
        text: text.to_owned(),
    }
}

/// An update carrying `bodies` as events numbered from `first`.
pub fn update(
    session: &str,
    first: u64,
    bodies: Vec<EventBody>,
    streaming: Vec<Item>,
) -> SessionUpdate {
    SessionUpdate {
        events: bodies
            .into_iter()
            .zip(first..)
            .map(|(body, seq)| Event {
                session_id: SessionId::new(session),
                seq,
                at: Timestamp::UNIX_EPOCH,
                by: None,
                body,
            })
            .collect(),
        streaming,
    }
}

/// Folds `update` into `session`, and lists the session as its daemon then would: with the
/// status, parent, task and title its events give it, and in the project of its repo when it has
/// none yet, a local repository's as the daemon names it.
pub fn feed(app: &mut App, host: &str, session: &str, update: SessionUpdate) {
    let key = key(host, session);
    app.update(Msg::Session {
        key: key.clone(),
        update,
    });
    let Some(session) = app.sessions.get(&key) else {
        return;
    };
    let Some(head) = app
        .machines
        .iter_mut()
        .filter(|machine| machine.host_id == key.host_id)
        .flat_map(|machine| &mut machine.sessions)
        .find(|head| head.session_id == key.session_id)
    else {
        return;
    };
    head.status = session.status;
    head.parent.clone_from(&session.parent);
    head.task.clone_from(&session.task);
    head.title = session.title.as_ref().map(|(title, _)| title.clone());
    if head.project_id.is_none() && !head.chat && !session.repo.is_empty() {
        head.project_id = Some(herder_protocol::ProjectId::local(
            &key.host_id,
            &session.repo,
        ));
    }
}

/// Two machines, as the sidebar lists their sessions, every one loaded but `s9`:
/// on `laptop` (h1) the chats `c1` (idle) and `c2` (running), and `s1` (running) and `s2`
/// (archived) of `github.com/acme/app`; on `server` (h2) the chat `c3` (needs you), `s3`
/// (idle) of the same project with its child `s4` (running), `s5` (archived), whose project
/// the daemon dropped, and `s9`, listed archived but not loaded yet. The machines name the
/// project `app` and `acme-app`.
pub fn sidebar() -> App {
    let app_id = Some("github.com/acme/app");
    let mut machines = [machine("h1", "laptop", &[]), machine("h2", "server", &[])];
    for (at, id, project, chat) in [
        (0, "c1", None, true),
        (0, "c2", None, true),
        (0, "s1", app_id, false),
        (0, "s2", app_id, false),
        (1, "c3", None, true),
        (1, "s3", app_id, false),
        (1, "s4", app_id, false),
        (1, "s5", None, false),
        (1, "s9", app_id, false),
    ] {
        let mut head = head(id, project);
        head.chat = chat;
        machines[at].sessions.push(head);
    }
    let [mut laptop, mut server] = machines;
    server.sessions[4].status = SessionStatus::Archived;
    server.sessions[4].title = Some("Old cache experiment".to_owned());
    for (machine, name) in [(&mut laptop, "app"), (&mut server, "acme-app")] {
        machine.projects = vec![herder_protocol::Project {
            project_id: herder_protocol::ProjectId::new("github.com/acme/app"),
            name: name.to_owned(),
            paths: Vec::new(),
            remote: None,
            default_permission_mode: None,
            default_account: None,
            setup_command: None,
            icon: None,
            icon_uploaded: false,
            icon_background: None,
            private_artifacts: false,
        }];
    }
    let mut app = App {
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    app.update(Msg::Machines(vec![laptop, server]));
    // A chat runs in a scratch directory of its own, named like a session id.
    let chat = |title: &str| {
        let mut created = created_in("/home/ann/.herder/chats/3v0xcf8p", "", None, None);
        if let EventBody::SessionCreated { chat, branch, .. } = &mut created {
            *chat = true;
            *branch = None;
        }
        vec![
            created,
            EventBody::TitleChanged {
                title: title.to_owned(),
                source: herder_protocol::TitleSource::Auto,
            },
        ]
    };
    let mut c1 = chat("Image attachment and trimming");
    c1.push(status(SessionStatus::Idle));
    let mut c2 = chat("Server cost, power and noise");
    c2.push(status(SessionStatus::Running));
    let mut c3 = chat("DevOps Q3 plan");
    c3.push(status(SessionStatus::NeedsYou));
    let work = |repo: &str, branch: &str, parent: Option<&str>, state: SessionStatus| {
        let task = parent.map(|_| "test the cache");
        vec![created_in(repo, branch, parent, task), status(state)]
    };
    for (host, id, events) in [
        ("h1", "c1", c1),
        ("h1", "c2", c2),
        ("h2", "c3", c3),
        (
            "h1",
            "s1",
            work(
                "/home/ann/src/app",
                "herder/fix-login",
                None,
                SessionStatus::Running,
            ),
        ),
        (
            "h1",
            "s2",
            work(
                "/home/ann/src/app",
                "herder/old",
                None,
                SessionStatus::Archived,
            ),
        ),
        (
            "h2",
            "s3",
            work("/work/app", "herder/cache", None, SessionStatus::Idle),
        ),
        (
            "h2",
            "s4",
            work(
                "/work/app",
                "herder/cache-tests",
                Some("s3"),
                SessionStatus::Running,
            ),
        ),
        (
            "h2",
            "s5",
            work("/work/gone", "herder/gone", None, SessionStatus::Archived),
        ),
    ] {
        feed(&mut app, host, id, update(id, 1, events, Vec::new()));
    }
    // The daemon dropped `s5`'s project: no project, even with its repo known.
    app.machines[1].sessions[3].project_id = None;
    app
}

/// One machine with a task tree and a lone session, every session loaded:
/// `s1` (idle), `s2` (needs you, a primary) with children `s3` (running) and `s4` (error).
/// The list groups by machine; [`projects`] has the project grouping.
pub fn tree() -> App {
    let mut app = App {
        grouping: crate::projects::Grouping::Machines,
        // Times the screen shows are counted from a clock that stands still.
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    app.update(Msg::Machines(vec![machine(
        "h1",
        "box",
        &["s1", "s2", "s3", "s4"],
    )]));
    let sessions = [
        (
            "s1",
            created("herder/fix-login", None, None),
            SessionStatus::Idle,
        ),
        (
            "s2",
            created("herder/api", None, None),
            SessionStatus::NeedsYou,
        ),
        (
            "s3",
            created("herder/api-tests", Some("s2"), Some("write the tests")),
            SessionStatus::Running,
        ),
        (
            "s4",
            created("herder/api-docs", Some("s2"), Some("document it")),
            SessionStatus::Error,
        ),
    ];
    for (id, created, state) in sessions {
        feed(
            &mut app,
            "h1",
            id,
            update(id, 1, vec![created, status(state)], Vec::new()),
        );
    }
    app
}

/// A hub listing two hosts' sessions, every session loaded: `devbox`, online, runs `s1`
/// and `s3`; `laptop`, offline and last heard from 2h 5m ago, runs `s2`. The list groups by
/// machine.
pub fn hub() -> App {
    let mut app = App {
        grouping: crate::projects::Grouping::Machines,
        // Times the screen shows are counted from a clock that stands still.
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    let mut hub = machine("v", "hub", &[]);
    let seen = Timestamp::now() - std::time::Duration::from_secs(2 * 3600 + 5 * 60 + 30);
    hub.hosts = vec![
        FleetHost {
            addresses: Vec::new(),
            fingerprint: None,
            host_id: HostId::new("devbox"),
            host_name: "devbox".into(),
            online: true,
            last_seen: Timestamp::now(),
            usage: None,
            relay: false,
        },
        FleetHost {
            addresses: Vec::new(),
            fingerprint: None,
            host_id: HostId::new("laptop"),
            host_name: "laptop".into(),
            online: false,
            last_seen: seen,
            usage: None,
            relay: false,
        },
    ];
    hub.sessions = [("s1", "devbox"), ("s2", "laptop"), ("s3", "devbox")]
        .into_iter()
        .map(|(id, host)| SessionHead {
            host_id: Some(HostId::new(host)),
            ..head(id, Some("github.com/org/app"))
        })
        .collect();
    app.update(Msg::Machines(vec![hub]));
    for (id, branch) in [
        ("s1", "herder/login"),
        ("s2", "herder/docs"),
        ("s3", "herder/api"),
    ] {
        let bodies = vec![created(branch, None, None), status(SessionStatus::Idle)];
        feed(&mut app, "v", id, update(id, 1, bodies, Vec::new()));
    }
    app
}

/// `s2` of [`hub`] after `devbox` took it over and `laptop` came back: the hub lists it
/// on `devbox`, and `laptop`, paired too, lists its own copy `moved`. Both hosts are online.
pub fn moved() -> App {
    let mut app = hub();
    let mut hub = app.machines[0].clone();
    for host in &mut hub.hosts {
        host.online = true;
    }
    hub.sessions = vec![SessionHead {
        host_id: Some(HostId::new("devbox")),
        ..head("s2", Some("github.com/org/app"))
    }];
    let mut laptop = machine("laptop", "laptop", &["s2"]);
    laptop.sessions[0].status = SessionStatus::Moved;
    app.update(Msg::Machines(vec![hub, laptop]));
    let moved = vec![
        created("herder/docs", None, None),
        status(SessionStatus::Moved),
    ];
    feed(&mut app, "laptop", "s2", update("s2", 1, moved, Vec::new()));
    app
}

pub fn started(turn: &str) -> EventBody {
    EventBody::TurnStarted {
        turn_id: TurnId::new(turn),
    }
}

pub fn approval(id: &str, summary: &str) -> EventBody {
    EventBody::ApprovalRequested {
        approval_id: herder_protocol::ApprovalId::new(id),
        turn_id: TurnId::new("turn-1"),
        tool_call_id: ItemId::new("call-1"),
        summary: summary.to_owned(),
        routed_to: herder_protocol::Route::User,
        reason: None,
        secret: None,
        secret_request: None,
    }
}

pub fn question(id: &str, text: &str, choices: &[&str]) -> EventBody {
    EventBody::QuestionAsked {
        question_id: herder_protocol::QuestionId::new(id),
        turn_id: TurnId::new("turn-1"),
        text: text.to_owned(),
        choices: choices.iter().map(|c| (*c).to_owned()).collect(),
        multi_select: false,
        routed_to: herder_protocol::Route::User,
        reason: None,
    }
}

/// A question several of whose `choices` may be picked.
pub fn multi_select(id: &str, text: &str, choices: &[&str]) -> EventBody {
    let mut asked = question(id, text, choices);
    if let EventBody::QuestionAsked { multi_select, .. } = &mut asked {
        *multi_select = true;
    }
    asked
}

/// An account of `host`'s machine, for the new-session dialog.
pub fn account(id: &str, label: &str) -> herder_protocol::Account {
    herder_protocol::Account {
        config_dir: None,
        account_id: AccountId::new(id),
        provider: Provider::Claude,
        label: label.to_owned(),
        email: None,
        usage: Vec::new(),
        fallback: false,
        needs_login: None,
        endpoint: None,
        key_secret: None,
        hub_login: None,
        hub_proxy: false,
        provided_by_hub: None,
    }
}

/// An endpoint account of Claude's on `endpoint`: no login, so no email or usage.
pub fn endpoint_account(id: &str, label: &str, endpoint: &str) -> herder_protocol::Account {
    herder_protocol::Account {
        endpoint: Some(endpoint.to_owned()),
        ..account(id, label)
    }
}

/// An account on the hub's login `name`, as a host runs it: `vault-<pin>` through the proxy.
pub fn hub_login_account(pin: &str, name: &str, label: &str) -> herder_protocol::Account {
    herder_protocol::Account {
        hub_login: Some(name.to_owned()),
        hub_proxy: false,
        provided_by_hub: None,
        ..endpoint_account(&format!("vault-{pin}"), label, "https://cpa.lan:8317")
    }
}

/// Presses each character of `text`.
pub fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        let key = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        app.update(Msg::Key(key));
    }
}

/// Pull request `number` of `acme/app`, with no checks, reviews or mergeability yet.
pub fn pr(number: u64, title: &str, state: PrState) -> PullRequest {
    PullRequest {
        number,
        url: format!("https://github.com/acme/app/pull/{number}"),
        title: title.to_owned(),
        head_branch: Some(format!("fix-{number}")),
        head_sha: None,
        unresolved_threads: None,
        state,
        ci: CiStatus::None,
        review: ReviewStatus::None,
        mergeable: Mergeable::Unknown,
    }
}

/// [`tree`] with PRs: `s2` has #7 (open, passing, approved, clean) and #9 (a draft, checks
/// failing, conflicting); its child `s3` has #8 (merged).
pub fn with_prs() -> App {
    let mut app = tree();
    let mut seven = pr(7, "Add a health endpoint", PrState::Open);
    seven.ci = CiStatus::Passing;
    seven.review = ReviewStatus::Approved;
    seven.mergeable = Mergeable::Clean;
    let mut nine = pr(9, "Document the health endpoint", PrState::Draft);
    nine.ci = CiStatus::Failing;
    nine.review = ReviewStatus::Required;
    nine.mergeable = Mergeable::Conflicting;
    let mut eight = pr(8, "Test the health endpoint", PrState::Merged);
    eight.ci = CiStatus::Passing;
    for (session, pr) in [("s2", seven), ("s2", nine), ("s3", eight)] {
        feed(
            &mut app,
            "h1",
            session,
            update(session, 3, vec![EventBody::PrLinked { pr }], Vec::new()),
        );
    }
    app
}

/// `update` with every event recorded `secs` seconds after the epoch.
pub fn at(mut update: SessionUpdate, secs: i64) -> SessionUpdate {
    for event in &mut update.events {
        event.at = Timestamp::from_second(secs).unwrap();
    }
    update
}

/// An approval or question event put to the primary session first, as a child's are.
pub fn to_primary(mut body: EventBody) -> EventBody {
    match &mut body {
        EventBody::ApprovalRequested { routed_to, .. }
        | EventBody::QuestionAsked { routed_to, .. } => {
            *routed_to = herder_protocol::Route::Primary
        }
        _ => {}
    }
    body
}

/// [`tree`] with a child's question escalated to the user: `s3` asks "Which port?" of its
/// primary at 100 s, and `s2` escalates it with a note at 200 s. `s1` asks the user to approve
/// `cargo publish` at 150 s.
pub fn escalated() -> App {
    let mut app = tree();
    let asked = to_primary(question(
        "q1",
        "Which port should the server use?",
        &["8080", "3000"],
    ));
    feed(
        &mut app,
        "h1",
        "s3",
        at(update("s3", 3, vec![started("turn-1"), asked], vec![]), 100),
    );
    feed(
        &mut app,
        "h1",
        "s1",
        at(
            update(
                "s1",
                3,
                vec![started("turn-1"), approval("a1", "Bash: cargo publish")],
                vec![],
            ),
            150,
        ),
    );
    let escalation = EventBody::QuestionEscalated {
        question_id: herder_protocol::QuestionId::new("q1"),
        reason: herder_protocol::EscalationReason::MarkedByPrimary,
        note: Some("Production uses 8080 behind the proxy; your call.".to_owned()),
    };
    feed(
        &mut app,
        "h1",
        "s3",
        at(
            update(
                "s3",
                5,
                vec![escalation, status(SessionStatus::NeedsYou)],
                vec![],
            ),
            200,
        ),
    );
    app
}

/// Two machines with clones of `github.com/acme/app`, every session loaded, grouped by
/// project. `box` (h1) runs `s1` (idle) and `s3` (needs you) on its clone at
/// `/home/ann/src/app`, and `s2` (running) on `github.com/acme/docs`. `laptop` (h2) runs `s4`
/// (running) with its child `s6` on its clone at `/work/app`, and `s5` (idle) in
/// `/work/scratch`, which has no remote and which its daemon has not resolved yet. Each
/// machine has one account. `s3` has PR #7 and `s4` #12, both of `acme/app`; `s2` has #3.
pub fn projects() -> App {
    let app_id = Some("github.com/acme/app");
    let docs_id = Some("github.com/acme/docs");
    let sessions = [
        (
            "h1",
            "s1",
            app_id,
            "/home/ann/src/app",
            "herder/fix-login",
            None,
            SessionStatus::Idle,
        ),
        (
            "h1",
            "s2",
            docs_id,
            "/home/ann/src/docs",
            "herder/guide",
            None,
            SessionStatus::Running,
        ),
        (
            "h1",
            "s3",
            app_id,
            "/home/ann/src/app",
            "herder/api",
            None,
            SessionStatus::NeedsYou,
        ),
        (
            "h2",
            "s4",
            app_id,
            "/work/app",
            "herder/cache",
            None,
            SessionStatus::Running,
        ),
        (
            "h2",
            "s5",
            None,
            "/work/scratch",
            "herder/try",
            None,
            SessionStatus::Idle,
        ),
        (
            "h2",
            "s6",
            app_id,
            "/work/app",
            "herder/cache-tests",
            Some("s4"),
            SessionStatus::Running,
        ),
    ];
    let mut machines = vec![machine("h1", "box", &[]), machine("h2", "laptop", &[])];
    for machine in &mut machines {
        machine.accounts = vec![account("claude-main", "Main")];
        for (host, id, project, ..) in &sessions {
            if machine.host_id.as_str() == *host {
                machine.sessions.push(head(id, *project));
            }
        }
    }
    let mut app = App {
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    app.update(Msg::Machines(machines));
    for (host, id, _, repo, branch, parent, state) in sessions {
        let task = parent.map(|_| "test the cache");
        let created = created_in(repo, branch, parent, task);
        feed(
            &mut app,
            host,
            id,
            update(id, 1, vec![created, status(state)], Vec::new()),
        );
    }
    let mut seven = pr(7, "Add a health endpoint", PrState::Open);
    seven.ci = CiStatus::Passing;
    let mut twelve = pr(12, "Cache the health checks", PrState::Draft);
    twelve.ci = CiStatus::Pending;
    let mut three = pr(3, "Write the health guide", PrState::Open);
    three.url = "https://github.com/acme/docs/pull/3".to_owned();
    for (host, session, pr) in [
        ("h1", "s3", seven),
        ("h2", "s4", twelve),
        ("h1", "s2", three),
    ] {
        feed(
            &mut app,
            host,
            session,
            update(session, 3, vec![EventBody::PrLinked { pr }], Vec::new()),
        );
    }
    app
}

/// Host figures of a busy machine: `running_turns` of 4 turns, with the cap binding at 4.
pub fn host_resources(running_turns: u32) -> herder_protocol::HostResources {
    herder_protocol::HostResources {
        cpu_cores: 8,
        cpu_percent: 42.0,
        load_1m: 3.25,
        memory_total_bytes: 16 << 30,
        memory_available_bytes: 6 << 30,
        pressure: Some(herder_protocol::Pressure {
            cpu_some: 3.0,
            memory_some: 12.0,
            memory_full: 1.0,
            io_some: 0.5,
        }),
        running_turns,
        max_turns: 4,
        waiting_turns: u32::from(running_turns == 4),
        constraint: (running_turns == 4).then_some(herder_protocol::Constraint::MaxTurns),
    }
}

/// A session running 3 processes and a Compose project `app` of two containers.
pub fn session_usage() -> herder_protocol::SessionUsage {
    let container = |name: &str, image: &str, state| herder_protocol::Container {
        id: format!("id-{name}"),
        name: name.to_owned(),
        compose_project: Some("app".to_owned()),
        image: image.to_owned(),
        state,
    };
    herder_protocol::SessionUsage {
        cpu_percent: 12.0,
        memory_bytes: 768 << 20,
        processes: 3,
        containers: vec![
            container(
                "app-db-1",
                "postgres:16",
                herder_protocol::ContainerState::Running,
            ),
            container(
                "app-web-1",
                "node:22",
                herder_protocol::ContainerState::Exited,
            ),
        ],
    }
}

/// Gives machine `h1` of `app` `host` figures, and `s2` the [`session_usage`] if `busy`.
pub fn with_resources(app: &mut App, host: herder_protocol::HostResources, busy: bool) {
    let mut machines = app.machines.clone();
    machines[0].resources = Some(host);
    machines[0].session_usage.clear();
    if busy {
        machines[0]
            .session_usage
            .insert(SessionId::new("s2"), session_usage());
    }
    app.update(Msg::Machines(machines));
}

/// A tool call item `id` of `turn`.
fn call(id: &str, turn: &str, name: &str, input: serde_json::Value) -> EventBody {
    EventBody::ItemAdded {
        item: Item {
            agent_message: None,
            follow_up: None,
            parent_call_id: None,
            id: ItemId::new(id),
            turn_id: TurnId::new(turn),
            body: ItemBody::ToolCall {
                name: name.to_owned(),
                input,
            },
        },
    }
}

/// The result of the tool call `call`.
fn result(call: &str, turn: &str, output: &str) -> EventBody {
    EventBody::ItemAdded {
        item: Item {
            agent_message: None,
            follow_up: None,
            parent_call_id: None,
            id: ItemId::new(format!("{call}-result")),
            turn_id: TurnId::new(turn),
            body: ItemBody::ToolResult {
                call_id: ItemId::new(call),
                output: output.to_owned(),
                is_error: false,
            },
        },
    }
}

/// An item `id` of `turn`.
fn turn_item(id: &str, turn: &str, body: ItemBody) -> EventBody {
    EventBody::ItemAdded {
        item: Item {
            agent_message: None,
            follow_up: None,
            parent_call_id: None,
            id: ItemId::new(id),
            turn_id: TurnId::new(turn),
            body,
        },
    }
}

/// The worktree [`created`] gives `branch`.
fn worktree(branch: &str, path: &str) -> String {
    format!("/home/ann/.herder/worktrees/{branch}/{path}")
}

/// [`tree`] with `s2` open on the conversation of docs/tui-design.md §2.1: a finished turn
/// that read, searched, tested, edited and spawned `s3` for the tests, then a second turn
/// running for 1m 12s with its answer streaming. `claude-main` has used 38% of its five-hour
/// window. The clock stands at 272 s.
pub fn chat() -> App {
    use serde_json::json;
    let mut app = tree();
    let mut machines = app.machines.clone();
    machines[0].accounts = vec![herder_protocol::Account {
        usage: vec![
            herder_protocol::UsageWindow {
                window: "five_hour".to_owned(),
                used_percent: 38.0,
                resets_at: None,
            },
            herder_protocol::UsageWindow {
                window: "seven_day".to_owned(),
                used_percent: 12.0,
                resets_at: None,
            },
        ],
        ..account("claude-main", "claude-main")
    }];
    app.update(Msg::Machines(machines));
    let t1 = "turn-1";
    let steps: Vec<(i64, Vec<EventBody>)> = vec![
        (
            100,
            vec![
                EventBody::TurnStarted {
                    turn_id: TurnId::new(t1),
                },
                turn_item(
                    "u1",
                    t1,
                    ItemBody::UserMessage {
                        text: "Add a health endpoint and test it.".into(),
                        attachments: Vec::new(),
                    },
                ),
            ],
        ),
        (
            104,
            vec![turn_item(
                "r1",
                t1,
                ItemBody::Reasoning {
                    text: "Where the router lives: src/api.rs builds it with Router::new, \
                           so the route goes there.\nThen a test next to the others."
                        .into(),
                },
            )],
        ),
        (
            105,
            vec![
                call(
                    "c1",
                    t1,
                    "Read",
                    json!({"file_path": worktree("herder/api", "src/api.rs")}),
                ),
                result(
                    "c1",
                    t1,
                    "pub fn router() -> Router {\n    Router::new()\n}",
                ),
                call(
                    "c2",
                    t1,
                    "Grep",
                    json!({"pattern": "Router::new", "path": worktree("herder/api", "src")}),
                ),
                result(
                    "c2",
                    t1,
                    "Found 3 files\nsrc/api.rs\nsrc/main.rs\nsrc/test.rs",
                ),
            ],
        ),
        (
            110,
            vec![
                call(
                    "c3",
                    t1,
                    "Bash",
                    json!({"command": "cargo test --workspace"}),
                ),
                result(
                    "c3",
                    t1,
                    "running 12 tests\ntest health::ok ... ok\ntest health::version ... ok\n\
                     test api::router ... ok\ntest api::routes ... ok\ntest api::cors ... ok\n\
                     test db::pool ... ok\ntest db::migrate ... ok\ntest auth::login ... ok\n\
                     test auth::logout ... ok\ntest auth::refresh ... ok\ntest auth::expired ... ok\n\
                     \ntest result: ok. 12 passed; 0 failed",
                ),
            ],
        ),
        (
            115,
            vec![
                call(
                    "c4",
                    t1,
                    "Edit",
                    json!({
                        "file_path": worktree("herder/api", "src/api.rs"),
                        "old_string": "pub fn router() -> Router {\n    Router::new()\n        .route(\"/\", get(index))\n}\n",
                        "new_string": "pub fn router() -> Router {\n    Router::new()\n        .route(\"/\", get(index))\n        .route(\"/health\", get(health))\n}\n\n/// 200 with the build version, for load balancers.\nasync fn health() -> &'static str {\n    env!(\"CARGO_PKG_VERSION\")\n}\n",
                    }),
                ),
                result("c4", t1, "The file src/api.rs has been updated."),
                call(
                    "c5",
                    t1,
                    "TodoWrite",
                    json!({"todos": [
                        {"content": "Add GET /health", "status": "completed"},
                        {"content": "Test it", "status": "completed"},
                        {"content": "Write the docs page", "status": "in_progress"},
                        {"content": "Remove the old target", "status": "pending"},
                    ]}),
                ),
                result("c5", t1, "ok"),
            ],
        ),
        (
            120,
            vec![EventBody::ChildSpawned {
                child_session_id: SessionId::new("s3"),
                host_id: None,
                task: "write tests".into(),
            }],
        ),
        (
            172,
            vec![
                turn_item(
                    "a1",
                    t1,
                    assistant(
                        "I added `GET /health`; it returns **200** with the build version so \
                         load balancers can probe it.\n\n- one route in `src/api.rs`\n- one \
                         test, in a child session",
                    ),
                ),
                EventBody::TurnCompleted {
                    turn_id: TurnId::new(t1),
                    usage: None,
                },
            ],
        ),
        (
            200,
            vec![
                EventBody::TurnStarted {
                    turn_id: TurnId::new("turn-2"),
                },
                turn_item(
                    "u2",
                    "turn-2",
                    ItemBody::UserMessage {
                        text: "Good. Now remove the old target directory.".into(),
                        attachments: Vec::new(),
                    },
                ),
            ],
        ),
    ];
    for (seq, (secs, bodies)) in (3..).step_by(10).zip(steps) {
        feed(
            &mut app,
            "h1",
            "s2",
            at(update("s2", seq, bodies, Vec::new()), secs),
        );
    }
    let streaming = vec![Item {
        agent_message: None,
        follow_up: None,
        parent_call_id: None,
        id: ItemId::new("a2"),
        turn_id: TurnId::new("turn-2"),
        body: assistant("Removing the old target next: first I check that nothing"),
    }];
    feed(
        &mut app,
        "h1",
        "s2",
        update("s2", 200, Vec::new(), streaming),
    );
    // The child runs its tests.
    feed(
        &mut app,
        "h1",
        "s3",
        at(
            update(
                "s3",
                3,
                vec![
                    EventBody::TurnStarted {
                        turn_id: TurnId::new("turn-c"),
                    },
                    call(
                        "k1",
                        "turn-c",
                        "Bash",
                        json!({"command": "cargo test -p api health"}),
                    ),
                ],
                Vec::new(),
            ),
            130,
        ),
    );
    app.clock = Some(Timestamp::from_second(272).unwrap());
    app.choose_row(crate::app::Row::Session {
        key: key("h1", "s2"),
        depth: 0,
    });
    app.act(crate::action::Action::Open);
    app.focus = crate::app::Focus::Composer;
    app
}

/// [`chat`] with the second turn asking to run `rm -rf target/`, 12 s ago.
pub fn chat_approval() -> App {
    let mut app = chat();
    let bodies = vec![
        call(
            "c6",
            "turn-2",
            "Bash",
            serde_json::json!({"command": "rm -rf target/"}),
        ),
        EventBody::ApprovalRequested {
            approval_id: herder_protocol::ApprovalId::new("a1"),
            turn_id: TurnId::new("turn-2"),
            tool_call_id: ItemId::new("c6"),
            summary: "$ rm -rf target/".to_owned(),
            routed_to: herder_protocol::Route::User,
            reason: None,
            secret: None,
            secret_request: None,
        },
    ];
    feed(
        &mut app,
        "h1",
        "s2",
        at(update("s2", 300, bodies, Vec::new()), 260),
    );
    app
}

/// [`chat`] with the second turn asking for the secret `coingate/GITHUB_SIEM_PAT` with
/// `request_secret`, which replaces one; `h1` fetches its secrets from the hub `hub-0`,
/// paired here with this user its owner.
pub fn chat_secret_request() -> App {
    let mut app = chat();
    let mut machines = app.machines.clone();
    machines.push(Machine {
        fingerprint: "cd".repeat(32),
        ..machine("v", "hub-0", &[])
    });
    app.update(Msg::Machines(machines));
    let bodies = vec![
        call(
            "c6",
            "turn-2",
            "mcp__herder__request_secret",
            serde_json::json!({"set": "coingate", "name": "GITHUB_SIEM_PAT"}),
        ),
        EventBody::ApprovalRequested {
            approval_id: herder_protocol::ApprovalId::new("secret-1"),
            turn_id: TurnId::new("turn-2"),
            tool_call_id: ItemId::new("c6"),
            summary: "Supply the secret GITHUB_SIEM_PAT in coingate, replacing its value"
                .to_owned(),
            routed_to: herder_protocol::Route::User,
            reason: None,
            secret: None,
            secret_request: Some(herder_protocol::SecretRequest {
                set: "coingate".to_owned(),
                name: "GITHUB_SIEM_PAT".to_owned(),
                description: "GitHub fine-grained PAT, read-only on the org audit log".to_owned(),
                replaces: true,
            }),
        },
    ];
    feed(
        &mut app,
        "h1",
        "s2",
        at(update("s2", 300, bodies, Vec::new()), 260),
    );
    app
}

/// [`chat`] with the second turn asking which heading level the docs page uses.
pub fn chat_question() -> App {
    let mut app = chat();
    let mut asked = question(
        "q1",
        "Which heading level for the API page?",
        &["h2 under Reference", "h1, its own page"],
    );
    if let EventBody::QuestionAsked { turn_id, .. } = &mut asked {
        *turn_id = TurnId::new("turn-2");
    }
    feed(
        &mut app,
        "h1",
        "s2",
        at(update("s2", 300, vec![asked], Vec::new()), 250),
    );
    app
}

/// A tool result that failed.
fn failed(call: &str, turn: &str, output: &str) -> EventBody {
    let mut body = result(call, turn, output);
    if let EventBody::ItemAdded { item } = &mut body
        && let ItemBody::ToolResult { is_error, .. } = &mut item.body
    {
        *is_error = true;
    }
    body
}

/// A session of [`live`]: id, branch, parent, task, status and first prompt.
type LiveSession = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    SessionStatus,
    &'static str,
);

/// What a real daemon lists, as the owner's screen showed it: sessions with ULID ids on the
/// branches herder makes up from them (`herder/<slug>`), named by their first prompts; one on
/// a branch someone named; a task child; three archived sessions; a long repo path. The open
/// session runs in `full_access`, mid-turn, with timed tool calls, one of them failed, and
/// the last command refused. `claude-main` has used 31% of its session window and 22% of
/// its week; the host is loaded. Grouped by project; the clock stands at 400 s.
pub fn live() -> App {
    use serde_json::json;
    const REPO: &str = "/home/ann/Projects/herder-sh/herder";
    const PROJECT: &str = "github.com/herder-sh/herder";
    let sessions: [LiveSession; 7] = [
        (
            "01JB7Q2M3N4P5R6S7EQ3Z0KAE",
            "herder/eq3z0kae",
            None,
            None,
            SessionStatus::Running,
            "Fix the flaky reconnect test in herder-client-core and explain the root cause",
        ),
        (
            "01JB7Q2M3N4P5R6S77XBBHPH3",
            "herder/7xbbhph3",
            None,
            None,
            SessionStatus::Idle,
            "Restyle the secondary views to the spec",
        ),
        (
            "01JB7Q2M3N4P5R6S7K2WD9TQA",
            "herder/p2d-6-secondary-views",
            None,
            None,
            SessionStatus::NeedsYou,
            "Ship P2d.6",
        ),
        (
            "01JB7Q2M3N4P5R6S7M4FJ8VZC",
            "herder/m4fj8vzc",
            Some("01JB7Q2M3N4P5R6S7EQ3Z0KAE"),
            Some("write the regression test"),
            SessionStatus::Running,
            "Write a regression test for the reconnect race",
        ),
        (
            "01JB7Q2M3N4P5R6S7A1B2C3D4",
            "herder/a1b2c3d4",
            None,
            None,
            SessionStatus::Archived,
            "Bump ratatui",
        ),
        (
            "01JB7Q2M3N4P5R6S7E5F6G7H8",
            "herder/e5f6g7h8",
            None,
            None,
            SessionStatus::Archived,
            "Try a sqlite WAL checkpoint",
        ),
        (
            "01JB7Q2M3N4P5R6S7J9K0M1N2",
            "herder/j9k0m1n2",
            None,
            None,
            SessionStatus::Archived,
            "Draft the pairing docs",
        ),
    ];
    let mut app = App {
        clock: Some(Timestamp::from_second(400).unwrap()),
        ..App::default()
    };
    let mut machine = machine("h1", "box", &[]);
    machine.sessions = sessions
        .iter()
        .map(|(id, _, parent, task, status, _)| SessionHead {
            parent: parent.map(SessionId::new),
            task: task.map(str::to_owned),
            status: *status,
            ..head(id, Some(PROJECT))
        })
        .collect();
    machine.accounts = vec![herder_protocol::Account {
        usage: vec![
            herder_protocol::UsageWindow {
                window: "five_hour".to_owned(),
                used_percent: 31.0,
                resets_at: Some(Timestamp::from_second(400 + 3 * 3600 + 20 * 60).unwrap()),
            },
            herder_protocol::UsageWindow {
                window: "seven_day".to_owned(),
                used_percent: 22.0,
                resets_at: Some(Timestamp::from_second(400 + 4 * 86400).unwrap()),
            },
        ],
        ..account("claude-main", "claude-main")
    }];
    app.update(Msg::Machines(vec![machine]));
    for (id, branch, parent, task, state, prompt) in sessions {
        let mut created = created_in(REPO, branch, parent, task);
        if let EventBody::SessionCreated {
            permission_mode,
            worktree,
            ..
        } = &mut created
        {
            *permission_mode = PermissionMode::FullAccess;
            *worktree = format!(
                "/home/ann/.local/share/herder/worktrees/herder-{}",
                &id[17..]
            );
        }
        let prompt = turn_item(
            &format!("{id}-u"),
            "turn-0",
            ItemBody::UserMessage {
                text: prompt.to_owned(),
                attachments: Vec::new(),
            },
        );
        feed(
            &mut app,
            "h1",
            id,
            at(
                update(id, 1, vec![created, prompt, status(state)], Vec::new()),
                100,
            ),
        );
    }
    let open = "01JB7Q2M3N4P5R6S7EQ3Z0KAE";
    let t = "turn-1";
    let worktree = "/home/ann/.local/share/herder/worktrees/herder-EQ3Z0KAE";
    let test_output: String = (1..=38)
        .map(|n| format!("test client::reconnect::case_{n:02} ... ok\n"))
        .chain(["\ntest result: ok. 38 passed; 0 failed".to_owned()])
        .collect();
    let steps: Vec<(i64, Vec<EventBody>)> = vec![
        (
            200,
            vec![
                EventBody::TurnStarted {
                    turn_id: TurnId::new(t),
                },
                call(
                    "c1",
                    t,
                    "Read",
                    json!({"file_path": format!("{worktree}/crates/herder-client-core/src/connection.rs")}),
                ),
            ],
        ),
        (201, vec![result("c1", t, "pub struct Connection {")]),
        (
            203,
            vec![call(
                "c2",
                t,
                "Grep",
                json!({"pattern": "reconnect", "path": format!("{worktree}/crates")}),
            )],
        ),
        (
            204,
            vec![result(
                "c2",
                t,
                "Found 4 files\nconnection.rs\nclient.rs\nlib.rs\ntests.rs",
            )],
        ),
        (
            206,
            vec![call(
                "c3",
                t,
                "Bash",
                json!({"command": "cargo test -p herder-client-core reconnect"}),
            )],
        ),
        (220, vec![result("c3", t, &test_output)]),
        (
            222,
            vec![call(
                "c4",
                t,
                "Bash",
                json!({"command": "cargo clippy -p herder-client-core -- -D warnings"}),
            )],
        ),
        (
            225,
            vec![failed(
                "c4",
                t,
                "error: unused variable: `backoff`\n  --> crates/herder-client-core/src/connection.rs:212:13\n\nerror: could not compile `herder-client-core`",
            )],
        ),
        (
            230,
            vec![call(
                "c5",
                t,
                "Edit",
                json!({
                    "file_path": format!("{worktree}/crates/herder-client-core/src/connection.rs"),
                    "old_string": "let backoff = self.backoff.next();\nself.retry();\n",
                    "new_string": "let backoff = self.backoff.next();\nself.retry_after(backoff);\n",
                }),
            )],
        ),
        (231, vec![result("c5", t, "The file has been updated.")]),
        (
            240,
            vec![turn_item(
                "a1",
                t,
                assistant(
                    "The test raced the reconnect timer: `retry()` ignored the backoff, so a \
                     second attempt could land before the first one closed.",
                ),
            )],
        ),
    ];
    for (seq, (secs, bodies)) in (10..).step_by(10).zip(steps) {
        feed(
            &mut app,
            "h1",
            open,
            at(update(open, seq, bodies, Vec::new()), secs),
        );
    }
    let host = HostId::new("h1");
    let mut resources = host_resources(2);
    resources.cpu_percent = 44.0;
    resources.memory_available_bytes = resources.memory_total_bytes * 55 / 100;
    if let Some(machine) = app.machines.iter_mut().find(|m| m.host_id == host) {
        machine.resources = Some(resources);
    }
    app.choose_row(crate::app::Row::Session {
        key: key("h1", open),
        depth: 0,
    });
    app.act(crate::action::Action::Open);
    app.focus = crate::app::Focus::Composer;
    app.compose.errors.insert(
        key("h1", open),
        "model opus-9 is not available on claude-main".to_owned(),
    );
    app
}

/// The fleet view of [`backups`] with the hub selected: it backs up `devbox` (images on,
/// a third of its cap), `laptop` (images off) and `old-box`, gone, and its disk is `used`
/// GiB of 480.
pub fn hub_storage(used: f64) -> App {
    use herder_protocol::{HostUsage, HubVolume};
    let mut app = backups();
    let mut machines = app.machines.clone();
    let seen = Timestamp::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    let host = |name: &str, online: bool, sessions: u32, bytes: u64, cap: Option<u64>| FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: HostId::new(name),
        host_name: name.into(),
        online,
        last_seen: if online { Timestamp::now() } else { seen },
        usage: Some(HostUsage {
            sessions,
            attachment_bytes: bytes,
            attachments_cap: cap,
        }),
        relay: false,
    };
    const MIB: u64 = 1 << 20;
    if let Some(hub) = machines.iter_mut().find(|m| m.host_id.as_str() == "v") {
        hub.hosts = vec![
            host("devbox", true, 4, 340 * MIB, Some(1024 * MIB)),
            host("laptop", true, 1, 0, None),
            host("old-box", false, 12, 980 * MIB, Some(1024 * MIB)),
        ];
        hub.sessions = (1..=17)
            .map(|n| SessionHead {
                host_id: Some(HostId::new(match n {
                    ..=4 => "devbox",
                    5 => "laptop",
                    _ => "old-box",
                })),
                ..head(&format!("v{n}"), Some("github.com/org/app"))
            })
            .collect();
    }
    app.update(Msg::Machines(machines));
    // The hub answers the fleet view's question with how full its disk is.
    let volume = HubVolume {
        total_bytes: 480 << 30,
        // Rounded up, so the tenths shown are those given.
        used_bytes: ((used * 10.0).round() as u64 * (1 << 30)).div_ceil(10),
    };
    app.update(Msg::Sent {
        origin: crate::compose::Origin::Backup(crate::backup::Sent::Ask(HostId::new("v"))),
        result: Ok(herder_protocol::CommandResult::HubLink {
            is_hub: true,
            hub: None,
            volume: Some(volume),
            local_hub: false,
        }),
    });
    for _ in 0..2 {
        app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('j'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        )));
    }
    app
}

/// The fleet view of three machines this client owns, each saying where it backs up: `devbox`
/// nowhere, `laptop` to `hub`, and `hub` is the hub. `devbox` is selected.
pub fn backups() -> App {
    let mut app = App {
        // Times the screen shows are counted from a clock that stands still.
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    let at = |host: &str, name: &str, address: &str, digits: &str| Machine {
        addresses: vec![address.to_owned()],
        fingerprint: digits.repeat(16),
        ..machine(host, name, &[])
    };
    let hub = at("v", "hub", "hub.lan:7447", "3f9a");
    let machines = vec![
        at("devbox", "devbox", "devbox.lan:7447", "9c2e"),
        at("laptop", "laptop", "10.0.0.12:7447", "01de"),
        hub.clone(),
    ];
    app.update(Msg::Machines(machines));
    let linked = herder_protocol::LinkedHub {
        address: hub.addresses[0].clone(),
        fingerprint: hub.fingerprint,
        backup: true,
        secrets: true,
        cliproxyapi: None,
    };
    let effects = app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('m'),
        ratatui::crossterm::event::KeyModifiers::NONE,
    )));
    for effect in effects {
        let crate::app::Effect::Send {
            host_id, origin, ..
        } = effect
        else {
            continue;
        };
        let (is_hub, hub) = match host_id.as_str() {
            "v" => (true, None),
            "laptop" => (false, Some(linked.clone())),
            _ => (false, None),
        };
        let result = Ok(herder_protocol::CommandResult::HubLink {
            is_hub,
            hub,
            volume: None,
            local_hub: false,
        });
        app.update(Msg::Sent { origin, result });
    }
    app
}

/// The board's herd, every session loaded, grouped by machine: on `box` (h1) `b1` asks the
/// user, `b2` has #21 failing CI, `b3` #22 with changes requested, `b4` #23 conflicting,
/// `b6` is idle with no PR, `b7` runs with #25 pending, `b8` waits on #26's checks and `b9`
/// merged #27; on `laptop` (h2) `b5` has #24 ready to merge, `b10` is archived and `b11`
/// moved, each with a PR.
pub fn board() -> App {
    let mut app = App {
        grouping: crate::projects::Grouping::Machines,
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    let h1 = ["b1", "b2", "b3", "b4", "b6", "b7", "b8", "b9"];
    app.update(Msg::Machines(vec![
        machine("h1", "box", &h1),
        machine("h2", "laptop", &["b5", "b10", "b11"]),
    ]));
    let open = |number, title: &str, ci, review, mergeable| PullRequest {
        ci,
        review,
        mergeable,
        ..pr(number, title, PrState::Open)
    };
    use {CiStatus as Ci, Mergeable as M, ReviewStatus as R, SessionStatus as S};
    let sessions = [
        ("h1", "b1", "herder/ask-port", S::NeedsYou, None),
        (
            "h1",
            "b2",
            "herder/health",
            S::Idle,
            Some(open(
                21,
                "Add a health endpoint",
                Ci::Failing,
                R::None,
                M::Clean,
            )),
        ),
        (
            "h1",
            "b3",
            "herder/login",
            S::Idle,
            Some(open(
                22,
                "Fix the login redirect",
                Ci::Passing,
                R::ChangesRequested,
                M::Clean,
            )),
        ),
        (
            "h1",
            "b4",
            "herder/schema",
            S::Idle,
            Some(open(
                23,
                "Rename the users table",
                Ci::Passing,
                R::None,
                M::Conflicting,
            )),
        ),
        (
            "h2",
            "b5",
            "herder/docs",
            S::Idle,
            Some(open(
                24,
                "Document the API",
                Ci::Passing,
                R::Approved,
                M::Clean,
            )),
        ),
        ("h1", "b6", "herder/spike", S::Idle, None),
        (
            "h1",
            "b7",
            "herder/cache",
            S::Running,
            Some(open(
                25,
                "Cache the session list",
                Ci::Pending,
                R::None,
                M::Unknown,
            )),
        ),
        (
            "h1",
            "b8",
            "herder/metrics",
            S::Idle,
            Some(open(26, "Export metrics", Ci::Pending, R::None, M::Clean)),
        ),
        (
            "h1",
            "b9",
            "herder/logs",
            S::Idle,
            Some(PullRequest {
                ci: Ci::Passing,
                ..pr(27, "Rotate the logs", PrState::Merged)
            }),
        ),
        (
            "h2",
            "b10",
            "herder/old",
            S::Archived,
            Some(open(28, "Old work", Ci::Failing, R::None, M::Clean)),
        ),
        (
            "h2",
            "b11",
            "herder/gone",
            S::Moved,
            Some(open(29, "Moved work", Ci::Failing, R::None, M::Clean)),
        ),
    ];
    for (host, id, branch, state, pr) in sessions {
        let mut events = vec![created(branch, None, None), status(state)];
        events.extend(pr.map(|pr| EventBody::PrLinked { pr }));
        feed(&mut app, host, id, update(id, 1, events, Vec::new()));
    }
    app
}

/// The secrets screen of [`backups`]' hub, which `devbox` and `laptop` back up to, as the
/// hub lists them: `coingate-prod` (granted to `devbox`) with `API_KEY` and `DB_URL`,
/// `personal` (granted to both) with `GITHUB_TOKEN`, and `staging`, empty; and three fetches.
pub fn secrets() -> App {
    use herder_protocol::{CommandResult, SecretAccess, SecretInfo, SecretSet, SessionId};
    let mut app = backups();
    let mut machines = app.machines.clone();
    let now = Timestamp::UNIX_EPOCH;
    let ago = |secs: u64| now - std::time::Duration::from_secs(secs);
    if let Some(hub) = machines.iter_mut().find(|m| m.host_id.as_str() == "v") {
        hub.hosts = ["devbox", "laptop"]
            .map(|name| FleetHost {
                addresses: Vec::new(),
                fingerprint: None,
                host_id: HostId::new(name),
                host_name: name.into(),
                online: true,
                last_seen: now,
                usage: None,
                relay: false,
            })
            .into();
    }
    app.update(Msg::Machines(machines));
    let press = |app: &mut App, c: char| {
        app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::NONE,
        )))
    };
    press(&mut app, 'j');
    press(&mut app, 'j');
    let set = |name: &str, hosts: &[&str]| SecretSet {
        name: name.into(),
        hosts: hosts.iter().map(|h| HostId::new(*h)).collect(),
        host_use: Vec::new(),
    };
    let secret = |set: &str, name: &str, description: &str, secs: u64| SecretInfo {
        set: set.into(),
        name: name.into(),
        description: description.into(),
        updated_at: ago(secs),
    };
    let fetch =
        |id: u64, secs: u64, host: &str, session: &str, set: &str, name: &str| SecretAccess {
            id,
            at: ago(secs),
            host_id: HostId::new(host),
            session_id: Some(SessionId::new(session)),
            purpose: None,
            set: set.into(),
            name: name.into(),
        };
    for effect in press(&mut app, 's') {
        let crate::app::Effect::Send {
            origin, command, ..
        } = effect
        else {
            continue;
        };
        let result = match command {
            herder_protocol::CommandBody::ListSecrets => CommandResult::Secrets {
                sets: vec![
                    set("coingate-prod", &["devbox"]),
                    set("personal", &["devbox", "laptop"]),
                    set("staging", &[]),
                ],
                secrets: vec![
                    secret("coingate-prod", "API_KEY", "coingate merchant api", 266_400),
                    secret("coingate-prod", "DB_URL", "primary database", 18_000),
                    secret("personal", "GITHUB_TOKEN", "gh cli, repo scope", 1_036_800),
                ],
            },
            _ => CommandResult::SecretAudit {
                entries: vec![
                    fetch(3, 120, "devbox", "s-7f3a", "coingate-prod", "API_KEY"),
                    fetch(2, 3_900, "laptop", "s-19c2", "personal", "GITHUB_TOKEN"),
                    fetch(1, 90_000, "devbox", "s-02be", "coingate-prod", "DB_URL"),
                ],
            },
        };
        app.update(Msg::Sent {
            origin,
            result: Ok(result),
        });
    }
    app
}

/// The usage screen of [`backups`]' hub, which `devbox` and `laptop` back up to, over the
/// last 7 days: `Work` on both hosts with two models, three limit hits and two failovers off
/// it; the Codex login, fallback, on `laptop`, which sessions failed over onto; a login the hub
/// no longer holds; and one that used nothing.
pub fn hub_usage() -> App {
    use herder_protocol::{
        AccountId, CommandBody, CommandResult, FailoverTotal, HubFailoverTotal, HubUsageTotal,
        ProviderLogin, ProviderLoginState, UsageTotal, UsageWindow,
    };
    let mut app = backups();
    let mut machines = app.machines.clone();
    let now = Timestamp::UNIX_EPOCH;
    if let Some(hub) = machines.iter_mut().find(|m| m.host_id.as_str() == "v") {
        hub.hosts = ["devbox", "laptop"]
            .map(|name| FleetHost {
                addresses: Vec::new(),
                fingerprint: None,
                host_id: HostId::new(name),
                host_name: name.into(),
                online: true,
                last_seen: now,
                usage: None,
                relay: false,
            })
            .into();
    }
    app.update(Msg::Machines(machines));
    let press = |app: &mut App, c: char| {
        app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::NONE,
        )))
    };
    press(&mut app, 'j');
    press(&mut app, 'j');
    let window = |name: &str, used_percent: f64, hours: u64| UsageWindow {
        window: name.into(),
        used_percent,
        resets_at: Some(now + std::time::Duration::from_secs(hours * 3600)),
    };
    let login = |pin: &str, provider: Provider, label: Option<&str>, usage: Vec<UsageWindow>| {
        ProviderLogin {
            name: format!("{pin}.json"),
            provider,
            label: label.map(str::to_owned),
            email: None,
            fallback: pin == "codex-ada",
            usage,
            pin: pin.into(),
            state: ProviderLoginState::Active,
            until: None,
            message: None,
        }
    };
    let logins = vec![
        login(
            "work",
            Provider::Claude,
            Some("Work"),
            vec![window("five_hour", 42.0, 2), window("seven_day", 81.0, 100)],
        ),
        login(
            "codex-ada",
            Provider::Codex,
            Some("ada@example.com"),
            vec![window("five_hour", 12.0, 3)],
        ),
        login("spare", Provider::Claude, Some("Spare"), Vec::new()),
    ];
    let total =
        |pin: &str, host: &str, day: &str, model: &str, tokens: u64, cost_usd: f64| HubUsageTotal {
            pin: pin.into(),
            host_id: HostId::new(host),
            day: day.into(),
            usage: UsageTotal {
                account_id: AccountId::new(format!("vault-{pin}")),
                provider: if pin.starts_with("codex") {
                    Provider::Codex
                } else {
                    Provider::Claude
                },
                model: model.into(),
                turns: tokens / 100_000 + 1,
                input: tokens / 10,
                output: tokens / 10,
                cache_read: tokens * 7 / 10,
                cache_write: tokens / 10,
                cost_usd,
                cost_estimated: pin.starts_with("codex"),
            },
        };
    let totals = vec![
        total(
            "work",
            "devbox",
            "2026-11-25",
            "claude-opus-5-5",
            9_400_000,
            61.20,
        ),
        total(
            "work",
            "devbox",
            "2026-11-26",
            "claude-opus-5-5",
            3_100_000,
            22.75,
        ),
        total(
            "work",
            "laptop",
            "2026-11-26",
            "claude-sonnet-5-5",
            2_200_000,
            6.10,
        ),
        total(
            "codex-ada",
            "laptop",
            "2026-11-26",
            "gpt-5.5",
            820_000,
            3.40,
        ),
        total(
            "gone",
            "devbox",
            "2026-11-21",
            "claude-opus-5-5",
            40_000,
            0.30,
        ),
    ];
    let failover = |pin: &str, host: &str, hits, out, into| HubFailoverTotal {
        pin: pin.into(),
        host_id: HostId::new(host),
        failovers: FailoverTotal {
            account_id: AccountId::new(format!("vault-{pin}")),
            limit_hits: hits,
            failovers_out: out,
            failovers_in: into,
        },
    };
    let failovers = vec![
        failover("work", "devbox", 3, 2, 0),
        failover("codex-ada", "laptop", 0, 0, 2),
    ];
    for effect in press(&mut app, 'u') {
        let crate::app::Effect::Send {
            origin, command, ..
        } = effect
        else {
            continue;
        };
        let result = match command {
            CommandBody::GetHubUsage { period } => CommandResult::HubUsage {
                period,
                since: now,
                totals: totals.clone(),
                failovers: failovers.clone(),
            },
            _ => CommandResult::ProviderLogins {
                logins: logins.clone(),
            },
        };
        app.update(Msg::Sent {
            origin,
            result: Ok(result),
        });
    }
    app
}

/// The remote access screen of [`backups`]' hub: a config of the user's own VPN imported and
/// up, herder's WireGuard on at the router's name and used on this device, and in Cloudflare
/// the relay up and the tunnel being set up; `devbox` has a Tailscale address too.
pub fn remote_access() -> App {
    use herder_client_core::{WireGuardKind, WireGuardTunnel};
    use herder_protocol::{
        CloudflareSettings, CommandBody, CommandResult, RemoteAccess, RemoteAccessSettings,
        RouteState, RouteStatus, SecretRef, WireGuardOffer, WireGuardSettings,
    };
    let mut app = backups();
    let mut machines = app.machines.clone();
    for machine in &mut machines {
        machine.quality.last_rtt_ms = Some(if machine.host_id.as_str() == "v" {
            3
        } else {
            38
        });
        if machine.name == "devbox" {
            machine.addresses.push("100.101.1.2:7447".into());
            machine.address = Some("100.101.1.2:7447".into());
        } else {
            machine.address = machine.addresses.first().cloned();
        }
    }
    app.update(Msg::Machines(machines));
    let press = |app: &mut App, c: char| {
        app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::NONE,
        )))
    };
    press(&mut app, 'j');
    press(&mut app, 'j');
    let tunnels = vec![WireGuardTunnel {
        id: "home-router".into(),
        name: "home-router".into(),
        endpoint: "vpn.example.net:51820".into(),
        addresses: vec!["10.6.0.2/32".into()],
        allowed_ips: vec!["192.168.1.0/24".into()],
        kind: WireGuardKind::Imported,
        up: true,
    }];
    let offer = RemoteAccess {
        settings: Some(RemoteAccessSettings {
            wireguard: Some(WireGuardSettings {
                port: 51900,
                endpoint: "home.example.net:51900".into(),
            }),
            cloudflare: Some(CloudflareSettings {
                account_id: "0123456789abcdef".into(),
                api_token: SecretRef {
                    set: Some("cloudflare".into()),
                    name: "CLOUDFLARE_API_TOKEN".into(),
                },
                relay: true,
                tunnel_hostname: Some("hub.example.com".into()),
            }),
        }),
        wireguard: Some(WireGuardOffer {
            endpoint: "home.example.net:51900".into(),
            enrolled: true,
        }),
        relay: Some(RouteStatus {
            url: "https://herder-relay.example.workers.dev".into(),
            state: RouteState::Up,
            error: None,
        }),
        tunnel: Some(RouteStatus {
            url: String::new(),
            state: RouteState::SettingUp,
            error: None,
        }),
    };
    for effect in press(&mut app, 'w') {
        match effect {
            crate::app::Effect::WireGuardTunnels => {
                app.update(Msg::WireGuardTunnels(
                    Ok(tunnels.clone()),
                    herder_client_core::GatewayState::Direct,
                ));
            }
            crate::app::Effect::Send {
                origin,
                command: CommandBody::GetRemoteAccess,
                ..
            } => {
                app.update(Msg::Sent {
                    origin,
                    result: Ok(CommandResult::RemoteAccess {
                        remote_access: Box::new(offer.clone()),
                    }),
                });
            }
            _ => {}
        }
    }
    app
}

/// The web artifacts screen of [`backups`]' hub: links on at its public URL with a year's
/// retention, kept in an R2 bucket whose keys are in the hub's environment, a check whose
/// HTTPS passed and storage failed, and two published artifacts.
pub fn web_artifacts() -> App {
    use herder_protocol::{
        ArtifactId, ArtifactVersionId, CommandBody, CommandResult, PublishedArtifact,
        WebArtifactSettings, WebArtifactStorage, WebArtifacts, WebArtifactsCheck,
        WebArtifactsProbe,
    };
    let mut app = backups();
    let press = |app: &mut App, c: char| {
        app.update(Msg::Key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::NONE,
        )))
    };
    press(&mut app, 'j');
    press(&mut app, 'j');
    let web = WebArtifacts {
        settings: WebArtifactSettings {
            enabled: true,
            listen: Some("127.0.0.1:8080".into()),
            public_url: Some("https://artifacts.example.com".into()),
            retention_days: Some(365),
            storage: WebArtifactStorage::S3 {
                bucket: "herder-artifacts".into(),
                endpoint: Some("https://0123456789abcdef.r2.cloudflarestorage.com".into()),
                region: Some("auto".into()),
                path_style: true,
            },
        },
        deployment: false,
        storage_keys: true,
    };
    let published = vec![
        PublishedArtifact {
            artifact_id: ArtifactId::new("01JEXAMPLEPLAN"),
            title: Some("Quarterly plan".into()),
            url: "https://artifacts.example.com/a/01JEXAMPLEPLAN".into(),
            latest_version_id: ArtifactVersionId::new("01JEXAMPLEV3"),
            versions: 3,
            updated_at: "2026-12-08T10:00:00Z".parse().unwrap(),
        },
        PublishedArtifact {
            artifact_id: ArtifactId::new("01JEXAMPLECHART"),
            title: Some("Latency by region".into()),
            url: "https://artifacts.example.com/a/01JEXAMPLECHART".into(),
            latest_version_id: ArtifactVersionId::new("01JEXAMPLEV1"),
            versions: 1,
            updated_at: "2026-12-02T16:30:00Z".parse().unwrap(),
        },
    ];
    let answer = |app: &mut App, effects: Vec<crate::app::Effect>| -> Vec<crate::app::Effect> {
        let mut next = Vec::new();
        for effect in effects {
            if let crate::app::Effect::Send {
                origin, command, ..
            } = effect
            {
                let result = match command {
                    CommandBody::GetWebArtifacts => CommandResult::WebArtifacts {
                        web_artifacts: Box::new(web.clone()),
                    },
                    CommandBody::ListPublishedArtifacts => CommandResult::PublishedArtifacts {
                        artifacts: published.clone(),
                    },
                    CommandBody::CheckWebArtifacts { .. } => CommandResult::WebArtifactsCheck {
                        check: WebArtifactsCheck {
                            https: WebArtifactsProbe {
                                ok: true,
                                message: "https://artifacts.example.com reaches this hub over \
                                          HTTPS"
                                    .into(),
                            },
                            storage: WebArtifactsProbe {
                                ok: false,
                                message: "storage refused the hub's keys: they need to read, \
                                          write and delete objects in the bucket"
                                    .into(),
                            },
                        },
                    },
                    _ => continue,
                };
                next.extend(app.update(Msg::Sent {
                    origin,
                    result: Ok(result),
                }));
            }
        }
        next
    };
    let mut effects = press(&mut app, 'l');
    while !effects.is_empty() {
        effects = answer(&mut app, effects);
    }
    let effects = press(&mut app, 'c');
    answer(&mut app, effects);
    app
}

/// The person `p1`'s personal agent, Juniper, on the hub `v`, running on `devbox`: the agent
/// `a1`, a chat, with its helper `h1` spawned from it, and the person's own session `s1`, each
/// with a summary. The hub has answered `get_personal_agent`.
pub fn personal_agent() -> App {
    use herder_protocol::{CommandResult, LedgerSession, PersonId, PersonalAgent};
    let mut app = App {
        clock: Some(Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    let mut hub = machine("v", "hub", &[]);
    hub.person_id = Some(PersonId::new("p1"));
    hub.hosts = vec![FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: HostId::new("devbox"),
        host_name: "devbox".into(),
        online: true,
        last_seen: Timestamp::UNIX_EPOCH,
        usage: None,
        relay: false,
    }];
    let on_devbox = |head: SessionHead| SessionHead {
        host_id: Some(HostId::new("devbox")),
        ..head
    };
    hub.sessions = vec![
        on_devbox(SessionHead {
            chat: true,
            personal_agent: Some(PersonId::new("p1")),
            summary: Some("Runs Ann's work: the padding fix and the dark theme.".into()),
            ..head("a1", None)
        }),
        on_devbox(SessionHead {
            parent: Some(SessionId::new("a1")),
            summary: Some("Fixes the settings page's padding on narrow windows.".into()),
            ..head("h1", Some("github.com/acme/app"))
        }),
        on_devbox(SessionHead {
            summary: Some("Adds a dark theme to the settings page.".into()),
            ..head("s1", Some("github.com/acme/app"))
        }),
    ];
    app.update(Msg::Machines(vec![hub]));
    let mut agent = created("main", None, None);
    if let EventBody::SessionCreated {
        chat,
        personal_agent,
        ..
    } = &mut agent
    {
        *chat = true;
        *personal_agent = Some(PersonId::new("p1"));
    }
    let bodies = vec![
        agent,
        added(
            "i1",
            ItemBody::UserMessage {
                text: "The settings page's padding is off on narrow windows.".into(),
                attachments: Vec::new(),
            },
        ),
        EventBody::ChildSpawned {
            child_session_id: SessionId::new("h1"),
            host_id: None,
            task: "Fix the settings padding".into(),
        },
        added(
            "i2",
            assistant("A helper is on it; I'll tell you when the fix is merged."),
        ),
        status(SessionStatus::Idle),
    ];
    feed(&mut app, "v", "a1", update("a1", 1, bodies, Vec::new()));
    let bodies = vec![
        created(
            "herder/padding",
            Some("a1"),
            Some("Fix the settings padding"),
        ),
        status(SessionStatus::Running),
    ];
    feed(&mut app, "v", "h1", update("h1", 1, bodies, Vec::new()));
    let bodies = vec![
        created("herder/dark-theme", None, None),
        status(SessionStatus::Idle),
    ];
    feed(&mut app, "v", "s1", update("s1", 1, bodies, Vec::new()));
    app.update(Msg::Sent {
        origin: crate::compose::Origin::Agent(crate::personal_agent::Sent::Get),
        result: Ok(CommandResult::PersonalAgent {
            agent: PersonalAgent {
                enabled: true,
                name: "Juniper".into(),
                named: true,
                default_name: "Collie".into(),
                prompt: String::new(),
                session: Some(LedgerSession {
                    session_id: SessionId::new("a1"),
                    host_id: HostId::new("devbox"),
                }),
                waiting: None,
            },
        }),
    });
    app
}
