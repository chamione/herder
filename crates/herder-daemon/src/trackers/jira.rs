//! A client for Jira Cloud's REST API (v3), as the hub calls it: finding issues with JQL,
//! reading one with its comments and attachments, commenting, assigning and removing a label.
//! Every call is blocking; the hub makes them on the blocking pool.

use std::io::Read;
use std::time::Duration;

use base64::Engine;
use herder_protocol::SecretValue;
use serde_json::{Value, json};

/// Atlassian's API gateway, which OAuth 2.0 (3LO) tokens call through.
pub const OAUTH_API: &str = "https://api.atlassian.com";

/// The JQL that picks a source's issues for the agent when it sets none.
pub const DEFAULT_AGENT_JQL: &str = "labels = herder OR assignee = currentUser()";

/// The JQL of the open issues assigned to the connection's account.
const ASSIGNED_TO_ME_JQL: &str =
    "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC";

/// The fields of an issue in a list.
const LIST_FIELDS: [&str; 7] = [
    "summary", "status", "labels", "project", "reporter", "assignee", "updated",
];

/// Longest a call may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Most bytes of an answer read.
const MAX_ANSWER_BYTES: u64 = 16 << 20;

/// Issues or comments asked for in one page.
const PAGE_SIZE: u32 = 100;

/// Times a call answered 429 is sent again before giving up.
const RATE_LIMIT_RETRIES: u32 = 3;

/// Longest herder waits out a 429 before giving up and reporting it.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

/// What herder waits after a 429 that names no `Retry-After`.
const DEFAULT_RETRY_WAIT: Duration = Duration::from_secs(5);

/// How the client signs in.
pub enum Auth {
    /// An OAuth 2.0 (3LO) access token for the site `cloud_id`.
    OAuth {
        cloud_id: String,
        token: SecretValue,
    },
    /// A site, such as `https://acme.atlassian.net`, with an account's email and API token.
    ApiToken {
        site: String,
        email: String,
        token: SecretValue,
    },
}

/// Why a call failed, for the integration's status.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("cannot reach Jira at {url}: {reason}")]
    Unreachable { url: String, reason: String },
    #[error("Jira refused the connection's credentials: {message}")]
    Unauthorized { message: String },
    #[error("Jira's account has no permission to do this: {message}")]
    Forbidden { message: String },
    #[error("Jira has no such issue, or the account cannot see it: {message}")]
    NotFound { message: String },
    #[error("Jira refused the request: {message}")]
    Rejected { message: String },
    #[error("Jira is limiting how often herder calls it{}", retry_note(.retry_after))]
    RateLimited { retry_after: Option<Duration> },
    #[error("Jira answered {status}: {message}")]
    Failed { status: u16, message: String },
    #[error("Jira's answer is not what herder expects: {0}")]
    Malformed(String),
}

fn retry_note(after: &Option<Duration>) -> String {
    after.map_or_else(String::new, |after| {
        format!("; try again in {}s", after.as_secs())
    })
}

/// A Jira account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub account_id: String,
    pub display_name: String,
}

/// An issue as a search lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub id: String,
    /// Such as `ENG-42`.
    pub key: String,
    pub project_key: String,
    pub summary: String,
    /// The status's name, such as `In Progress`.
    pub status: String,
    /// Whether the status is in the Done category.
    pub done: bool,
    pub labels: Vec<String>,
    pub reporter: Option<User>,
    pub assignee: Option<User>,
    /// When it last changed, as Jira writes it.
    pub updated: String,
}

/// An issue read whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetails {
    pub issue: Issue,
    /// The description, as plain text.
    pub description: String,
    /// Oldest first.
    pub comments: Vec<Comment>,
    pub attachments: Vec<Attachment>,
}

/// A comment on an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: Option<User>,
    /// The body, as plain text.
    pub body: String,
    pub created: String,
}

/// A file attached to an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    /// Where its content downloads from, with the connection's credentials.
    pub url: String,
    pub mime_type: Option<String>,
    pub size: u64,
}

