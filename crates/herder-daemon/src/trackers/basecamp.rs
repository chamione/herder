//! The calls of Basecamp's API (version 4) the hub makes with a connection's access token:
//! the to-dos assigned to a person, a to-do with its comments and attachments, posting a
//! comment, and handing a to-do from one person to another.
//!
//! Every call is blocking; the hub makes them on the blocking pool. Lists follow Basecamp's
//! `Link` header pagination, and a call Basecamp rate limits (429) is retried after its
//! `Retry-After` when that is short.

use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;
use std::time::Duration;

use herder_protocol::SecretValue;
use lol_html::{RewriteStrSettings, doc_text, element, rewrite_str};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Basecamp's API, without the account id.
pub const BASE: &str = "https://3.basecampapi.com";

/// The User-Agent Basecamp requires of every client: the app's name and a way to reach its
/// makers, here the project's page. Nothing about the person or the hub.
const USER_AGENT: &str = "herder (https://github.com/herder-sh/herder)";

/// Longest a call may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Most bytes of an answer read.
const MAX_ANSWER_BYTES: u64 = 8 << 20;

/// Most pages of one list read, so a `Link` that never ends cannot loop forever.
const MAX_PAGES: usize = 100;

/// How many times a call Basecamp rate limits is tried.
const TRIES: usize = 3;

/// The longest `Retry-After` waited out; a longer one fails the call as rate limited.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Why a call failed, for the integration's status.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Basecamp refused the token (401): it expired or was revoked.
    #[error("Basecamp refused the connection's token; connect Basecamp again")]
    Unauthorized,
    /// The connection's person may not see or change this (403).
    #[error("the Basecamp connection may not {0}")]
    Forbidden(String),
    /// There is no such thing, or the connection's person cannot see it (404).
    #[error("Basecamp has no {0}, or the connection cannot see it")]
    NotFound(String),
    /// Basecamp rate limited the call for longer than herder waits.
    #[error("Basecamp is rate limiting herder; try again in {} s", retry_after.as_secs())]
    RateLimited { retry_after: Duration },
    /// Any other answer that is not a success.
    #[error("Basecamp answered {what} with {status}: {message}")]
    Status {
        what: String,
        status: u16,
        message: String,
    },
    /// Basecamp could not be reached, or its answer could not be read.
    #[error("cannot reach Basecamp: {0}")]
    Unreachable(String),
    /// Basecamp answered with something herder does not understand.
    #[error("Basecamp's answer to {what} is not what herder expects: {why}")]
    Unexpected { what: String, why: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// A Basecamp person.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Person {
    pub id: u64,
    pub name: String,
}

/// Where tasks come from: a Basecamp project, optionally narrowed to one of its to-do lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub project: u64,
    pub list: Option<u64>,
}

/// An open to-do in a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoSummary {
    pub id: u64,
    /// The project (Basecamp's bucket) it is in.
    pub project: u64,
    pub project_name: String,
    /// The to-do list it is in, or the group of a to-do list.
    pub list: u64,
    pub title: String,
    /// Its page in Basecamp.
    pub url: String,
    pub creator: Person,
    pub assignees: Vec<Person>,
}

/// A to-do with what a session needs to work on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    pub id: u64,
    pub project: u64,
    pub title: String,
    /// Its description as plain text.
    pub description: String,
    /// Its page in Basecamp.
    pub url: String,
    pub creator: Person,
    pub assignees: Vec<Person>,
    pub completed: bool,
    /// `active`, `archived` or `trashed`.
    pub status: String,
    /// Its comments, oldest first.
    pub comments: Vec<Comment>,
    /// The files attached to its description and comments.
    pub attachments: Vec<Attachment>,
}

/// A comment on a to-do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    pub creator: Person,
    pub created_at: String,
    /// Its content as plain text.
    pub text: String,
}

/// A file attached to a to-do or one of its comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    /// Where to download it; it needs the connection's token.
    pub url: String,
}

/// A project the connection's person is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub id: u64,
    pub name: String,
    /// Its to-dos tool, which holds its to-do lists; absent when the project has it off.
    pub todoset: Option<u64>,
}

/// A to-do list in a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoList {
    pub id: u64,
    pub name: String,
}

