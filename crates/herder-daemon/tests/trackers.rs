//! The hub runs the agent's Basecamp and Jira tasks (`docs/specs/trackers.md`): a hub polling
//! fake Basecamp and Jira servers on localhost, and host daemons running the fake adapter,
//! each on its own runtime, over TLS. A task for the agent is picked up once, runs as a hub
//! work run acting for the owner who made the project connection, gets the session's link,
//! then the pull request and summary, and goes back to its creator; a project runs no more
//! of its tasks at once than it allows; a run without a pull request is tried once more, then
//! reported and handed back; a task closed during its run keeps running and gets no more
//! comments; and a failed poll shows on the integration. A person sees the tasks assigned to
//! them and starts one by hand, linked or not, even one herder ran before: it acts for them,
//! and its comments come from the project connection on a linked project and from their own
//! connection on one no herder project takes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener as StdListener, TcpStream as StdStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herder_adapters::fake::FakeAdapter;
use herder_client_core::Client;
use herder_daemon::Fanout;
use herder_daemon::auth::{Auth, PAIRING_TTL, authenticator};
use herder_daemon::config::{HubConfig, HubWorkConfig, Retention};
use herder_daemon::hub::{
    HubCommands, HubStore, LIVENESS_TIMEOUT, Replicator, SecretsKey, Server, TrackerLink,
    WakeOnEvent,
};
use herder_daemon::session::hub_work::HubWork;
use herder_daemon::session::{AccountConfig, Accounts, Adapters, EventSink, SessionManager, Setup};
use herder_daemon::worktree::Worktrees;
use herder_daemon::ws::{Host, Tls};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, ConnectionMethod, ConnectionScope, ErrorCode, HostId,
    PersonId, Project, ProjectId, ProjectTaskSettings, Provider, Role, SecretRef, SecretValue,
    SessionId, SessionStatus, TaskSection, TaskSource, TaskState, Timestamp, Tracker,
    TrackerIntegration, TrackerList, TrackerProject, TrackerTask, TurnId, UserId,
};
use herder_store::Store;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The Basecamp account the fake serves, and its people.
const ACCOUNT: u64 = 999_999_999;
const HERDER: u64 = 1_049_715_915;
const ALEX: u64 = 1_049_715_913;
const BOB: u64 = 1_049_715_920;
const BASECAMP_PROJECT: u64 = 2_085_958_499;
/// A Basecamp project no herder project takes its tasks from.
const SIDE_PROJECT: u64 = 2_085_958_500;

/// The Jira account of the project connection, and an issue's reporter.
const JIRA_HERDER: &str = "acc-herder";
const JIRA_REPORTER: &str = "acc-reporter";

/// A daemon task on its own runtime, so dropping it drops every task at once.
struct Runtime(Option<tokio::runtime::Runtime>);

impl Runtime {
    fn new() -> Self {
        Self(Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        ))
    }

    async fn run<T: Send + 'static>(&self, task: impl Future<Output = T> + Send + 'static) -> T {
        self.0.as_ref().unwrap().spawn(task).await.unwrap()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Fake trackers

/// A request a fake tracker received.
#[derive(Clone, Debug)]
struct Request {
    method: String,
    target: String,
    /// Its `Authorization` header: who sent it.
    authorization: String,
    body: String,
}

/// An HTTP/1.1 server on localhost answering each request with `route`, one per connection.
fn serve(route: impl Fn(&Request) -> (u16, String) + Send + 'static) -> String {
    let listener = StdListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(request) = read_request(&mut stream) else {
                continue;
            };
            let (status, body) = route(&request);
            let reason = match status {
                200 => "OK",
                201 => "Created",
                204 => "No Content",
                401 => "Unauthorized",
                _ => "Not Found",
            };
            let answer = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    base
}

fn read_request(stream: &mut StdStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut words = first.split_whitespace();
    let method = words.next()?.to_owned();
    let target = words.next()?.to_owned();
    let mut length = 0;
    let mut authorization = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().ok()?;
            } else if name.eq_ignore_ascii_case("authorization") {
                value.trim().clone_into(&mut authorization);
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        target,
        authorization,
        body: String::from_utf8(body).ok()?,
    })
}

/// A to-do on the fake Basecamp.
#[derive(Clone, Debug)]
struct Todo {
    id: u64,
    /// The project (bucket) it is in.
    project: u64,
    title: String,
    creator: u64,
    assignees: Vec<u64>,
    completed: bool,
}

impl Todo {
    fn json(&self) -> Value {
        let person = |id: u64| {
            let name = match id {
                HERDER => "herder",
                ALEX => "Alex Example",
                BOB => "Bob Example",
                _ => "Someone",
            };
            json!({ "id": id, "name": name })
        };
        json!({
            "id": self.id,
            "status": "active",
            "title": self.title,
            "content": self.title,
            "description": "<div>After signing in, the redirect drops next.</div>",
            "app_url": format!(
                "https://3.basecamp.com/{ACCOUNT}/buckets/{}/todos/{}",
                self.project, self.id
            ),
            "completed": self.completed,
            "bucket": {
                "id": self.project,
                "name": if self.project == BASECAMP_PROJECT { "Web app" } else { "Side project" },
            },
            "parent": { "id": 1, "name": "Bugs" },
            "creator": person(self.creator),
            "assignees": self.assignees.iter().map(|id| person(*id)).collect::<Vec<_>>(),
            "completion_subscribers": [],
            "due_on": null,
            "starts_on": null,
        })
    }
}

#[derive(Default)]
struct BasecampState {
    todos: Vec<Todo>,
    /// Each comment posted: the to-do, its HTML and the token that posted it.
    comments: Vec<(u64, String, String)>,
    /// Whether it refuses the token, as when it expired.
    refuse: bool,
}

/// A fake Basecamp 4 API.
#[derive(Clone)]
struct FakeBasecamp {
    base: String,
    state: Arc<Mutex<BasecampState>>,
}