/// Jira Cloud's REST API, for one connection.
pub struct Jira {
    base: String,
    auth: Auth,
    agent: ureq::Agent,
}

impl Jira {
    /// The API of the site `auth` signs in to.
    pub fn new(auth: Auth) -> Self {
        Self::at(OAUTH_API, auth)
    }

    /// The API with OAuth calls sent through `oauth_api` (`OAUTH_API` but in tests).
    pub fn at(oauth_api: &str, auth: Auth) -> Self {
        let base = match &auth {
            Auth::OAuth { cloud_id, .. } => {
                format!("{}/ex/jira/{cloud_id}", oauth_api.trim_end_matches('/'))
            }
            Auth::ApiToken { site, .. } => site.trim_end_matches('/').to_owned(),
        };
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Self { base, auth, agent }
    }

    /// The account the connection signs in as.
    pub fn myself(&self) -> Result<User, Error> {
        let answer = self.call("GET", "/rest/api/3/myself", None)?;
        user_of(&answer).ok_or_else(|| Error::Malformed("the account has no accountId".into()))
    }

    /// Every project the connection's account can see, as `(key, name)`.
    pub fn projects(&self) -> Result<Vec<(String, String)>, Error> {
        let mut projects = Vec::new();
        loop {
            let page = self.call(
                "GET",
                &format!(
                    "/rest/api/3/project/search?startAt={}&maxResults={PAGE_SIZE}",
                    projects.len()
                ),
                None,
            )?;
            let found = page["values"]
                .as_array()
                .ok_or_else(|| Error::Malformed("a project page has no values".into()))?;
            for project in found {
                projects.push((string(project, "key")?, string(project, "name")?));
            }
            if found.is_empty() || page["isLast"].as_bool() != Some(false) {
                return Ok(projects);
            }
        }
    }

    /// The open issues assigned to the connection's account, across every project it sees,
    /// most recently updated first.
    pub fn assigned_to_me(&self) -> Result<Vec<Issue>, Error> {
        self.search(ASSIGNED_TO_ME_JQL)
    }

