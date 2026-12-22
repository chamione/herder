//! The client against a fake Basecamp on localhost that answers with recorded responses.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use super::*;

const ACCOUNT: u64 = 999_999_999;
const TOKEN: &str = "test-token";
const HERDER: u64 = 1_049_715_915;
const ALEX: u64 = 1_049_715_913;
const SAM: u64 = 1_049_715_914;
const PROJECT: u64 = 2_085_958_499;
const LIST: u64 = 1_069_479_424;
const TODO: u64 = 1_069_479_520;

const PROFILE: &str = include_str!("../fixtures/basecamp/profile.json");
const ASSIGNED_1: &str = include_str!("../fixtures/basecamp/assigned-1.json");
const ASSIGNED_2: &str = include_str!("../fixtures/basecamp/assigned-2.json");
const GROUPS: &str = include_str!("../fixtures/basecamp/groups.json");
const TODO_JSON: &str = include_str!("../fixtures/basecamp/todo.json");
const COMMENTS_1: &str = include_str!("../fixtures/basecamp/comments-1.json");
const COMMENTS_2: &str = include_str!("../fixtures/basecamp/comments-2.json");
const COMMENT_CREATED: &str = include_str!("../fixtures/basecamp/comment-created.json");
const ERROR_404: &str = include_str!("../fixtures/basecamp/error-404.json");

/// A request the fake received.
#[derive(Debug, Clone)]
struct Request {
    method: String,
    target: String,
    head: String,
    body: String,
}