impl FakeBasecamp {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(BasecampState::default()));
        let shared = Arc::clone(&state);
        let base = serve(move |request| basecamp_route(&shared, request));
        Self { base, state }
    }

    fn add(&self, id: u64, title: &str) {
        self.add_in(BASECAMP_PROJECT, id, title, vec![HERDER]);
    }

    /// Adds to-do `id` to `project`, assigned to `assignees`.
    fn add_in(&self, project: u64, id: u64, title: &str, assignees: Vec<u64>) {
        self.state.lock().unwrap().todos.push(Todo {
            id,
            project,
            title: title.into(),
            creator: ALEX,
            assignees,
            completed: false,
        });
    }

    fn todo(&self, id: u64) -> Todo {
        let state = self.state.lock().unwrap();
        state.todos.iter().find(|t| t.id == id).unwrap().clone()
    }

    fn change(&self, id: u64, change: impl FnOnce(&mut Todo)) {
        let mut state = self.state.lock().unwrap();
        change(state.todos.iter_mut().find(|t| t.id == id).unwrap());
    }

    /// The comments posted on to-do `id`, as text.
    fn comments(&self, id: u64) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .comments
            .iter()
            .filter(|(todo, _, _)| *todo == id)
            .map(|(_, html, _)| html.clone())
            .collect()
    }

    /// The token that posted each comment on to-do `id`.
    fn posters(&self, id: u64) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .comments
            .iter()
            .filter(|(todo, _, _)| *todo == id)
            .map(|(_, _, by)| by.trim_start_matches("Bearer ").to_owned())
            .collect()
    }
}

fn basecamp_route(state: &Mutex<BasecampState>, request: &Request) -> (u16, String) {
    let mut state = state.lock().unwrap();
    if state.refuse {
        return (401, String::new());
    }
    let root = format!("/{ACCOUNT}");
    let Some(path) = request.target.strip_prefix(&root) else {
        return (404, "{}".into());
    };
    let path = path.split('?').next().unwrap_or_default();
    if path == "/projects.json" {
        let projects = json!([
            {
                "id": BASECAMP_PROJECT,
                "name": "Web app",
                "dock": [
                    { "id": 76, "name": "message_board", "enabled": true },
                    { "id": 77, "name": "todoset", "enabled": true },
                ],
            },
            { "id": 5, "name": "Archive site", "dock": [] },
        ]);
        return (200, projects.to_string());
    }
    if let Some(person) = path
        .strip_prefix("/reports/todos/assigned/")
        .and_then(|rest| rest.strip_suffix(".json"))
    {
        let person: u64 = person.parse().unwrap();
        let todos: Vec<Value> = state
            .todos
            .iter()
            .filter(|todo| todo.assignees.contains(&person) && !todo.completed)
            .map(Todo::json)
            .collect();
        return (200, json!({ "todos": todos }).to_string());
    }
    let Some((project, rest)) = path
        .strip_prefix("/buckets/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return (404, "{}".into());
    };
    let project: u64 = project.parse().unwrap();
    let rest = &format!("/{rest}");
    if rest == "/todosets/77/todolists.json" {
        let lists = json!([{ "id": 1, "title": "Bugs" }, { "id": 2, "title": "Features" }]);
        return (200, lists.to_string());
    }
    if let Some(id) = rest
        .strip_prefix("/recordings/")
        .and_then(|rest| rest.strip_suffix("/comments.json"))
    {
        let id: u64 = id.parse().unwrap();
        if request.method == "POST" {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let content = body["content"].as_str().unwrap_or_default().to_owned();
            state
                .comments
                .push((id, content, request.authorization.clone()));
            return (201, json!({ "id": 1 }).to_string());
        }
        return (200, "[]".into());
    }
    if let Some(id) = rest
        .strip_prefix("/todos/")
        .and_then(|rest| rest.strip_suffix(".json"))
    {
        let id: u64 = id.parse().unwrap();
        let Some(todo) = state
            .todos
            .iter_mut()
            .find(|t| t.id == id && t.project == project)
        else {
            return (404, json!({ "error": "Not found" }).to_string());
        };
        if request.method == "PUT" {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            todo.assignees = body["assignee_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_u64().unwrap())
                .collect();
        }
        return (200, todo.json().to_string());
    }
    (404, "{}".into())
}

/// An issue on the fake Jira.
#[derive(Clone, Debug)]
struct Issue {
    key: String,
    summary: String,
    labels: Vec<String>,
    assignee: Option<String>,
    done: bool,
}

impl Issue {
    fn json(&self) -> Value {
        let user = |id: &str| json!({ "accountId": id, "displayName": id });
        json!({
            "id": format!("1{}", self.key.trim_start_matches("ENG-")),
            "key": self.key,
            "fields": {
                "summary": self.summary,
                "status": {
                    "name": if self.done { "Done" } else { "To Do" },
                    "statusCategory": { "key": if self.done { "done" } else { "new" } },
                },
                "labels": self.labels,
                "project": { "key": "ENG" },
                "reporter": user(JIRA_REPORTER),
                "assignee": self.assignee.as_deref().map(user),
                "updated": "2026-12-01T00:00:00.000+0000",
                "description": null,
                "attachment": [],
            },
        })
    }
}

#[derive(Default)]
struct JiraState {
    issues: Vec<Issue>,
    /// Each comment posted: the issue and its body.
    comments: Vec<(String, Value)>,
}

/// A fake Jira Cloud API, matching the default JQL: issues labelled `herder` or assigned to
/// the project connection's account.
#[derive(Clone)]
struct FakeJira {
    base: String,
    state: Arc<Mutex<JiraState>>,
}

impl FakeJira {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(JiraState::default()));
        let shared = Arc::clone(&state);
        let base = serve(move |request| jira_route(&shared, request));
        Self { base, state }
    }

    fn add(&self, key: &str, summary: &str) {
        self.state.lock().unwrap().issues.push(Issue {
            key: key.into(),
            summary: summary.into(),
            labels: vec!["herder".into()],
            assignee: None,
            done: false,
        });
    }

    fn issue(&self, key: &str) -> Issue {
        let state = self.state.lock().unwrap();
        state.issues.iter().find(|i| i.key == key).unwrap().clone()
    }

    /// The comments posted on `key`, as JSON text.
    fn comments(&self, key: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .comments
            .iter()
            .filter(|(issue, _)| issue == key)
            .map(|(_, body)| body.to_string())
            .collect()
    }
}