/// Basecamp's API for one account, called with a connection's access token.
pub struct Client {
    /// `<base>/<account id>`, which every call's url and every followed page start with.
    root: String,
    token: SecretValue,
    agent: ureq::Agent,
}

impl Client {
    /// Basecamp account `account`'s API, called with `token`.
    pub fn new(account: u64, token: SecretValue) -> Self {
        Self::at(BASE, account, token)
    }

    /// The API at `base` (`BASE` but in tests).
    pub fn at(base: &str, account: u64, token: SecretValue) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .into();
        Self {
            root: format!("{}/{account}", base.trim_end_matches('/')),
            token,
            agent,
        }
    }

    /// The person the token belongs to.
    pub fn me(&self) -> Result<Person> {
        self.get("/my/profile.json", "your profile")
    }

    /// The open to-dos assigned to `person`, across every project the token's person can see.
    pub fn assigned_todos(&self, person: u64) -> Result<Vec<TodoSummary>> {
        let what = format!("the to-dos assigned to person {person}");
        let mut url = format!("{}/reports/todos/assigned/{person}.json", self.root);
        let mut todos = Vec::new();
        for _ in 0..MAX_PAGES {
            let (report, next): (AssignedReport, _) = self.page(&url, &what)?;
            todos.extend(
                report
                    .todos
                    .into_iter()
                    .filter(|todo| !todo.completed && todo.status == "active")
                    .map(RawTodo::summary),
            );
            match next {
                Some(next) => url = next,
                None => return Ok(todos),
            }
        }
        Err(too_many_pages(&what))
    }

    /// The open to-dos assigned to `person` in `source`: its project, and its to-do list and
    /// that list's groups when it has one.
    pub fn assigned_todos_in(&self, person: u64, source: Source) -> Result<Vec<TodoSummary>> {
        let lists = match source.list {
            Some(list) => {
                let groups: Vec<Recording> = self.list(
                    &format!("/buckets/{}/todolists/{list}/groups.json", source.project),
                    &format!("to-do list {list}"),
                )?;
                let mut lists: Vec<u64> = groups.into_iter().map(|group| group.id).collect();
                lists.push(list);
                Some(lists)
            }
            None => None,
        };
        Ok(self
            .assigned_todos(person)?
            .into_iter()
            .filter(|todo| todo.project == source.project)
            .filter(|todo| {
                lists
                    .as_ref()
                    .is_none_or(|lists| lists.contains(&todo.list))
            })
            .collect())
    }

    /// The active projects the token's person is on.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let projects: Vec<RawProject> = self.list("/projects.json", "the projects")?;
        Ok(projects
            .into_iter()
            .map(|project| Project {
                todoset: project
                    .dock
                    .iter()
                    .find(|tool| tool.name == "todoset" && tool.enabled)
                    .map(|tool| tool.id),
                id: project.id,
                name: project.name,
            })
            .collect())
    }

    /// The active to-do lists of `project`, whose to-dos tool is `todoset`.
    pub fn todolists(&self, project: u64, todoset: u64) -> Result<Vec<TodoList>> {
        let lists: Vec<RawTodoList> = self.list(
            &format!("/buckets/{project}/todosets/{todoset}/todolists.json"),
            &format!("the to-do lists of project {project}"),
        )?;
        Ok(lists
            .into_iter()
            .map(|list| TodoList {
                id: list.id,
                name: list.title,
            })
            .collect())
    }

    /// To-do `id` in `project`, with its description, comments and attachments.
    pub fn todo(&self, project: u64, id: u64) -> Result<Todo> {
        let raw: RawTodo = self.get(
            &format!("/buckets/{project}/todos/{id}.json"),
            &format!("to-do {id}"),
        )?;
        let comments: Vec<RawComment> = self.list(
            &format!("/buckets/{project}/recordings/{id}/comments.json"),
            &format!("the comments of to-do {id}"),
        )?;
        let description = html_to_text(&raw.description);
        let mut attachments = description.attachments;
        let comments = comments
            .into_iter()
            .map(|comment| {
                let content = html_to_text(&comment.content);
                attachments.extend(content.attachments);
                Comment {
                    id: comment.id,
                    creator: comment.creator,
                    created_at: comment.created_at,
                    text: content.text,
                }
            })
            .collect();
        Ok(Todo {
            id: raw.id,
            project: raw.bucket.id,
            title: raw.title,
            description: description.text,
            url: raw.app_url,
            creator: raw.creator,
            assignees: raw.assignees,
            completed: raw.completed,
            status: raw.status,
            comments,
            attachments,
        })
    }

    /// Posts `text` as a comment on to-do `todo` in `project`. Its lines stay lines, and its
    /// web addresses become links.
    pub fn comment(&self, project: u64, todo: u64, text: &str) -> Result<()> {
        let body = json!({ "content": text_to_html(text) });
        self.send::<Value>(
            "POST",
            &format!(
                "{}/buckets/{project}/recordings/{todo}/comments.json",
                self.root
            ),
            Some(&body),
            &format!("a comment on to-do {todo}"),
        )?;
        Ok(())
    }

    /// Assigns to-do `todo` in `project` to `to` in place of `from`, telling `to`. The other
    /// assignees stay; `to` is added even when `from` no longer has it.
    pub fn reassign(&self, project: u64, todo: u64, from: u64, to: u64) -> Result<()> {
        let path = format!("/buckets/{project}/todos/{todo}.json");
        let what = format!("to-do {todo}");
        let raw: RawTodo = self.get(&path, &what)?;
        let mut assignees: Vec<u64> = raw
            .assignees
            .iter()
            .map(|person| person.id)
            .filter(|&id| id != from)
            .collect();
        if !assignees.contains(&to) {
            assignees.push(to);
        }
        // Basecamp clears every field an update leaves out, so the rest is sent back as is.
        let body = json!({
            "content": raw.content,
            "description": raw.description,
            "assignee_ids": assignees,
            "completion_subscriber_ids": raw
                .completion_subscribers
                .iter()
                .map(|person| person.id)
                .collect::<Vec<_>>(),
            "notify": true,
            "due_on": raw.due_on,
            "starts_on": raw.starts_on,
        });
        self.send::<Value>("PUT", &format!("{}{path}", self.root), Some(&body), &what)?;
        Ok(())
    }

    /// GETs `path` under the account.
    fn get<T: DeserializeOwned>(&self, path: &str, what: &str) -> Result<T> {
        Ok(self.page(&format!("{}{path}", self.root), what)?.0)
    }

    /// Every page of the list at `path` under the account.
    fn list<T: DeserializeOwned>(&self, path: &str, what: &str) -> Result<Vec<T>> {
        let mut url = format!("{}{path}", self.root);
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let (page, next): (Vec<T>, _) = self.page(&url, what)?;
            items.extend(page);
            match next {
                Some(next) => url = next,
                None => return Ok(items),
            }
        }
        Err(too_many_pages(what))
    }

    /// GETs `url`: the answer, and the url of the next page if there is one.
    fn page<T: DeserializeOwned>(&self, url: &str, what: &str) -> Result<(T, Option<String>)> {
        let (answer, link) = self.send("GET", url, None, what)?;
        let next = link.as_deref().and_then(next_page);
        if let Some(next) = &next
            && !next.starts_with(&format!("{}/", self.root))
        {
            // The token goes only to the account's own API.
            return Err(Error::Unexpected {
                what: what.to_owned(),
                why: format!("its next page {next} is outside the account"),
            });
        }
        Ok((answer, next))
    }

    /// Sends `method` to `url` with `body`, waiting out short rate limits: the answer, and its
    /// `Link` header.
    fn send<T: DeserializeOwned>(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        what: &str,
    ) -> Result<(T, Option<String>)> {
        let bearer = format!("Bearer {}", self.token.expose());
        let body = body.map(Value::to_string);
        for try_ in 1..=TRIES {
            let response = match (method, &body) {
                ("GET", _) => self.agent.get(url).header("Authorization", &bearer).call(),
                ("POST", Some(body)) => self
                    .agent
                    .post(url)
                    .header("Authorization", &bearer)
                    .header("Content-Type", "application/json; charset=utf-8")
                    .send(body.as_bytes()),
                (_, body) => self
                    .agent
                    .put(url)
                    .header("Authorization", &bearer)
                    .header("Content-Type", "application/json; charset=utf-8")
                    .send(body.as_deref().unwrap_or_default().as_bytes()),
            };
            let mut response = response.map_err(|err| Error::Unreachable(err.to_string()))?;
            let status = response.status().as_u16();
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
            };
            let link = header("link");
            let retry_after = header("retry-after");
            let mut text = String::new();
            response
                .body_mut()
                .as_reader()
                .take(MAX_ANSWER_BYTES)
                .read_to_string(&mut text)
                .map_err(|err| Error::Unreachable(err.to_string()))?;
            match status {
                200..=299 => {
                    // A comment or an update answers with the recording; only reads use it.
                    let text = if text.trim().is_empty() {
                        "null"
                    } else {
                        &text
                    };
                    let answer = serde_json::from_str(text).map_err(|err| Error::Unexpected {
                        what: what.to_owned(),
                        why: err.to_string(),
                    })?;
                    return Ok((answer, link));
                }
                429 => {
                    // Basecamp gives seconds; one without a number waits a second.
                    let wait = Duration::from_secs(
                        retry_after
                            .and_then(|value| value.trim().parse().ok())
                            .unwrap_or(1),
                    );
                    if try_ == TRIES || wait > MAX_RETRY_AFTER {
                        return Err(Error::RateLimited { retry_after: wait });
                    }
                    tracing::debug!(?wait, what, "Basecamp rate limited a call; waiting");
                    std::thread::sleep(wait);
                }
                401 => return Err(Error::Unauthorized),
                403 => return Err(Error::Forbidden(format!("read or change {what}"))),
                404 => return Err(Error::NotFound(what.to_owned())),
                _ => {
                    return Err(Error::Status {
                        what: what.to_owned(),
                        status,
                        message: message(&text),
                    });
                }
            }
        }
        Err(Error::RateLimited {
            retry_after: MAX_RETRY_AFTER,
        })
    }
}

