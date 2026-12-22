//! The client against a fake Jira on localhost that answers with recorded Jira responses.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::{Value, json};

use super::*;

const SEARCH_PAGE_1: &str = include_str!("fixtures/search-page-1.json");
const SEARCH_PAGE_2: &str = include_str!("fixtures/search-page-2.json");
const SEARCH_EMPTY: &str = include_str!("fixtures/search-empty.json");
const ISSUE: &str = include_str!("fixtures/issue.json");
const COMMENTS_PAGE_1: &str = include_str!("fixtures/comments-page-1.json");
const COMMENTS_PAGE_2: &str = include_str!("fixtures/comments-page-2.json");
const COMMENT_CREATED: &str = include_str!("fixtures/comment-created.json");
const ERROR_INVALID_JQL: &str = include_str!("fixtures/error-invalid-jql.json");
const ERROR_ISSUE_MISSING: &str = include_str!("fixtures/error-issue-missing.json");
const ERROR_ASSIGNEE: &str = include_str!("fixtures/error-assignee.json");

/// A request the fake got.
#[derive(Debug)]
struct Request {
    method: String,
    /// The path and query.
    target: String,
    authorization: String,
    body: Value,
}

/// An answer the fake gives once, to the first request for its method and path.
struct Reply {
    method: &'static str,
    path: String,
    status: &'static str,
    headers: &'static str,
    body: String,
}