/// An answer: status line, extra headers, body.
type Answer = (&'static str, Vec<(String, String)>, String);

/// A fake Basecamp on localhost, answering with `route`, keeping every request.
struct Fake {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Fake {
    fn start(route: impl Fn(&Request, &str) -> Answer + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        let root = format!("{base}/{ACCOUNT}");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = read_request(&mut stream);
                kept.lock().unwrap().push(request.clone());
                let (status, headers, body) = if request
                    .head
                    .contains(&format!("authorization: Bearer {TOKEN}"))
                {
                    route(&request, &root)
                } else {
                    ("401 Unauthorized", Vec::new(), String::new())
                };
                let mut answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    answer.push_str(&format!("{name}: {value}\r\n"));
                }
                answer.push_str("\r\n");
                answer.push_str(&body);
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        Self { base, requests }
    }

    fn client(&self) -> Client {
        Client::at(&self.base, ACCOUNT, SecretValue::new(TOKEN).unwrap())
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut words = first.split_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let target = words.next().unwrap_or_default().to_owned();
    let mut head = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        // Header names in lower case, so the checks need not care how ureq writes them.
        let line = match line.split_once(':') {
            Some((name, value)) => format!("{}:{value}", name.to_ascii_lowercase()),
            None => line,
        };
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        head.push_str(&line);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        method,
        target,
        head,
        body: String::from_utf8(body).unwrap(),
    }
}

fn ok(body: &str) -> Answer {
    ("200 OK", Vec::new(), body.to_owned())
}

/// A page of a list, with a `Link` to `next`.
fn page(body: &str, next: &str) -> Answer {
    (
        "200 OK",
        vec![("Link".to_owned(), format!("<{next}>; rel=\"next\""))],
        body.to_owned(),
    )
}

/// Basecamp with the recorded answers.
fn basecamp() -> Fake {
    Fake::start(|request, root| {
        let target = request.target.as_str();
        let path = target
            .strip_prefix(&format!("/{ACCOUNT}"))
            .unwrap_or_default();
        let assigned = format!("/reports/todos/assigned/{HERDER}.json");
        let comments = format!("/buckets/{PROJECT}/recordings/{TODO}/comments.json");
        match (request.method.as_str(), path) {
            ("GET", "/my/profile.json") => ok(PROFILE),
            ("GET", p) if p == assigned => page(ASSIGNED_1, &format!("{root}{assigned}?page=2")),
            ("GET", p) if p == format!("{assigned}?page=2") => ok(ASSIGNED_2),
            ("GET", p) if p == format!("/buckets/{PROJECT}/todolists/{LIST}/groups.json") => {
                ok(GROUPS)
            }
            ("GET", p) if p == format!("/buckets/{PROJECT}/todos/{TODO}.json") => ok(TODO_JSON),
            ("GET", p) if p == comments => page(COMMENTS_1, &format!("{root}{comments}?page=2")),
            ("GET", p) if p == format!("{comments}?page=2") => ok(COMMENTS_2),
            ("POST", p) if p == comments => ("201 Created", Vec::new(), COMMENT_CREATED.into()),
            ("PUT", p) if p == format!("/buckets/{PROJECT}/todos/{TODO}.json") => ok(TODO_JSON),
            _ => ("404 Not Found", Vec::new(), ERROR_404.into()),
        }
    })
}

fn ids(todos: &[TodoSummary]) -> Vec<u64> {
    todos.iter().map(|todo| todo.id).collect()
}

#[test]
fn sends_the_user_agent_basecamp_requires_and_the_token() {
    let fake = basecamp();
    let me = fake.client().me().unwrap();
    assert_eq!(
        me,
        Person {
            id: HERDER,
            name: "herder".into()
        }
    );
    let request = &fake.requests()[0];
    assert_eq!(request.target, format!("/{ACCOUNT}/my/profile.json"));
    assert!(
        request
            .head
            .contains("user-agent: herder (https://github.com/herder-sh/herder)\r\n"),
        "{}",
        request.head
    );
}

#[test]
fn lists_assigned_todos_across_every_page() {
    let fake = basecamp();
    let todos = fake.client().assigned_todos(HERDER).unwrap();
    assert_eq!(
        ids(&todos),
        [1_069_479_520, 1_069_479_521, 1_069_479_600, 1_069_479_530]
    );
    let first = &todos[0];
    assert_eq!(first.title, "Fix the login redirect");
    assert_eq!(first.project, PROJECT);
    assert_eq!(first.project_name, "Example web app");
    assert_eq!(first.list, LIST);
    assert_eq!(
        first.url,
        format!("https://3.basecamp.com/{ACCOUNT}/buckets/{PROJECT}/todos/{TODO}")
    );
    assert_eq!(first.creator.id, ALEX);
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn lists_assigned_todos_in_a_project() {
    let fake = basecamp();
    let source = Source {
        project: PROJECT,
        list: None,
    };
    let todos = fake.client().assigned_todos_in(HERDER, source).unwrap();
    assert_eq!(ids(&todos), [1_069_479_520, 1_069_479_521, 1_069_479_530]);
}

#[test]
fn lists_assigned_todos_in_a_list_and_its_groups() {
    let fake = basecamp();
    let source = Source {
        project: PROJECT,
        list: Some(LIST),
    };
    let todos = fake.client().assigned_todos_in(HERDER, source).unwrap();
    // The first is in the list, the second in its Design group; the one in Operations is not.
    assert_eq!(ids(&todos), [1_069_479_520, 1_069_479_521]);
}

#[test]
fn reads_a_todo_with_comments_and_attachments() {
    let fake = basecamp();
    let todo = fake.client().todo(PROJECT, TODO).unwrap();
    assert_eq!(todo.title, "Fix the login redirect");
    assert_eq!(
        todo.creator,
        Person {
            id: ALEX,
            name: "Alex Example".into()
        }
    );
    assert_eq!(
        todo.assignees.iter().map(|p| p.id).collect::<Vec<_>>(),
        [HERDER, SAM]
    );
    assert!(!todo.completed);
    assert_eq!(todo.status, "active");
    assert_eq!(
        todo.description,
        "After signing in, the redirect drops the next parameter & lands on the home page.\n\
         Steps:\n\
         1. Open the settings page (https://app.example.com/settings)\n\
         2. Sign in again\n\
         Sam Example saw it first.\n\
         [redirect.png]\n\
         GET /login?next=/settings\n  302 -> /"
    );
    assert_eq!(
        todo.comments
            .iter()
            .map(|c| (c.creator.name.as_str(), c.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Sam Example", "Here is the server log.\n[server.log]"),
            ("Alex Example", "Only on Safari, I think."),
        ]
    );
    assert_eq!(
        todo.attachments,
        [
            Attachment {
                name: "redirect.png".into(),
                url: format!(
                    "https://storage.3.basecamp.com/{ACCOUNT}/blobs/0f2c/download/redirect.png"
                ),
            },
            Attachment {
                name: "server.log".into(),
                url: format!(
                    "https://storage.3.basecamp.com/{ACCOUNT}/blobs/7a1d/download/server.log"
                ),
            },
        ]
    );
}

#[test]
fn posts_a_comment_as_rich_text() {
    let fake = basecamp();
    fake.client()
        .comment(
            PROJECT,
            TODO,
            "herder opened https://github.com/example/app/pull/7.\n\nFixed <redirect> & tests",
        )
        .unwrap();
    let request = fake.requests().pop().unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.target,
        format!("/{ACCOUNT}/buckets/{PROJECT}/recordings/{TODO}/comments.json")
    );
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(
        body,
        json!({ "content":
            "<div>herder opened <a href=\"https://github.com/example/app/pull/7\">\
             https://github.com/example/app/pull/7</a>.</div>\
             <div><br></div>\
             <div>Fixed &lt;redirect&gt; &amp; tests</div>" })
    );
}

#[test]
fn reassigns_keeping_the_other_fields() {
    let fake = basecamp();
    fake.client().reassign(PROJECT, TODO, HERDER, ALEX).unwrap();
    let request = fake.requests().pop().unwrap();
    assert_eq!(request.method, "PUT");
    let body: Value = serde_json::from_str(&request.body).unwrap();
    let recorded: Value = serde_json::from_str(TODO_JSON).unwrap();
    assert_eq!(body["assignee_ids"], json!([SAM, ALEX]));
    assert_eq!(body["completion_subscriber_ids"], json!([ALEX]));
    assert_eq!(body["content"], recorded["content"]);
    assert_eq!(body["description"], recorded["description"]);
    assert_eq!(body["due_on"], json!("2026-12-31"));
    assert_eq!(body["starts_on"], Value::Null);
    assert_eq!(body["notify"], json!(true));
}

#[test]
fn reassigning_to_an_assignee_does_not_repeat_them() {
    let fake = basecamp();
    fake.client().reassign(PROJECT, TODO, HERDER, SAM).unwrap();
    let body: Value = serde_json::from_str(&fake.requests().pop().unwrap().body).unwrap();
    assert_eq!(body["assignee_ids"], json!([SAM]));
}

#[test]
fn waits_out_a_short_rate_limit() {
    let tries = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&tries);
    let fake = Fake::start(move |_, _| {
        let mut tries = counted.lock().unwrap();
        *tries += 1;
        if *tries == 1 {
            (
                "429 Too Many Requests",
                vec![("Retry-After".into(), "0".into())],
                String::new(),
            )
        } else {
            ok(PROFILE)
        }
    });
    assert_eq!(fake.client().me().unwrap().id, HERDER);
    assert_eq!(*tries.lock().unwrap(), 2);
}

#[test]
fn a_long_rate_limit_fails_at_once() {
    let fake = Fake::start(|_, _| {
        (
            "429 Too Many Requests",
            vec![("Retry-After".into(), "3600".into())],
            String::new(),
        )
    });
    assert_eq!(
        fake.client().me(),
        Err(Error::RateLimited {
            retry_after: Duration::from_secs(3600)
        })
    );
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn a_rate_limit_that_lasts_fails_after_the_last_try() {
    let fake = Fake::start(|_, _| {
        (
            "429 Too Many Requests",
            vec![("Retry-After".into(), "0".into())],
            String::new(),
        )
    });
    assert!(matches!(fake.client().me(), Err(Error::RateLimited { .. })));
    assert_eq!(fake.requests().len(), TRIES);
}

#[test]
fn errors_are_typed() {
    let fake = basecamp();
    let refused = Client::at(&fake.base, ACCOUNT, SecretValue::new("expired").unwrap());
    assert_eq!(refused.me(), Err(Error::Unauthorized));
    assert_eq!(
        fake.client().todo(PROJECT, 1),
        Err(Error::NotFound("to-do 1".into()))
    );
    let fake = Fake::start(|request, _| match request.method.as_str() {
        "POST" => ("403 Forbidden", Vec::new(), String::new()),
        _ => (
            "500 Internal Server Error",
            Vec::new(),
            r#"{"status":500,"error":"Internal Server Error"}"#.into(),
        ),
    });
    assert!(matches!(
        fake.client().comment(PROJECT, TODO, "hi"),
        Err(Error::Forbidden(_))
    ));
    assert_eq!(
        fake.client().me(),
        Err(Error::Status {
            what: "your profile".into(),
            status: 500,
            message: "Internal Server Error".into()
        })
    );
    let unreachable = Client::at(
        "http://127.0.0.1:1",
        ACCOUNT,
        SecretValue::new(TOKEN).unwrap(),
    );
    assert!(matches!(unreachable.me(), Err(Error::Unreachable(_))));
}

#[test]
fn never_follows_a_page_outside_the_account() {
    let fake = Fake::start(|_, _| page("[]", "https://elsewhere.example.com/steal"));
    assert!(matches!(
        fake.client().todo(PROJECT, TODO),
        Err(Error::Unexpected { .. })
    ));
}

#[test]
fn reads_link_headers() {
    assert_eq!(
        next_page(r#"<https://3.basecampapi.com/1/x.json?page=2>; rel="next""#).as_deref(),
        Some("https://3.basecampapi.com/1/x.json?page=2")
    );
    assert_eq!(
        next_page(r#"<https://a/1>; rel="prev", <https://a/3>; rel="next""#).as_deref(),
        Some("https://a/3")
    );
    assert_eq!(next_page(r#"<https://a/1>; rel="prev""#), None);
}

#[test]
fn rich_text_becomes_plain_text() {
    let text = |html: &str| html_to_text(html).text;
    assert_eq!(text(""), "");
    assert_eq!(text("plain"), "plain");
    assert_eq!(text("<div>a<br>b</div><div>c</div>"), "a\nb\nc");
    assert_eq!(text("<div>a</div><div><br></div><div>b</div>"), "a\n\nb");
    assert_eq!(text("<ul><li>one</li><li>two</li></ul>"), "- one\n- two");
    assert_eq!(
        text("<a href=\"https://x.io\">https://x.io</a>"),
        "https://x.io"
    );
    assert_eq!(
        text("<div>x &lt;y&gt; &#8212; &#x2713; &bogus;</div>"),
        "x <y> \u{2014} \u{2713} &bogus;"
    );
    assert_eq!(text("<div>a   <em>b</em>\n c</div>"), "a b c");
}