fn too_many_pages(what: &str) -> Error {
    Error::Unexpected {
        what: what.to_owned(),
        why: format!("it has more than {MAX_PAGES} pages"),
    }
}

/// The `error` of an error answer, else the start of its text.
fn message(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|answer| answer["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| text.trim().chars().take(200).collect())
}

/// The `rel="next"` url of a `Link` header.
fn next_page(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        let next = params
            .split(';')
            .any(|param| param.trim().replace(' ', "") == "rel=\"next\"");
        let url = url.trim().strip_prefix('<')?.strip_suffix('>')?;
        next.then(|| url.to_owned())
    })
}

/// The report of the to-dos assigned to a person.
#[derive(Deserialize)]
struct AssignedReport {
    #[serde(default)]
    todos: Vec<RawTodo>,
}

/// A to-do as Basecamp sends it.
#[derive(Deserialize)]
struct RawTodo {
    id: u64,
    status: String,
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    description: String,
    app_url: String,
    completed: bool,
    bucket: Recording,
    parent: Recording,
    creator: Person,
    #[serde(default)]
    assignees: Vec<Person>,
    #[serde(default)]
    completion_subscribers: Vec<Person>,
    due_on: Option<String>,
    starts_on: Option<String>,
}

impl RawTodo {
    fn summary(self) -> TodoSummary {
        TodoSummary {
            id: self.id,
            project: self.bucket.id,
            project_name: self.bucket.name.unwrap_or_default(),
            list: self.parent.id,
            title: self.title,
            url: self.app_url,
            creator: self.creator,
            assignees: self.assignees,
        }
    }
}