/// A fake Jira: it answers each request with the first reply queued for its method and path,
/// and 404 when there is none.
struct FakeJira {
    url: String,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeJira {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let replies = Arc::new(Mutex::new(VecDeque::<Reply>::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (queued, seen) = (Arc::clone(&replies), Arc::clone(&requests));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let path = request.target.split('?').next().unwrap_or_default();
                let reply = {
                    let mut queued = queued.lock().unwrap();
                    queued
                        .iter()
                        .position(|r| r.method == request.method && r.path == path)
                        .and_then(|at| queued.remove(at))
                };
                seen.lock().unwrap().push(request);
                let (status, headers, body) = match reply {
                    Some(reply) => (reply.status, reply.headers, reply.body),
                    None => ("404 Not Found", "", ERROR_ISSUE_MISSING.to_owned()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            url,
            replies,
            requests,
        }
    }

    fn on(&self, method: &'static str, path: &str, status: &'static str, body: &str) {
        self.on_with(method, path, status, "", body);
    }

    fn on_with(
        &self,
        method: &'static str,
        path: &str,
        status: &'static str,
        headers: &'static str,
        body: &str,
    ) {
        self.replies.lock().unwrap().push_back(Reply {
            method,
            path: path.to_owned(),
            status,
            headers,
            body: body.to_owned(),
        });
    }

    fn requests(&self) -> std::sync::MutexGuard<'_, Vec<Request>> {
        self.requests.lock().unwrap()
    }

    /// A client signed in to the fake's site with an API token.
    fn api_token_client(&self) -> Jira {
        Jira::new(Auth::ApiToken {
            site: format!("{}/", self.url),
            email: "herder@example.com".into(),
            token: SecretValue::new("api-token").unwrap(),
        })
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let method = words.next()?.to_owned();
    let target = words.next()?.to_owned();
    let (mut length, mut authorization) = (0, String::new());
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().ok()?,
            "authorization" => authorization = value.trim().to_owned(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        target,
        authorization,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

const SEARCH: &str = "/rest/api/3/search/jql";

#[test]
fn lists_my_open_issues_across_pages_with_basic_auth() {
    let jira = FakeJira::start();
    jira.on("POST", SEARCH, "200 OK", SEARCH_PAGE_1);
    jira.on("POST", SEARCH, "200 OK", SEARCH_PAGE_2);

    let issues = jira.api_token_client().assigned_to_me().unwrap();

    assert_eq!(
        issues,
        vec![
            Issue {
                id: "10042".into(),
                key: "ENG-42".into(),
                project_key: "ENG".into(),
                summary: "Retry uploads that time out".into(),
                status: "In Progress".into(),
                done: false,
                labels: vec!["herder".into(), "backend".into()],
                reporter: Some(User {
                    account_id: "5b10a2844c20165700ede21g".into(),
                    display_name: "Reporter One".into(),
                }),
                assignee: Some(User {
                    account_id: "712020:herder-bot".into(),
                    display_name: "herder".into(),
                }),
                updated: "2026-12-20T09:14:03.112+0000".into(),
            },
            Issue {
                id: "10057".into(),
                key: "OPS-7".into(),
                project_key: "OPS".into(),
                summary: "Rotate the staging certificates".into(),
                status: "To Do".into(),
                done: false,
                labels: vec![],
                reporter: Some(User {
                    account_id: "5b10ac8d82e05b22cc7d4ef5".into(),
                    display_name: "Reporter Two".into(),
                }),
                assignee: None,
                updated: "2026-12-19T16:40:51.004+0000".into(),
            },
        ]
    );
    let requests = jira.requests();
    assert_eq!(requests.len(), 2);
    let basic = base64::engine::general_purpose::STANDARD.encode("herder@example.com:api-token");
    for request in requests.iter() {
        assert_eq!(request.target, SEARCH);
        assert_eq!(request.authorization, format!("Basic {basic}"));
        assert_eq!(
            request.body["jql"],
            "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC"
        );
        assert_eq!(request.body["fields"], json!(LIST_FIELDS));
    }
    assert!(requests[0].body.get("nextPageToken").is_none());
    assert_eq!(requests[1].body["nextPageToken"], "CAEaAggD");
}

#[test]
fn searches_a_source_through_the_oauth_gateway_with_a_bearer_token() {
    let jira = FakeJira::start();
    let search = format!("/ex/jira/cloud-1/{SEARCH}").replace("//", "/");
    jira.on("POST", &search, "200 OK", SEARCH_EMPTY);
    let client = Jira::at(
        &jira.url,
        Auth::OAuth {
            cloud_id: "cloud-1".into(),
            token: SecretValue::new("oauth-token").unwrap(),
        },
    );

    let issues = client.search(&agent_jql("ENG", None)).unwrap();

    assert!(issues.is_empty());
    let requests = jira.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, search);
    assert_eq!(requests[0].authorization, "Bearer oauth-token");
    assert_eq!(
        requests[0].body["jql"],
        "project = \"ENG\" AND (labels = herder OR assignee = currentUser())"
    );
}

#[test]
fn agent_jql_scopes_a_source_filter_to_its_project() {
    assert_eq!(
        agent_jql("OPS", Some(" priority = High ")),
        "project = \"OPS\" AND (priority = High)"
    );
    assert_eq!(agent_jql("OPS", Some("  ")), agent_jql("OPS", None));
    assert_eq!(
        agent_jql("A\"B", None),
        "project = \"A\\\"B\" AND (labels = herder OR assignee = currentUser())"
    );
}

#[test]
fn reads_an_issue_with_its_description_comments_and_attachments() {
    let jira = FakeJira::start();
    let path = "/rest/api/3/issue/ENG-42";
    jira.on("GET", path, "200 OK", ISSUE);
    jira.on("GET", &format!("{path}/comment"), "200 OK", COMMENTS_PAGE_1);
    jira.on("GET", &format!("{path}/comment"), "200 OK", COMMENTS_PAGE_2);

    let details = jira.api_token_client().issue("ENG-42").unwrap();

    assert_eq!(details.issue.key, "ENG-42");
    assert_eq!(details.issue.labels, vec!["herder".to_owned()]);
    assert_eq!(
        details.issue.reporter.unwrap().account_id,
        "5b10a2844c20165700ede21g"
    );
    assert_eq!(
        details.description,
        "What happens\n\n\
         Uploads over 100 MB fail after 30s.\n\
         See the runbook (https://wiki.example.com/uploads), reported by @Reporter One ⚠️\n\n\
         - Retry with backoff\n  1. first after 1s\n  2. then 2s\n\
         - Due 2026-01-01 BLOCKED\n\n\
         upload(file).await?;\n\n\
         > It worked last week.\n\n\
         Size | Result\n200 MB | timeout\n\n\
         ---\n\n\
         [trace.png]\n\n\
         https://github.com/example/app/pull/9\n\n\
         [x] Reproduce\n[ ] Fix"
    );
    assert_eq!(
        details.comments,
        vec![
            Comment {
                id: "10200".into(),
                author: Some(User {
                    account_id: "5b10a2844c20165700ede21g".into(),
                    display_name: "Reporter One".into(),
                }),
                body: "Happens on every large upload.".into(),
                created: "2026-12-18T11:05:00.000+0000".into(),
            },
            Comment {
                id: "10201".into(),
                author: Some(User {
                    account_id: "712020:herder-bot".into(),
                    display_name: "herder".into(),
                }),
                body: "Started a session: https://hub.example.com/s/01JF".into(),
                created: "2026-12-20T09:15:12.000+0000".into(),
            },
        ]
    );
    assert_eq!(
        details.attachments,
        vec![
            Attachment {
                id: "10100".into(),
                filename: "trace.png".into(),
                url: "https://example.atlassian.net/rest/api/3/attachment/content/10100".into(),
                mime_type: Some("image/png".into()),
                size: 48213,
            },
            Attachment {
                id: "10101".into(),
                filename: "upload.log".into(),
                url: "https://example.atlassian.net/rest/api/3/attachment/content/10101".into(),
                mime_type: Some("text/plain".into()),
                size: 1290,
            },
        ]
    );
    let requests = jira.requests();
    assert!(requests[0].target.contains("fields=summary,"));
    assert!(requests[0].target.contains("description,attachment"));
    assert!(requests[1].target.contains("startAt=0&"));
    assert!(requests[2].target.contains("startAt=1&"));
}

#[test]
fn posts_a_comment_as_a_document_with_links() {
    let jira = FakeJira::start();
    jira.on(
        "POST",
        "/rest/api/3/issue/ENG-42/comment",
        "201 Created",
        COMMENT_CREATED,
    );

    jira.api_token_client()
        .comment(
            "ENG-42",
            "Opened https://github.com/example/app/pull/9.\nSummary below.\n\nAll tests pass.",
        )
        .unwrap();

    assert_eq!(
        jira.requests()[0].body,
        json!({ "body": { "type": "doc", "version": 1, "content": [
            { "type": "paragraph", "content": [
                { "type": "text", "text": "Opened " },
                { "type": "text", "text": "https://github.com/example/app/pull/9", "marks": [
                    { "type": "link", "attrs": { "href": "https://github.com/example/app/pull/9" } },
                ] },
                { "type": "text", "text": "." },
                { "type": "hardBreak" },
                { "type": "text", "text": "Summary below." },
            ] },
            { "type": "paragraph", "content": [{ "type": "text", "text": "All tests pass." }] },
        ] } })
    );
}

#[test]
fn assigns_an_issue_and_removes_a_label() {
    let jira = FakeJira::start();
    jira.on(
        "PUT",
        "/rest/api/3/issue/ENG-42/assignee",
        "204 No Content",
        "",
    );
    jira.on("PUT", "/rest/api/3/issue/ENG-42", "204 No Content", "");
    let client = jira.api_token_client();

    client.assign("ENG-42", "5b10a2844c20165700ede21g").unwrap();
    client.remove_label("ENG-42", "herder").unwrap();

    let requests = jira.requests();
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(
        requests[0].body,
        json!({ "accountId": "5b10a2844c20165700ede21g" })
    );
    assert_eq!(requests[1].method, "PUT");
    assert_eq!(
        requests[1].body,
        json!({ "update": { "labels": [{ "remove": "herder" }] } })
    );
}

#[test]
fn waits_out_a_short_rate_limit_and_retries() {
    let jira = FakeJira::start();
    jira.on_with(
        "POST",
        SEARCH,
        "429 Too Many Requests",
        "Retry-After: 0\r\n",
        "",
    );
    jira.on("POST", SEARCH, "200 OK", SEARCH_EMPTY);

    assert_eq!(jira.api_token_client().assigned_to_me().unwrap(), vec![]);
    assert_eq!(jira.requests().len(), 2);
}

#[test]
fn reports_a_long_rate_limit_without_waiting() {
    let jira = FakeJira::start();
    jira.on_with(
        "POST",
        SEARCH,
        "429 Too Many Requests",
        "Retry-After: 3600\r\n",
        "",
    );

    let error = jira.api_token_client().assigned_to_me().unwrap_err();

    assert_eq!(
        error,
        Error::RateLimited {
            retry_after: Some(Duration::from_secs(3600))
        }
    );
    assert_eq!(
        error.to_string(),
        "Jira is limiting how often herder calls it; try again in 3600s"
    );
    assert_eq!(jira.requests().len(), 1);
}

#[test]
fn gives_up_on_a_rate_limit_that_does_not_lift() {
    let jira = FakeJira::start();
    for _ in 0..=RATE_LIMIT_RETRIES {
        jira.on_with(
            "POST",
            SEARCH,
            "429 Too Many Requests",
            "Retry-After: 0\r\n",
            "",
        );
    }

    let error = jira.api_token_client().assigned_to_me().unwrap_err();

    assert_eq!(
        error,
        Error::RateLimited {
            retry_after: Some(Duration::ZERO)
        }
    );
    assert_eq!(jira.requests().len(), RATE_LIMIT_RETRIES as usize + 1);
}

#[test]
fn types_jira_errors_for_the_integration_status() {
    let jira = FakeJira::start();
    jira.on("POST", SEARCH, "400 Bad Request", ERROR_INVALID_JQL);
    jira.on(
        "POST",
        SEARCH,
        "401 Unauthorized",
        "Client must be authenticated to access this resource.",
    );
    jira.on(
        "PUT",
        "/rest/api/3/issue/ENG-42/assignee",
        "400 Bad Request",
        ERROR_ASSIGNEE,
    );
    jira.on(
        "POST",
        "/rest/api/3/issue/ENG-42/comment",
        "403 Forbidden",
        r#"{"errorMessages":["You do not have permission to comment on this issue."],"errors":{}}"#,
    );
    jira.on(
        "PUT",
        "/rest/api/3/issue/ENG-42",
        "503 Service Unavailable",
        "upstream down",
    );
    let client = jira.api_token_client();

    assert_eq!(
        client.search("lables = herder").unwrap_err(),
        Error::Rejected {
            message: "Field 'lables' does not exist or you do not have permission to view it."
                .into()
        }
    );
    assert_eq!(
        client.assigned_to_me().unwrap_err(),
        Error::Unauthorized {
            message: "Client must be authenticated to access this resource.".into()
        }
    );
    assert_eq!(
        client
            .assign("ENG-42", "5b10ac8d82e05b22cc7d4ef5")
            .unwrap_err(),
        Error::Rejected {
            message: "assignee: User '5b10ac8d82e05b22cc7d4ef5' cannot be assigned issues.".into()
        }
    );
    assert_eq!(
        client.comment("ENG-42", "hello").unwrap_err(),
        Error::Forbidden {
            message: "You do not have permission to comment on this issue.".into()
        }
    );
    assert_eq!(
        client.remove_label("ENG-42", "herder").unwrap_err(),
        Error::Failed {
            status: 503,
            message: "upstream down".into()
        }
    );
    assert_eq!(
        client.issue("ENG-404").unwrap_err(),
        Error::NotFound {
            message: "Issue does not exist or you do not have permission to see it.".into()
        }
    );
}

#[test]
fn reports_a_site_it_cannot_reach() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = Jira::new(Auth::ApiToken {
        site: site.clone(),
        email: "herder@example.com".into(),
        token: SecretValue::new("api-token").unwrap(),
    });

    match client.assigned_to_me().unwrap_err() {
        Error::Unreachable { url, .. } => assert_eq!(url, site),
        other => panic!("expected Unreachable, got {other:?}"),
    }
}

#[test]
fn reports_a_search_answer_without_issues() {
    let jira = FakeJira::start();
    jira.on("POST", SEARCH, "200 OK", r#"{"isLast":true}"#);

    assert!(matches!(
        jira.api_token_client().assigned_to_me().unwrap_err(),
        Error::Malformed(_)
    ));
}

#[test]
fn reads_empty_and_plain_text_descriptions() {
    assert_eq!(adf_to_text(&Value::Null), "");
    assert_eq!(adf_to_text(&json!("plain")), "plain");
    assert_eq!(
        adf_to_text(&json!({ "type": "doc", "version": 1, "content": [] })),
        ""
    );
}

#[test]
fn writes_plain_text_without_links_as_one_text_node() {
    assert_eq!(
        text_to_adf("no links here"),
        json!({ "type": "doc", "version": 1, "content": [
            { "type": "paragraph", "content": [{ "type": "text", "text": "no links here" }] },
        ] })
    );
}