    /// Every issue `jql` matches, following each page.
    pub fn search(&self, jql: &str) -> Result<Vec<Issue>, Error> {
        let mut issues = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut body = json!({ "jql": jql, "fields": LIST_FIELDS, "maxResults": PAGE_SIZE });
            if let Some(token) = &page_token {
                body["nextPageToken"] = json!(token);
            }
            let page = self.call("POST", "/rest/api/3/search/jql", Some(&body))?;
            let found = page["issues"]
                .as_array()
                .ok_or_else(|| Error::Malformed("a search answered no issues".into()))?;
            for issue in found {
                issues.push(issue_of(issue)?);
            }
            page_token = page["nextPageToken"].as_str().map(str::to_owned);
            if page["isLast"].as_bool() == Some(true) || page_token.is_none() {
                return Ok(issues);
            }
        }
    }

    /// The issue `key` (such as `ENG-42`) with its description, every comment and its
    /// attachments.
    pub fn issue(&self, key: &str) -> Result<IssueDetails, Error> {
        let fields = format!("{},description,attachment", LIST_FIELDS.join(","));
        let answer = self.call(
            "GET",
            &format!("/rest/api/3/issue/{key}?fields={fields}"),
            None,
        )?;
        let issue = issue_of(&answer)?;
        let attachments = answer["fields"]["attachment"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| {
                Ok(Attachment {
                    id: string(file, "id")?,
                    filename: string(file, "filename")?,
                    url: string(file, "content")?,
                    mime_type: file["mimeType"].as_str().map(str::to_owned),
                    size: file["size"].as_u64().unwrap_or(0),
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(IssueDetails {
            issue,
            description: adf_to_text(&answer["fields"]["description"]),
            comments: self.comments(key)?,
            attachments,
        })
    }

    /// Every comment on `key`, oldest first.
    fn comments(&self, key: &str) -> Result<Vec<Comment>, Error> {
        let mut comments = Vec::new();
        loop {
            let page = self.call(
                "GET",
                &format!(
                    "/rest/api/3/issue/{key}/comment?startAt={}&maxResults={PAGE_SIZE}\
                     &orderBy=created",
                    comments.len()
                ),
                None,
            )?;
            let found = page["comments"]
                .as_array()
                .ok_or_else(|| Error::Malformed("a comment page has no comments".into()))?;
            for comment in found {
                comments.push(Comment {
                    id: string(comment, "id")?,
                    author: user_of(&comment["author"]),
                    body: adf_to_text(&comment["body"]),
                    created: comment["created"].as_str().unwrap_or_default().to_owned(),
                });
            }
            let total = page["total"].as_u64().unwrap_or(0);
            if found.is_empty() || comments.len() as u64 >= total {
                return Ok(comments);
            }
        }
    }

    /// Posts `text` as a comment on `key`. Blank lines split paragraphs, and links are
    /// linked.
    pub fn comment(&self, key: &str, text: &str) -> Result<(), Error> {
        let body = json!({ "body": text_to_adf(text) });
        self.call(
            "POST",
            &format!("/rest/api/3/issue/{key}/comment"),
            Some(&body),
        )?;
        Ok(())
    }

    /// Assigns `key` to the account `account_id`.
    pub fn assign(&self, key: &str, account_id: &str) -> Result<(), Error> {
        let body = json!({ "accountId": account_id });
        self.call(
            "PUT",
            &format!("/rest/api/3/issue/{key}/assignee"),
            Some(&body),
        )?;
        Ok(())
    }

    /// Removes `label` from `key`; one without it is left as it is.
    pub fn remove_label(&self, key: &str, label: &str) -> Result<(), Error> {
        let body = json!({ "update": { "labels": [{ "remove": label }] } });
        self.call("PUT", &format!("/rest/api/3/issue/{key}"), Some(&body))?;
        Ok(())
    }

    /// Sends `method` to `path` with `body`, waiting out a 429 when Jira asks for a short
    /// wait: the answer's JSON, `Null` when it has none.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
        let mut retries = 0;
        loop {
            match self.send(method, path, body) {
                Err(Error::RateLimited { retry_after })
                    if retries < RATE_LIMIT_RETRIES
                        && retry_after.unwrap_or(DEFAULT_RETRY_WAIT) <= MAX_RETRY_WAIT =>
                {
                    retries += 1;
                    std::thread::sleep(retry_after.unwrap_or(DEFAULT_RETRY_WAIT));
                }
                answer => return answer,
            }
        }
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
        let url = format!("{}{path}", self.base);
        let authorization = self.authorization();
        let body = body.map(Value::to_string).unwrap_or_default();
        let response = match method {
            "GET" => self
                .agent
                .get(&url)
                .header("Authorization", &authorization)
                .header("Accept", "application/json")
                .call(),
            "POST" => self
                .agent
                .post(&url)
                .header("Authorization", &authorization)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(body.as_bytes()),
            _ => self
                .agent
                .put(&url)
                .header("Authorization", &authorization)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(body.as_bytes()),
        };
        let mut response = response.map_err(|error| Error::Unreachable {
            url: self.base.clone(),
            reason: error.to_string(),
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok())
            .map(Duration::from_secs);
        let mut text = String::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_ANSWER_BYTES)
            .read_to_string(&mut text)
            .map_err(|error| Error::Unreachable {
                url: self.base.clone(),
                reason: format!("cannot read the answer: {error}"),
            })?;
        let answer = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::Null)
        };
        if (200..300).contains(&status) {
            return if answer.is_null() && !text.trim().is_empty() {
                Err(Error::Malformed(format!(
                    "{method} {path} answered something other than JSON"
                )))
            } else {
                Ok(answer)
            };
        }
        let message = error_message(&answer, &text);
        Err(match status {
            400 => Error::Rejected { message },
            401 => Error::Unauthorized { message },
            403 => Error::Forbidden { message },
            404 => Error::NotFound { message },
            429 => Error::RateLimited { retry_after },
            _ => Error::Failed { status, message },
        })
    }

    fn authorization(&self) -> String {
        match &self.auth {
            Auth::OAuth { token, .. } => format!("Bearer {}", token.expose()),
            Auth::ApiToken { email, token, .. } => {
                let pair = format!("{email}:{}", token.expose());
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(pair)
                )
            }
        }
    }
}