/// A comment as Basecamp sends it.
#[derive(Deserialize)]
struct RawComment {
    id: u64,
    created_at: String,
    creator: Person,
    #[serde(default)]
    content: String,
}

/// A project as Basecamp sends it.
#[derive(Deserialize)]
struct RawProject {
    id: u64,
    name: String,
    #[serde(default)]
    dock: Vec<DockTool>,
}

/// One of a project's tools.
#[derive(Deserialize)]
struct DockTool {
    id: u64,
    name: String,
    #[serde(default)]
    enabled: bool,
}

/// A to-do list as Basecamp sends it.
#[derive(Deserialize)]
struct RawTodoList {
    id: u64,
    title: String,
}

/// Another recording a to-do points at: its project, its list or group.
#[derive(Deserialize)]
struct Recording {
    id: u64,
    name: Option<String>,
}

/// Basecamp rich text as plain text, and the files attached in it.
#[derive(Debug, Default, PartialEq, Eq)]
struct RichText {
    text: String,
    attachments: Vec<Attachment>,
}

/// What the HTML parser saw, in order.
enum Event {
    Start {
        name: String,
        href: Option<String>,
        attachment: Option<Attachment>,
    },
    End(String),
    Text(String),
}

/// Elements that start a new line.
const BLOCKS: &[&str] = &[
    "div",
    "p",
    "ul",
    "ol",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "figure",
    "figcaption",
    "table",
    "tr",
    "hr",
];