fn jira_route(state: &Mutex<JiraState>, request: &Request) -> (u16, String) {
    let mut state = state.lock().unwrap();
    let path = request.target.split('?').next().unwrap_or_default();
    if path == "/rest/api/3/search/jql" {
        let issues: Vec<Value> = state
            .issues
            .iter()
            .filter(|issue| {
                issue.labels.iter().any(|l| l == "herder")
                    || issue.assignee.as_deref() == Some(JIRA_HERDER)
            })
            .map(Issue::json)
            .collect();
        return (200, json!({ "issues": issues, "isLast": true }).to_string());
    }
    if path == "/rest/api/3/project/search" {
        let projects = json!({
            "values": [
                { "key": "OPS", "name": "Operations" },
                { "key": "ENG", "name": "Engineering" },
            ],
            "isLast": true,
        });
        return (200, projects.to_string());
    }
    let Some(rest) = path.strip_prefix("/rest/api/3/issue/") else {
        return (404, "{}".into());
    };
    let (key, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let missing = json!({ "errorMessages": ["Issue does not exist"] }).to_string();
    let Some(index) = state.issues.iter().position(|i| i.key == key) else {
        return (404, missing);
    };
    match (request.method.as_str(), tail) {
        ("GET", "") => (200, state.issues[index].json().to_string()),
        ("GET", "comment") => (200, json!({ "comments": [], "total": 0 }).to_string()),
        ("POST", "comment") => {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            state.comments.push((key.to_owned(), body));
            (201, json!({ "id": "1" }).to_string())
        }
        ("PUT", "assignee") => {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            state.issues[index].assignee = body["accountId"].as_str().map(str::to_owned);
            (204, String::new())
        }
        ("PUT", "") => {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            for change in body["update"]["labels"].as_array().into_iter().flatten() {
                if let Some(label) = change["remove"].as_str() {
                    state.issues[index].labels.retain(|l| l != label);
                }
            }
            (204, String::new())
        }
        _ => (404, "{}".into()),
    }
}

// ---------------------------------------------------------------------------------------------
// The hub and its hosts

struct Hub {
    _runtime: Runtime,
    addr: SocketAddr,
    fingerprint: String,
    auth: Arc<Auth>,
    store: Arc<Mutex<HubStore>>,
    key: SecretsKey,
    /// Its owner.
    alice: PersonId,
    /// Alice's client, signed in to it.
    client: Client,
}

impl Hub {
    /// Starts a hub on `dir` that polls quickly and calls `basecamp` for Basecamp's API, with
    /// alice its owner.
    async fn start(dir: &Path, basecamp: &str) -> Self {
        let runtime = Runtime::new();
        let (data, basecamp) = (dir.to_owned(), basecamp.to_owned());
        let (addr, fingerprint, auth, store) = runtime
            .run(async move {
                std::fs::create_dir_all(data.join("tls")).unwrap();
                let tls = Tls::load_or_create(&data.join("tls"), "hub").unwrap();
                let auth = Arc::new(Auth::open(&data).unwrap());
                let store = HubStore::open(data.join("hub.db")).unwrap();
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let addr = listener.local_addr().unwrap();
                let fingerprint = tls.fingerprint().to_owned();
                let host = Host {
                    id: HostId::new("hub"),
                    name: "hub".into(),
                };
                let server = Server::new(
                    tls,
                    Arc::clone(&auth),
                    store,
                    host,
                    LIVENESS_TIMEOUT,
                    Retention::default(),
                    Some(SecretsKey::new(&[7; 32])),
                );
                server.tracker_timing(Duration::from_millis(200), Duration::from_secs(1));
                server.use_basecamp_api(&basecamp);
                let store = server.store();
                tokio::spawn(server.run(vec![listener], CancellationToken::new()));
                (addr, fingerprint, auth, store)
            })
            .await;
        let (_, identity) =
            authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice-phone");
        let alice = auth.person_of(&identity.user_id).unwrap();
        let client = Client::open(dir.join("client").display().to_string(), "test".into()).unwrap();
        authenticator::sign_in(
            &auth,
            &client,
            vec![addr.to_string()],
            &fingerprint,
            "alice",
        )
        .await
        .unwrap();
        Self {
            _runtime: runtime,
            addr,
            fingerprint,
            auth,
            store,
            key: SecretsKey::new(&[7; 32]),
            alice,
            client,
        }
    }

    fn host_config(&self, host: &str) -> HubConfig {
        HubConfig::new(
            self.addr.to_string(),
            self.fingerprint.clone(),
            Some(self.auth.mint_host(host, PAIRING_TTL).unwrap().code),
        )
    }

    async fn send(&self, command: CommandBody) -> CommandResult {
        self.client.send(HostId::new("hub"), command).await.unwrap()
    }

    /// Turns `tracker`'s integration on and gives it a project connection made by alice,
    /// whose tokens' hub secret holds `secret`, as the hub keeps them.
    async fn connect(&self, tracker: Tracker, method: ConnectionMethod, secret: &str, link: Link) {
        let now = Timestamp::now();
        // Each tracker's project tokens are a secret of their own, as the hub names them.
        let name = format!("{}_PROJECT_TOKENS", tracker.as_str().to_ascii_uppercase());
        let sealed = self
            .key
            .seal("trackers", &name, &SecretValue::new(secret).unwrap())
            .unwrap();
        {
            let mut store = self.store.lock().unwrap();
            store.create_secret_set("trackers", now).unwrap();
            assert!(
                store
                    .put_secret("trackers", &name, "", &sealed, now)
                    .unwrap()
            );
            store
                .put_tracker_link(&TrackerLink {
                    tracker,
                    scope: ConnectionScope::Project,
                    person_id: self.alice.clone(),
                    method,
                    secret: format!("trackers/{name}").parse::<SecretRef>().unwrap(),
                    account_id: link.account_id,
                    account_name: link.account_name,
                    site: link.site,
                    connected_at: now,
                    error: None,
                })
                .unwrap();
        }
        let on = self
            .send(CommandBody::SetTrackerIntegration {
                tracker,
                enabled: true,
            })
            .await;
        assert!(matches!(
            on,
            CommandResult::TrackerIntegration {
                integration: TrackerIntegration { enabled: true, .. }
            }
        ));
    }

    /// Gives `person` their own connection to `tracker`, whose tokens' hub secret holds
    /// `secret`.
    fn connect_yours(&self, person: &PersonId, tracker: Tracker, secret: &str, link: Link) {
        let now = Timestamp::now();
        let name = "PERSON_TOKENS";
        let sealed = self
            .key
            .seal("trackers", name, &SecretValue::new(secret).unwrap())
            .unwrap();
        let mut store = self.store.lock().unwrap();
        // The project connection may have made the set already.
        let _ = store.create_secret_set("trackers", now);
        assert!(
            store
                .put_secret("trackers", name, "", &sealed, now)
                .unwrap()
        );
        store
            .put_tracker_link(&TrackerLink {
                tracker,
                scope: ConnectionScope::Yours,
                person_id: person.clone(),
                method: ConnectionMethod::Oauth,
                secret: format!("trackers/{name}").parse::<SecretRef>().unwrap(),
                account_id: link.account_id,
                account_name: link.account_name,
                site: link.site,
                connected_at: now,
                error: None,
            })
            .unwrap();
    }

    /// Enrolls `name` as a member of the hub, and their client, signed in to it.
    async fn member(&self, dir: &Path, name: &str) -> (PersonId, Client) {
        let (_, identity) =
            authenticator::enroll_known(&self.auth, name, Role::Member, &format!("fp-{name}"));
        let person = self.auth.person_of(&identity.user_id).unwrap();
        let client = Client::open(dir.join(name).display().to_string(), "test".into()).unwrap();
        authenticator::sign_in(
            &self.auth,
            &client,
            vec![self.addr.to_string()],
            &self.fingerprint,
            name,
        )
        .await
        .unwrap();
        (person, client)
    }

    /// Links `source` to the project, running `at_once` of its tasks at once with `template`.
    async fn link(&self, source: TaskSource, at_once: u32, template: &str) {
        let settings = ProjectTaskSettings {
            sources: vec![source],
            template: Some(template.into()),
            at_once,
            provider: Some(fake()),
            ..ProjectTaskSettings::new(project())
        };
        let set = self.send(CommandBody::SetTaskSettings { settings }).await;
        assert!(matches!(set, CommandResult::TaskSettings { .. }), "{set:?}");
    }

    async fn tasks(&self) -> Vec<TrackerTask> {
        match self.send(CommandBody::ListTasks).await {
            CommandResult::Tasks { tasks } => tasks,
            other => panic!("not tasks: {other:?}"),
        }
    }

    /// The agent's tasks once `ready` holds of them.
    async fn tasks_when(&self, ready: impl Fn(&[TrackerTask]) -> bool) -> Vec<TrackerTask> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let tasks = self.tasks().await;
            if ready(&tasks) {
                return tasks;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the tasks never got there: {tasks:#?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn integration(&self, tracker: Tracker) -> TrackerIntegration {
        match self
            .send(CommandBody::GetTrackerIntegration { tracker })
            .await
        {
            CommandResult::TrackerIntegration { integration } => integration,
            other => panic!("not the integration: {other:?}"),
        }
    }

    /// Waits until the hub lists `host` online.
    async fn online(&self, host: &str) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let online = self.client.machines().iter().any(|machine| {
                machine
                    .hosts
                    .iter()
                    .any(|h| h.host_id.as_str() == host && h.online)
            });
            if online {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{host} never came online"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// What a project connection is, on the tracker.
struct Link {
    account_id: String,
    account_name: String,
    site: String,
}

fn fake() -> Provider {
    Provider::Other("fake".into())
}

fn project() -> ProjectId {
    ProjectId::new("github.com/org/app")
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
}

/// A host daemon marked 24/7: the fake provider running `script` on one account and a clone
/// of the project, replicating to the hub; `owners` own it, the first being its first owner.
struct HostDaemon {
    runtime: Runtime,
    sessions: SessionManager,
    /// Each owner's user on the host, by name.
    owners: HashMap<String, UserId>,
}

impl HostDaemon {
    async fn start(dir: &Path, host: &str, owners: &[&str], script: &str, hub: HubConfig) -> Self {
        let runtime = Runtime::new();
        let (dir, host) = (dir.to_owned(), host.to_owned());
        let repo = dir.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let auth = Arc::new(Auth::open(&dir).unwrap());
        let mut users = HashMap::new();
        for owner in owners {
            let (_, identity) = authenticator::enroll_known(
                &auth,
                owner,
                Role::Owner,
                &format!("fp-{owner}-{host}"),
            );
            users.insert((*owner).to_owned(), identity.user_id);
        }
        let commands = Arc::new(HubCommands::default());
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/session")
            .join(script);
        let work = HubWorkConfig {
            always_on: true,
            ..HubWorkConfig::default()
        };
        let hub_work = HubWork::new(Arc::clone(&auth), dir.join("daemon.toml"), work);
        let sessions = runtime
            .run(async move {
                let mut adapters = Adapters::new();
                adapters.register(fake(), Arc::new(FakeAdapter::new(script)));
                let mut accounts = Accounts::new();
                accounts.insert(
                    AccountId::new("main"),
                    AccountConfig {
                        provider: fake(),
                        label: "main".into(),
                        config_dir: Some(dir.join("account-main")),
                        fallback: false,
                        endpoint: None,
                    },
                );
                let changed = Arc::new(Notify::new());
                let sink = Arc::new(WakeOnEvent {
                    next: Arc::new(Fanout::default()) as Arc<dyn EventSink>,
                    notify: Arc::clone(&changed),
                });
                let setup = Setup {
                    store: Store::open(dir.join("herder.db")).unwrap(),
                    adapters,
                    accounts,
                    sink,
                    turn_ids: Box::new(|| TurnId::new("turn")),
                    worktrees: Worktrees::new(dir.join("worktrees")),
                    attachments: dir.join("attachments"),
                    chats: dir.join("chats"),
                };
                let shutdown = CancellationToken::new();
                let sessions = SessionManager::open(setup, shutdown.clone()).await.unwrap();
                sessions
                    .set_projects(&[Project {
                        project_id: project(),
                        name: "app".into(),
                        paths: vec![repo.to_str().unwrap().to_owned()],
                        remote: None,
                        default_permission_mode: None,
                        default_account: None,
                        setup_command: None,
                        icon: None,
                        icon_uploaded: false,
                        icon_background: None,
                        private_artifacts: false,
                    }])
                    .await;
                sessions.run_hub_work(Arc::new(hub_work)).unwrap();
                let replicator = Replicator {
                    hub,
                    device: Replicator::device_key(&dir).unwrap(),
                    host: Host {
                        id: HostId::new(&host),
                        name: host.clone(),
                    },
                    sessions: sessions.clone(),
                    changed,
                    secrets: Arc::default(),
                    commands,
                    relayed: Arc::default(),
                    route: herder_daemon::hub::route::HubRoute::new(dir.clone(), None),
                };
                tokio::spawn(replicator.run(shutdown));
                sessions
            })
            .await;
        Self {
            runtime,
            sessions,
            owners: users,
        }
    }

    /// Runs `command` as the host's owner `owner`.
    async fn command(&self, owner: &str, command: CommandBody) -> CommandResult {
        let (sessions, by) = (self.sessions.clone(), self.owners[owner].clone());
        self.runtime
            .run(async move { sessions.handle(by, command).await.unwrap() })
            .await
    }

    /// Who created `session_id`, and its status.
    async fn session(&self, session_id: &SessionId) -> (Option<UserId>, SessionStatus) {
        let (sessions, id) = (self.sessions.clone(), session_id.clone());
        self.runtime
            .run(async move {
                let created = sessions.read_since(&id, 0, 1).await.unwrap()[0].by.clone();
                let status = sessions
                    .sessions()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|head| head.session_id == id)
                    .unwrap()
                    .status;
                (created, status)
            })
            .await
    }
}

fn basecamp_source() -> TaskSource {
    TaskSource {
        tracker: Tracker::Basecamp,
        tracker_project: BASECAMP_PROJECT.to_string(),
        name: "Web app".into(),
        filter: None,
        filter_name: None,
    }
}

fn jira_source() -> TaskSource {
    TaskSource {
        tracker: Tracker::Jira,
        tracker_project: "ENG".into(),
        name: "Engineering".into(),
        filter: None,
        filter_name: None,
    }
}

/// A Basecamp project connection as herder's person on the fake.
fn basecamp_link() -> Link {
    Link {
        account_id: HERDER.to_string(),
        account_name: "herder".into(),
        site: "Example Co".into(),
    }
}

/// A Basecamp connection's OAuth tokens, good for years.
fn basecamp_secret() -> String {
    basecamp_secret_with("bc-token")
}

/// A Basecamp connection's OAuth tokens with access token `token`, good for years.
fn basecamp_secret_with(token: &str) -> String {
    json!({
        "method": "oauth",
        "access_token": token,
        "expires_at": 4_102_444_800_u64,
        "place": ACCOUNT.to_string(),
        "redirect_uri": "https://hub.example.com/trackers/callback",
    })
    .to_string()
}

/// A Jira API token for the fake at `site`.
fn jira_secret(site: &str) -> String {
    json!({
        "method": "api_token",
        "site": site,
        "email": "herder@example.com",
        "token": "jira-token",
    })
    .to_string()
}

/// A Jira API token connection to the fake at `site`.
fn jira_link(site: &str) -> Link {
    Link {
        account_id: JIRA_HERDER.into(),
        account_name: "herder@example.com".into(),
        site: site.into(),
    }
}

fn state_of(tasks: &[TrackerTask], id: &str) -> Option<TaskState> {
    tasks
        .iter()
        .find(|task| task.task.task_id == id)
        .map(|task| task.state)
}

// ---------------------------------------------------------------------------------------------
// Tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_basecamp_task_for_the_agent_runs_writes_back_and_goes_back_to_its_creator() {
    let tmp = tempfile::tempdir().unwrap();
    let basecamp = FakeBasecamp::start();
    basecamp.add(11, "Fix the login redirect");
    let hub = Hub::start(&tmp.path().join("hub"), &basecamp.base).await;
    // Carol is the machine's first owner; alice, who made the project connection, the other.
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["carol", "alice"],
        "task_pr.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Basecamp,
        ConnectionMethod::Oauth,
        &basecamp_secret(),
        basecamp_link(),
    )
    .await;
    hub.link(basecamp_source(), 2, "{tracker}: {title}").await;

    let tasks = hub
        .tasks_when(|tasks| state_of(tasks, "11") == Some(TaskState::PrOpen))
        .await;
    let task = &tasks[0];
    assert_eq!(tasks.len(), 1);
    assert_eq!(task.title, "Fix the login redirect");
    assert_eq!(task.tracker_project_name, "Web app");
    assert_eq!(task.project_id, Some(project()));
    assert_eq!(task.host_id, Some(HostId::new("devbox")));
    assert_eq!(
        task.pr_url.as_deref(),
        Some("https://github.com/org/app/pull/7")
    );
    let session = task.session_id.clone().unwrap();
    let (created_by, _) = devbox.session(&session).await;
    assert_eq!(
        created_by,
        Some(devbox.owners["alice"].clone()),
        "the run acts for the owner who made the project connection, not the host's first owner"
    );

    // The pull request shows on the task as soon as the hub has it; the write-back follows.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while basecamp.todo(11).assignees != [ALEX] {
        assert!(tokio::time::Instant::now() < deadline, "never handed back");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let comments = basecamp.comments(11);
    assert_eq!(comments.len(), 2, "{comments:#?}");
    assert!(comments[0].contains("herder started working on this task"));
    assert!(comments[0].contains(&format!("session={session}")));
    assert!(comments[1].contains("https://github.com/org/app/pull/7"));
    assert!(
        comments[1].contains("Fixed the redirect"),
        "the summary is the final message"
    );
    assert_eq!(
        basecamp.todo(11).assignees,
        vec![ALEX],
        "handed back to its creator in place of herder"
    );

    // Assigned to herder again, it is never picked up on its own a second time.
    basecamp.change(11, |todo| todo.assignees = vec![HERDER]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let tasks = hub.tasks().await;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].session_id, Some(session));
    assert_eq!(basecamp.comments(11).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_runs_no_more_agent_tasks_at_once_than_it_allows() {
    let tmp = tempfile::tempdir().unwrap();
    let jira = FakeJira::start();
    for (key, summary) in [("ENG-1", "One"), ("ENG-2", "Two"), ("ENG-3", "Three")] {
        jira.add(key, summary);
    }
    let hub = Hub::start(&tmp.path().join("hub"), "http://127.0.0.1:9").await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["alice"],
        "task_hold.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Jira,
        ConnectionMethod::ApiToken,
        &jira_secret(&jira.base),
        jira_link(&jira.base),
    )
    .await;
    hub.link(jira_source(), 2, "Hold the machine.").await;

    let running = |tasks: &[TrackerTask]| {
        tasks
            .iter()
            .filter(|task| task.state == TaskState::Running && task.session_id.is_some())
            .count()
    };
    let tasks = hub.tasks_when(|tasks| running(tasks) == 2).await;
    assert_eq!(tasks.len(), 3, "every task is picked up");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let tasks = hub.tasks().await;
    assert_eq!(running(&tasks), 2);
    assert_eq!(
        state_of(&tasks, "ENG-3"),
        Some(TaskState::Queued),
        "the third waits, the last picked up"
    );

    // Room for a third, it starts.
    let settings = ProjectTaskSettings {
        sources: vec![jira_source()],
        template: Some("Hold the machine.".into()),
        at_once: 3,
        provider: Some(fake()),
        ..ProjectTaskSettings::new(project())
    };
    hub.send(CommandBody::SetTaskSettings { settings }).await;
    hub.tasks_when(|tasks| running(tasks) == 3).await;
    drop(devbox);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_without_a_pull_request_is_tried_again_then_reported_and_handed_back() {
    let tmp = tempfile::tempdir().unwrap();
    let jira = FakeJira::start();
    jira.add("ENG-7", "Crash on start");
    let hub = Hub::start(&tmp.path().join("hub"), "http://127.0.0.1:9").await;
    let _devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["alice"],
        "task_no_pr.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Jira,
        ConnectionMethod::ApiToken,
        &jira_secret(&jira.base),
        jira_link(&jira.base),
    )
    .await;
    hub.link(jira_source(), 2, "{tracker}: {title}").await;

    let tasks = hub
        .tasks_when(|tasks| state_of(tasks, "ENG-7") == Some(TaskState::Failed))
        .await;
    assert_eq!(
        tasks[0].message.as_deref(),
        Some("it ended without a pull request")
    );
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while jira.comments("ENG-7").len() < 3 {
        assert!(tokio::time::Instant::now() < deadline, "never reported");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let comments = jira.comments("ENG-7");
    assert_eq!(comments.len(), 3, "{comments:#?}");
    assert!(comments[0].contains("herder started working on this task"));
    assert!(comments[1].contains("herder is trying this task again"));
    assert!(comments[2].contains("herder could not finish this task"));
    assert!(comments[2].contains("ended without a pull request"));
    assert!(comments[2].contains("I could not reproduce the crash."));
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let issue = jira.issue("ENG-7");
        if issue.assignee.as_deref() == Some(JIRA_REPORTER) && issue.labels.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never handed back: {issue:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let runs = {
        let store = hub.store.lock().unwrap();
        store.task_runs(Tracker::Jira, "ENG-7").unwrap()
    };
    assert_eq!(runs.len(), 2, "tried once more, and no more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_closed_during_its_run_keeps_running_and_gets_no_more_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let basecamp = FakeBasecamp::start();
    basecamp.add(21, "Fix the login redirect");
    let hub = Hub::start(&tmp.path().join("hub"), &basecamp.base).await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["alice"],
        "task_hold.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Basecamp,
        ConnectionMethod::Oauth,
        &basecamp_secret(),
        basecamp_link(),
    )
    .await;
    hub.link(basecamp_source(), 2, "Hold the machine.").await;

    let tasks = hub
        .tasks_when(|tasks| {
            tasks
                .first()
                .is_some_and(|t| t.state == TaskState::Running && t.session_id.is_some())
        })
        .await;
    let session = tasks[0].session_id.clone().unwrap();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while basecamp.comments(21).is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "no start comment");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Someone completes it in Basecamp while the agent works.
    basecamp.change(21, |todo| todo.completed = true);
    hub.tasks_when(|tasks| state_of(tasks, "21") == Some(TaskState::ClosedInTracker))
        .await;
    assert_eq!(
        devbox.session(&session).await.1,
        SessionStatus::Running,
        "its run carries on"
    );

    // The run ends without a pull request: no retry, no comment, no hand back.
    devbox
        .command(
            "alice",
            CommandBody::Interrupt {
                session_id: session.clone(),
            },
        )
        .await;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let runs = {
            let store = hub.store.lock().unwrap();
            store.task_runs(Tracker::Basecamp, "21").unwrap()
        };
        if runs[0].state.is_final() && runs[0].message.is_some() {
            assert_eq!(runs.len(), 1, "a task closed in tracker is not tried again");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never ended: {runs:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(basecamp.comments(21).len(), 1, "only the start was posted");
    assert_eq!(basecamp.todo(21).assignees, vec![HERDER], "not handed back");
    assert_eq!(
        state_of(&hub.tasks().await, "21"),
        Some(TaskState::ClosedInTracker)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_poll_shows_on_the_integration_until_one_succeeds() {
    let tmp = tempfile::tempdir().unwrap();
    let basecamp = FakeBasecamp::start();
    basecamp.state.lock().unwrap().refuse = true;
    let hub = Hub::start(&tmp.path().join("hub"), &basecamp.base).await;
    hub.connect(
        Tracker::Basecamp,
        ConnectionMethod::Oauth,
        &basecamp_secret(),
        basecamp_link(),
    )
    .await;
    hub.link(basecamp_source(), 2, "Hold the machine.").await;

    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let error = loop {
        if let Some(error) = hub.integration(Tracker::Basecamp).await.error {
            break error;
        }
        assert!(tokio::time::Instant::now() < deadline, "no error shown");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(error.contains("connect Basecamp again"), "{error}");
    let integration = hub.integration(Tracker::Basecamp).await;
    let connection = integration
        .project_connection
        .expect("the project connection");
    assert_eq!(connection.account_name, "herder");
    assert_eq!(connection.connected_by, hub.alice);

    basecamp.state.lock().unwrap().refuse = false;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while hub.integration(Tracker::Basecamp).await.error.is_some() {
        assert!(tokio::time::Instant::now() < deadline, "the error stayed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Settings the hub cannot run are refused.
    let settings = ProjectTaskSettings {
        at_once: 0,
        ..ProjectTaskSettings::new(project())
    };
    let refused = hub
        .client
        .send(
            HostId::new("hub"),
            CommandBody::SetTaskSettings { settings },
        )
        .await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info }) if info.code == ErrorCode::BadRequest),
        "{refused:?}"
    );
    let taken = ProjectTaskSettings {
        sources: vec![basecamp_source()],
        ..ProjectTaskSettings::new(ProjectId::new("github.com/org/other"))
    };
    let refused = hub
        .client
        .send(
            HostId::new("hub"),
            CommandBody::SetTaskSettings { settings: taken },
        )
        .await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info }) if info.code == ErrorCode::Conflict),
        "{refused:?}"
    );
}

/// Bob's own Basecamp connection, as his person on the fake.
fn bob_link() -> Link {
    Link {
        account_id: BOB.to_string(),
        account_name: "Bob Example".into(),
        site: "Example Co".into(),
    }
}

async fn tasks_of(client: &Client) -> Vec<TrackerTask> {
    match client
        .send(HostId::new("hub"), CommandBody::ListTasks)
        .await
        .unwrap()
    {
        CommandResult::Tasks { tasks } => tasks,
        other => panic!("not tasks: {other:?}"),
    }
}

async fn start(
    client: &Client,
    tracker: Tracker,
    task_id: &str,
    project_id: Option<ProjectId>,
) -> Result<TrackerTask, herder_client_core::Error> {
    let started = client
        .send(
            HostId::new("hub"),
            CommandBody::StartTask {
                tracker,
                task_id: task_id.into(),
                project_id,
            },
        )
        .await?;
    match started {
        CommandResult::Task { task } => Ok(task),
        other => panic!("not a task: {other:?}"),
    }
}

/// Waits until to-do `id` has `count` comments.
async fn comments_when(basecamp: &FakeBasecamp, id: u64, count: usize) {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while basecamp.comments(id).len() < count {
        assert!(
            tokio::time::Instant::now() < deadline,
            "to-do {id} never got {count} comments: {:#?}",
            basecamp.comments(id)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_starts_their_linked_and_unlinked_tasks_by_hand() {
    let tmp = tempfile::tempdir().unwrap();
    let basecamp = FakeBasecamp::start();
    // Bob's: one in the linked project, one in a project no herder project takes tasks from,
    // and one he shares with the agent.
    basecamp.add_in(BASECAMP_PROJECT, 41, "Tidy the settings page", vec![BOB]);
    basecamp.add_in(SIDE_PROJECT, 42, "Write the release notes", vec![BOB]);
    basecamp.add_in(
        BASECAMP_PROJECT,
        43,
        "Fix the login redirect",
        vec![HERDER, BOB],
    );
    let hub = Hub::start(&tmp.path().join("hub"), &basecamp.base).await;
    let (bob, bob_client) = hub.member(tmp.path(), "bob").await;
    let devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["alice", "bob"],
        "task_pr_any.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Basecamp,
        ConnectionMethod::Oauth,
        &basecamp_secret(),
        basecamp_link(),
    )
    .await;
    hub.connect_yours(
        &bob,
        Tracker::Basecamp,
        &basecamp_secret_with("bob-token"),
        bob_link(),
    );
    hub.link(basecamp_source(), 2, "Do the task.").await;

    // Bob sees his own two, then the agent's, which is his too, once.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let tasks = loop {
        let tasks = tasks_of(&bob_client).await;
        let picked = tasks
            .iter()
            .any(|t| t.section == TaskSection::ForTheAgent && t.task.task_id == "43");
        if picked {
            break tasks;
        }
        assert!(tokio::time::Instant::now() < deadline, "{tasks:#?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let ids: Vec<&str> = tasks.iter().map(|t| t.task.task_id.as_str()).collect();
    assert_eq!(ids, ["41", "42", "43"], "{tasks:#?}");
    assert_eq!(tasks[0].section, TaskSection::AssignedToMe);
    assert_eq!(tasks[0].project_id, Some(project()));
    assert_eq!(tasks[0].tracker_project_name, "Web app");
    assert_eq!(tasks[0].state, TaskState::New);
    assert_eq!(tasks[1].section, TaskSection::AssignedToMe);
    assert_eq!(
        tasks[1].project_id, None,
        "no source links the side project"
    );
    assert_eq!(tasks[1].tracker_project, SIDE_PROJECT.to_string());
    assert_eq!(tasks[1].tracker_project_name, "Side project");
    assert_eq!(tasks[2].section, TaskSection::ForTheAgent);
    let alices: Vec<String> = hub
        .tasks()
        .await
        .into_iter()
        .map(|t| t.task.task_id)
        .collect();
    assert_eq!(alices, ["43"], "alice has no connection of her own");

    // A task no herder project takes needs one named.
    let refused = start(&bob_client, Tracker::Basecamp, "42", None).await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info })
            if info.code == ErrorCode::BadRequest && info.message.contains("Side project")),
        "{refused:?}"
    );

    let linked = start(&bob_client, Tracker::Basecamp, "41", None)
        .await
        .unwrap();
    assert_eq!(linked.state, TaskState::Queued);
    assert_eq!(linked.section, TaskSection::AssignedToMe);
    assert_eq!(linked.project_id, Some(project()));
    let unlinked = start(&bob_client, Tracker::Basecamp, "42", Some(project()))
        .await
        .unwrap();
    assert_eq!(unlinked.state, TaskState::Queued);
    assert_eq!(unlinked.project_id, None);

    comments_when(&basecamp, 41, 2).await;
    comments_when(&basecamp, 42, 2).await;
    comments_when(&basecamp, 43, 2).await;
    assert_eq!(
        basecamp.posters(41),
        ["bc-token", "bc-token"],
        "the project connection posts on a linked project"
    );
    assert_eq!(
        basecamp.posters(42),
        ["bob-token", "bob-token"],
        "bob's own connection posts on a project no herder project takes"
    );
    assert_eq!(basecamp.posters(43), ["bc-token", "bc-token"]);
    let comments = basecamp.comments(42);
    assert!(comments[0].contains("herder started working on this task"));
    assert!(comments[1].contains("https://github.com/org/app/pull/7"));
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while basecamp.todo(42).assignees != [ALEX] {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never handed back to its creator"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    for id in ["41", "42"] {
        let (run, spec) = {
            let store = hub.store.lock().unwrap();
            let run = store.task_runs(Tracker::Basecamp, id).unwrap().remove(0);
            let spec = store.task_run(&run.run_id).unwrap().unwrap();
            (run, spec)
        };
        assert!(spec.by_hand);
        assert_eq!(spec.person_id, bob);
        assert_eq!(spec.project_id, project());
        let (created_by, _) = devbox.session(&run.session_id.unwrap()).await;
        assert_eq!(
            created_by,
            Some(devbox.owners["bob"].clone()),
            "a run started by hand acts for who started it"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_runs_a_task_again_after_the_agent_ran_it() {
    let tmp = tempfile::tempdir().unwrap();
    let jira = FakeJira::start();
    jira.add("ENG-9", "Flaky test");
    let hub = Hub::start(&tmp.path().join("hub"), "http://127.0.0.1:9").await;
    let _devbox = HostDaemon::start(
        &tmp.path().join("devbox"),
        "devbox",
        &["alice"],
        "task_pr_any.jsonl",
        hub.host_config("devbox"),
    )
    .await;
    hub.online("devbox").await;
    hub.connect(
        Tracker::Jira,
        ConnectionMethod::ApiToken,
        &jira_secret(&jira.base),
        jira_link(&jira.base),
    )
    .await;
    hub.link(jira_source(), 2, "Do the task.").await;

    let tasks = hub
        .tasks_when(|tasks| state_of(tasks, "ENG-9") == Some(TaskState::PrOpen))
        .await;
    let first = tasks[0].session_id.clone().unwrap();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while jira.comments("ENG-9").len() < 2 || !jira.issue("ENG-9").labels.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never handed back");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Handed back, it is no longer the agent's; Start runs it again all the same.
    let started = start(&hub.client, Tracker::Jira, "ENG-9", None)
        .await
        .unwrap();
    assert_eq!(started.state, TaskState::Queued);
    assert_eq!(started.section, TaskSection::ForTheAgent);
    assert_eq!(started.project_id, Some(project()));
    let refused = start(&hub.client, Tracker::Jira, "ENG-9", None).await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info }) if info.code == ErrorCode::Conflict),
        "a task whose run is going does not start again: {refused:?}"
    );

    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while jira.comments("ENG-9").len() < 4 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the second run never wrote back: {:#?}",
            jira.comments("ENG-9")
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let comments = jira.comments("ENG-9");
    assert!(comments[2].contains("herder started working on this task"));
    assert!(comments[3].contains("herder opened a pull request"));
    let tasks = hub
        .tasks_when(|tasks| {
            tasks[0].state == TaskState::PrOpen && tasks[0].session_id.as_ref() != Some(&first)
        })
        .await;
    assert_eq!(tasks.len(), 1);
    let runs = {
        let store = hub.store.lock().unwrap();
        store.task_runs(Tracker::Jira, "ENG-9").unwrap()
    };
    assert_eq!(runs.len(), 2, "the agent's run and the one started by hand");
    let spec = hub.store.lock().unwrap().task_run(&runs[0].run_id).unwrap();
    assert!(spec.is_some_and(|spec| spec.by_hand && spec.person_id == hub.alice));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_lists_the_tracker_projects_to_pick_sources_from() {
    let tmp = tempfile::tempdir().unwrap();
    let basecamp = FakeBasecamp::start();
    let jira = FakeJira::start();
    let hub = Hub::start(&tmp.path().join("hub"), &basecamp.base).await;
    let list = |tracker| CommandBody::ListTrackerProjects { tracker };

    let refused = hub
        .client
        .send(HostId::new("hub"), list(Tracker::Jira))
        .await;
    assert!(
        matches!(&refused, Err(herder_client_core::Error::Rejected { info }) if info.code == ErrorCode::Unsupported),
        "no project connection yet: {refused:?}"
    );

    hub.connect(
        Tracker::Basecamp,
        ConnectionMethod::Oauth,
        &basecamp_secret(),
        basecamp_link(),
    )
    .await;
    hub.connect(
        Tracker::Jira,
        ConnectionMethod::ApiToken,
        &jira_secret(&jira.base),
        jira_link(&jira.base),
    )
    .await;
    let projects = |result| match result {
        CommandResult::TrackerProjects { projects } => projects,
        other => panic!("not projects: {other:?}"),
    };
    let list_of = |id: &str, name: &str| TrackerList {
        id: id.into(),
        name: name.into(),
    };
    assert_eq!(
        projects(hub.send(list(Tracker::Basecamp)).await),
        vec![
            TrackerProject {
                id: "5".into(),
                name: "Archive site".into(),
                lists: Vec::new(),
            },
            TrackerProject {
                id: BASECAMP_PROJECT.to_string(),
                name: "Web app".into(),
                lists: vec![list_of("1", "Bugs"), list_of("2", "Features")],
            },
        ],
        "by name, each with its to-do lists"
    );
    assert_eq!(
        projects(hub.send(list(Tracker::Jira)).await),
        vec![
            TrackerProject {
                id: "ENG".into(),
                name: "Engineering".into(),
                lists: Vec::new(),
            },
            TrackerProject {
                id: "OPS".into(),
                name: "Operations".into(),
                lists: Vec::new(),
            },
        ]
    );
}