/// The JQL of a source's agent tasks: its `filter`, or [`DEFAULT_AGENT_JQL`], in the
/// project `project_key`.
pub fn agent_jql(project_key: &str, filter: Option<&str>) -> String {
    let filter = filter
        .map(str::trim)
        .filter(|filter| !filter.is_empty())
        .unwrap_or(DEFAULT_AGENT_JQL);
    let project = project_key.replace('\\', "\\\\").replace('"', "\\\"");
    format!("project = \"{project}\" AND ({filter})")
}

/// Jira's `errorMessages` and field `errors`, else the answer's text.
fn error_message(answer: &Value, text: &str) -> String {
    let mut messages: Vec<String> = answer["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message.as_str().map(str::to_owned))
        .collect();
    if let Some(fields) = answer["errors"].as_object() {
        messages.extend(
            fields
                .iter()
                .filter_map(|(field, message)| Some(format!("{field}: {}", message.as_str()?))),
        );
    }
    if messages.is_empty() {
        text.trim().chars().take(200).collect()
    } else {
        messages.join("; ")
    }
}

fn issue_of(issue: &Value) -> Result<Issue, Error> {
    let fields = &issue["fields"];
    Ok(Issue {
        id: string(issue, "id")?,
        key: string(issue, "key")?,
        project_key: fields["project"]["key"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        summary: fields["summary"].as_str().unwrap_or_default().to_owned(),
        status: fields["status"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        done: fields["status"]["statusCategory"]["key"] == "done",
        labels: fields["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|label| label.as_str().map(str::to_owned))
            .collect(),
        reporter: user_of(&fields["reporter"]),
        assignee: user_of(&fields["assignee"]),
        updated: fields["updated"].as_str().unwrap_or_default().to_owned(),
    })
}

fn user_of(user: &Value) -> Option<User> {
    Some(User {
        account_id: user["accountId"].as_str()?.to_owned(),
        display_name: user["displayName"].as_str().unwrap_or_default().to_owned(),
    })
}

fn string(value: &Value, key: &str) -> Result<String, Error> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Malformed(format!("an answer has no {key}")))
}

/// An Atlassian Document Format document as plain text: blocks apart by a blank line, lists
/// as `- ` and `1. ` lines, links with their address.
pub fn adf_to_text(document: &Value) -> String {
    match document {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        _ => block(document).trim().to_owned(),
    }
}

/// `nodes`, blocks, apart by `gap`.
fn blocks(nodes: &Value, gap: &str) -> String {
    nodes
        .as_array()
        .into_iter()
        .flatten()
        .map(block)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(gap)
}

fn block(node: &Value) -> String {
    let content = &node["content"];
    let attrs = &node["attrs"];
    match node["type"].as_str().unwrap_or_default() {
        "paragraph" | "heading" | "codeBlock" => inline(content),
        "bulletList" => list(content, |_| "- ".to_owned()),
        "orderedList" => {
            let start = attrs["order"].as_u64().unwrap_or(1);
            list(content, |n| format!("{}. ", start + n as u64))
        }
        "taskList" | "decisionList" => list(content, |_| String::new()),
        "taskItem" => {
            let mark = if attrs["state"] == "DONE" {
                "[x] "
            } else {
                "[ ] "
            };
            format!("{mark}{}", inline(content))
        }
        "decisionItem" => inline(content),
        "blockquote" => blocks(content, "\n\n")
            .lines()
            .map(|line| format!("> {line}").trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n"),
        "rule" => "---".to_owned(),
        "table" => blocks(content, "\n"),
        "tableRow" => content
            .as_array()
            .into_iter()
            .flatten()
            .map(|cell| blocks(&cell["content"], " ").replace('\n', " "))
            .collect::<Vec<_>>()
            .join(" | "),
        "expand" | "nestedExpand" => {
            let title = attrs["title"].as_str().unwrap_or_default();
            [title.to_owned(), blocks(content, "\n\n")]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        "blockCard" | "embedCard" => attrs["url"].as_str().unwrap_or_default().to_owned(),
        "mediaSingle" | "mediaGroup" => blocks(content, "\n"),
        "media" => attrs["alt"]
            .as_str()
            .map(|alt| format!("[{alt}]"))
            .unwrap_or_default(),
        "text" | "hardBreak" | "mention" | "emoji" | "inlineCard" | "status" | "date" => {
            inline(&json!([node]))
        }
        // doc, listItem, panel, layouts, extensions and anything newer: their blocks.
        _ => blocks(content, "\n\n"),
    }
}

/// A list's items, each led by `mark(n)` and its later lines indented to match.
fn list(items: &Value, mark: impl Fn(usize) -> String) -> String {
    items
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(n, item)| {
            let mark = mark(n);
            let text = match item["type"].as_str() {
                Some("listItem") => blocks(&item["content"], "\n"),
                _ => block(item),
            };
            let indent = " ".repeat(mark.chars().count());
            text.lines()
                .enumerate()
                .map(|(i, line)| {
                    if i == 0 {
                        format!("{mark}{line}")
                    } else {
                        format!("{indent}{line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn inline(nodes: &Value) -> String {
    let mut out = String::new();
    for node in nodes.as_array().into_iter().flatten() {
        let attrs = &node["attrs"];
        match node["type"].as_str().unwrap_or_default() {
            "text" => {
                let text = node["text"].as_str().unwrap_or_default();
                out.push_str(text);
                let href = node["marks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|mark| mark["type"] == "link")
                    .and_then(|mark| mark["attrs"]["href"].as_str());
                if let Some(href) = href.filter(|href| *href != text) {
                    out.push_str(&format!(" ({href})"));
                }
            }
            "hardBreak" => out.push('\n'),
            "mention" | "status" => out.push_str(attrs["text"].as_str().unwrap_or_default()),
            "emoji" => out.push_str(
                attrs["text"]
                    .as_str()
                    .or(attrs["shortName"].as_str())
                    .unwrap_or_default(),
            ),
            "inlineCard" => out.push_str(attrs["url"].as_str().unwrap_or_default()),
            "date" => {
                let day = attrs["timestamp"]
                    .as_str()
                    .and_then(|ms| ms.parse::<i64>().ok())
                    .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
                    .map(|at| at.strftime("%Y-%m-%d").to_string());
                out.push_str(&day.unwrap_or_default());
            }
            _ => out.push_str(&inline(&node["content"])),
        }
    }
    out
}

/// Plain `text` as an Atlassian Document Format document: a paragraph for each block apart
/// by a blank line, a hard break for each other line break, and `http(s)://` addresses
/// linked.
pub fn text_to_adf(text: &str) -> Value {
    let normalized = text.replace("\r\n", "\n");
    let paragraphs: Vec<Value> = normalized
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| {
            let mut content = Vec::new();
            for (n, line) in paragraph.lines().enumerate() {
                if n > 0 {
                    content.push(json!({ "type": "hardBreak" }));
                }
                content.extend(linked(line));
            }
            json!({ "type": "paragraph", "content": content })
        })
        .collect();
    json!({ "type": "doc", "version": 1, "content": paragraphs })
}

/// `line` as text nodes, with its `http(s)://` addresses carrying link marks.
fn linked(line: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut plain = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let start = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| rest.find(scheme))
            .min();
        let Some(start) = start else {
            plain.push_str(rest);
            break;
        };
        plain.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '"']);
        if !plain.is_empty() {
            nodes.push(json!({ "type": "text", "text": std::mem::take(&mut plain) }));
        }
        nodes.push(json!({
            "type": "text",
            "text": url,
            "marks": [{ "type": "link", "attrs": { "href": url } }],
        }));
        rest = &tail[url.len()..];
    }
    if !plain.is_empty() {
        nodes.push(json!({ "type": "text", "text": plain }));
    }
    nodes
}

#[cfg(test)]
mod tests;