/// Basecamp rich text (Trix HTML) as plain text: blocks and `<br>` become lines, list items
/// `- ` lines, links keep their address, and attached files become `[name]` and are listed.
/// Mentions keep the person's name.
fn html_to_text(html: &str) -> RichText {
    let events = Rc::new(RefCell::new(Vec::<Event>::new()));
    let starts = Rc::clone(&events);
    let texts = Rc::clone(&events);
    let rewritten = rewrite_str(
        html,
        RewriteStrSettings::new()
            .with_strict(false)
            .append_element_content_handler(element!("*", |el| {
                let name = el.tag_name();
                let attachment = (name == "bc-attachment"
                    && el.get_attribute("content-type").as_deref()
                        != Some("application/vnd.basecamp.mention"))
                .then(|| Attachment {
                    name: el
                        .get_attribute("filename")
                        .filter(|name| !name.is_empty())
                        .or_else(|| el.get_attribute("caption").filter(|c| !c.is_empty()))
                        .unwrap_or_else(|| "attachment".to_owned()),
                    url: el
                        .get_attribute("href")
                        .or_else(|| el.get_attribute("url"))
                        .unwrap_or_default(),
                });
                starts.borrow_mut().push(Event::Start {
                    name: name.clone(),
                    href: (name == "a").then(|| el.get_attribute("href")).flatten(),
                    attachment,
                });
                if el.can_have_content() {
                    let ends = Rc::clone(&starts);
                    let end: lol_html::EndTagHandler<'static> = Box::new(move |_| {
                        ends.borrow_mut().push(Event::End(name));
                        Ok(())
                    });
                    el.on_end_tag(end)?;
                }
                Ok(())
            }))
            .append_document_content_handler(doc_text!(|chunk| {
                if !chunk.as_str().is_empty() {
                    texts
                        .borrow_mut()
                        .push(Event::Text(chunk.as_str().to_owned()));
                }
                Ok(())
            })),
    );
    if rewritten.is_err() {
        // Not HTML lol_html can read: the text as Basecamp sent it.
        return RichText {
            text: html.trim().to_owned(),
            attachments: Vec::new(),
        };
    }
    let events = std::mem::take(&mut *events.borrow_mut());
    render(events)
}

/// The text of the parser's `events`.
fn render(events: Vec<Event>) -> RichText {
    let mut out = String::new();
    let mut attachments = Vec::new();
    // Each open link: its address and where its text starts.
    let mut links: Vec<(Option<String>, usize)> = Vec::new();
    let mut pre = 0usize;
    // Inside an attached file, whose content is left out.
    let mut skip = 0usize;
    // Inside a mention, whose figure is the person's name in the line.
    let mut mentions = 0usize;
    let mut lists: Vec<Option<usize>> = Vec::new();
    for event in events {
        match event {
            Event::Start {
                name,
                href,
                attachment,
            } => {
                if skip > 0 {
                    if name == "bc-attachment" {
                        skip += 1;
                    }
                    continue;
                }
                if mentions == 0 && BLOCKS.contains(&name.as_str()) {
                    newline(&mut out);
                }
                match name.as_str() {
                    // A line break, even on an empty line: Trix writes blank lines so.
                    "br" if mentions == 0 => out.push('\n'),
                    "pre" => pre += 1,
                    "ul" => lists.push(None),
                    "ol" => lists.push(Some(0)),
                    "li" => {
                        let marker = match lists.last_mut() {
                            Some(Some(n)) => {
                                *n += 1;
                                format!("{n}. ")
                            }
                            _ => "- ".to_owned(),
                        };
                        out.push_str(&"  ".repeat(lists.len().saturating_sub(1)));
                        out.push_str(&marker);
                    }
                    "a" => links.push((href, out.len())),
                    "bc-attachment" => match attachment {
                        Some(attachment) => {
                            out.push_str(&format!("[{}]", attachment.name));
                            attachments.push(attachment);
                            skip = 1;
                        }
                        None => mentions += 1,
                    },
                    _ => {}
                }
            }
            Event::End(name) => {
                if skip > 0 {
                    if name == "bc-attachment" {
                        skip -= 1;
                    }
                    continue;
                }
                match name.as_str() {
                    "bc-attachment" => mentions = mentions.saturating_sub(1),
                    "pre" => pre = pre.saturating_sub(1),
                    "ul" | "ol" => {
                        lists.pop();
                    }
                    "a" => {
                        if let Some((Some(href), start)) = links.pop() {
                            let shown = out.get(start..).unwrap_or_default().trim();
                            if !href.is_empty() && shown != href {
                                out.push_str(&format!(" ({href})"));
                            }
                        }
                    }
                    _ => {}
                }
                if mentions == 0 && BLOCKS.contains(&name.as_str()) {
                    newline(&mut out);
                }
            }
            Event::Text(text) => {
                if skip > 0 {
                    continue;
                }
                let text = decode_entities(&text);
                if pre > 0 {
                    out.push_str(&text);
                } else {
                    for (i, word) in text.split_ascii_whitespace().enumerate() {
                        let space = i > 0 || text.starts_with(|c: char| c.is_ascii_whitespace());
                        if space && !out.is_empty() && !out.ends_with([' ', '\n']) {
                            out.push(' ');
                        }
                        out.push_str(word);
                    }
                    if text.ends_with(|c: char| c.is_ascii_whitespace())
                        && !out.is_empty()
                        && !out.ends_with([' ', '\n'])
                    {
                        out.push(' ');
                    }
                }
            }
        }
    }
    // Lines lose trailing spaces, and blank lines never come two in a row.
    let mut text = String::new();
    let mut blank = false;
    for line in out.lines().map(str::trim_end) {
        if line.is_empty() {
            blank = !text.is_empty();
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
            if blank {
                text.push('\n');
            }
        }
        blank = false;
        text.push_str(line);
    }
    RichText { text, attachments }
}

/// Ends `out`'s line, unless it is at a line's start.
fn newline(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// `text` with HTML's character references decoded: the named ones Basecamp writes, and
/// numeric ones. Others stay as written.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => match name.strip_prefix('#') {
                    Some(hex) if hex.starts_with(['x', 'X']) => u32::from_str_radix(&hex[1..], 16)
                        .ok()
                        .and_then(char::from_u32),
                    Some(dec) => dec.parse().ok().and_then(char::from_u32),
                    None => None,
                },
            };
            c.map(|c| (c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Plain `text` as Basecamp rich text: escaped, each line a `<div>`, web addresses links.
fn text_to_html(text: &str) -> String {
    text.lines()
        .map(|line| {
            let mut html = String::new();
            for (i, word) in line.split(' ').enumerate() {
                if i > 0 {
                    html.push(' ');
                }
                if word.starts_with("https://") || word.starts_with("http://") {
                    // Punctuation that ends a sentence is not part of the address.
                    let url = escape(&word[..url_len(word)]);
                    let after = escape(&word[url_len(word)..]);
                    html.push_str(&format!("<a href=\"{url}\">{url}</a>{after}"));
                } else {
                    html.push_str(&escape(word));
                }
            }
            if html.trim().is_empty() {
                "<div><br></div>".to_owned()
            } else {
                format!("<div>{html}</div>")
            }
        })
        .collect()
}

/// How much of `word`, a web address, is the address: all but its trailing punctuation.
fn url_len(word: &str) -> usize {
    word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')'])
        .len()
}

/// `text` escaped for HTML text and attribute values.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests;
