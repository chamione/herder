//! A tracker as the hub's tasks use it, through a connection: the agent's tasks in a source,
//! a task's details, comments and handing a task back. Every call blocks, so callers run them
//! on a blocking thread.

use herder_protocol::{TaskRef, TaskSource, Tracker, TrackerList, TrackerProject};

use crate::hub::store::TrackerLink;
use crate::trackers::auth::Credential;
use crate::trackers::{basecamp, jira};

/// The label a Jira issue handed to the agent carries; removed when the task is handed back.
pub(crate) const JIRA_LABEL: &str = "herder";

/// Where the trackers' APIs are: theirs, but in tests.
#[derive(Clone, Debug)]
pub(crate) struct Apis {
    /// Basecamp's API, without the account id.
    pub(crate) basecamp: String,
}

impl Default for Apis {
    fn default() -> Self {
        Self {
            basecamp: basecamp::BASE.to_owned(),
        }
    }
}

/// A tracker reached through one of the hub's connections.
pub(crate) enum Conn {
    Basecamp {
        client: basecamp::Client,
        /// The connection's Basecamp person.
        me: u64,
    },
    Jira {
        client: jira::Jira,
        /// The site's web address, which issue pages are under.
        site: String,
    },
}

impl Conn {
    /// The tracker through `link`, signed in with `credential`, the connection's.
    pub(crate) fn open(
        credential: Credential,
        apis: &Apis,
        link: &TrackerLink,
    ) -> Result<Self, String> {
        match credential {
            Credential::Basecamp { account, token } => {
                let me = link
                    .account_id
                    .parse()
                    .map_err(|_| format!("`{}` is not a Basecamp person's id", link.account_id))?;
                Ok(Self::Basecamp {
                    client: basecamp::Client::at(&apis.basecamp, account, token),
                    me,
                })
            }
            Credential::Jira(auth) => {
                // An API token's site is the one it signs in to; an OAuth connection's is the
                // one it records.
                let site = match &auth {
                    jira::Auth::ApiToken { site, .. } => site_url(site),
                    jira::Auth::OAuth { .. } => site_url(&link.site),
                };
                Ok(Self::Jira {
                    client: jira::Jira::new(auth),
                    site,
                })
            }
        }
    }

    /// The projects the connection sees, each Basecamp project with its to-do lists, by
    /// name.
    pub(crate) fn projects(&self) -> Result<Vec<TrackerProject>, String> {
        let mut projects = match self {
            Self::Basecamp { client, .. } => {
                let mut projects = Vec::new();
                for project in client.projects().map_err(|err| err.to_string())? {
                    let lists = match project.todoset {
                        Some(todoset) => client
                            .todolists(project.id, todoset)
                            .map_err(|err| err.to_string())?
                            .into_iter()
                            .map(|list| TrackerList {
                                id: list.id.to_string(),
                                name: list.name,
                            })
                            .collect(),
                        None => Vec::new(),
                    };
                    projects.push(TrackerProject {
                        id: project.id.to_string(),
                        name: project.name,
                        lists,
                    });
                }
                projects
            }
            Self::Jira { client, .. } => client
                .projects()
                .map_err(|err| err.to_string())?
                .into_iter()
                .map(|(id, name)| TrackerProject {
                    id,
                    name,
                    lists: Vec::new(),
                })
                .collect(),
        };
        projects.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(projects)
    }

    /// The agent's open tasks in `source`: in Basecamp, the to-dos assigned to the
    /// connection's person in its project and list; in Jira, the issues its JQL matches that
    /// are not done.
    pub(crate) fn agent_tasks(&self, source: &TaskSource) -> Result<Vec<Found>, String> {
        match self {
            Self::Basecamp { client, me } => {
                let project = basecamp_id(&source.tracker_project, "project")?;
                let list = source
                    .filter
                    .as_deref()
                    .map(|list| basecamp_id(list, "to-do list"))
                    .transpose()?;
                let todos = client
                    .assigned_todos_in(*me, basecamp::Source { project, list })
                    .map_err(|err| err.to_string())?;
                Ok(todos
                    .into_iter()
                    .map(|todo| Found {
                        task_id: todo.id.to_string(),
                        url: todo.url,
                        title: todo.title,
                    })
                    .collect())
            }
            Self::Jira { client, site, .. } => {
                let jql = jira::agent_jql(&source.tracker_project, source.filter.as_deref());
                let issues = client.search(&jql).map_err(|err| err.to_string())?;
                Ok(issues
                    .into_iter()
                    .filter(|issue| !issue.done)
                    .map(|issue| Found {
                        url: format!("{site}/browse/{}", issue.key),
                        task_id: issue.key,
                        title: issue.summary,
                    })
                    .collect())
            }
        }
    }

    /// The open tasks assigned to the connection's own account, across every tracker project
    /// it sees: in Basecamp, the to-dos assigned to its person; in Jira, the issues assigned
    /// to it that are not done.
    pub(crate) fn assigned(&self) -> Result<Vec<Assigned>, String> {
        match self {
            Self::Basecamp { client, me } => Ok(client
                .assigned_todos(*me)
                .map_err(|err| err.to_string())?
                .into_iter()
                .map(|todo| Assigned {
                    found: Found {
                        task_id: todo.id.to_string(),
                        url: todo.url,
                        title: todo.title,
                    },
                    tracker_project: todo.project.to_string(),
                    tracker_project_name: todo.project_name,
                })
                .collect()),
            Self::Jira { client, site } => Ok(client
                .assigned_to_me()
                .map_err(|err| err.to_string())?
                .into_iter()
                .map(|issue| jira_task(site, issue))
                .collect()),
        }
    }

    /// The task `task_id` as the connection sees it: in Basecamp, one of the to-dos assigned
    /// to its person; in Jira, any issue it can read. `None` when it cannot find it.
    pub(crate) fn find(&self, task_id: &str) -> Result<Option<Assigned>, String> {
        match self {
            Self::Basecamp { .. } => Ok(self
                .assigned()?
                .into_iter()
                .find(|task| task.found.task_id == task_id)),
            Self::Jira { client, site } => match client.issue(task_id) {
                Ok(issue) => Ok(Some(jira_task(site, issue.issue))),
                Err(jira::Error::NotFound { .. }) => Ok(None),
                Err(err) => Err(err.to_string()),
            },
        }
    }

    /// `task`, in tracker project `project`, read whole; `None` once the tracker has no such
    /// task, or the connection cannot see it.
    pub(crate) fn details(&self, task: &TaskRef, project: &str) -> Result<Option<Details>, String> {
        match self {
            Self::Basecamp { client, .. } => {
                let (project, id) = basecamp_task(task, project)?;
                let todo = match client.todo(project, id) {
                    Ok(todo) => todo,
                    Err(basecamp::Error::NotFound(_)) => return Ok(None),
                    Err(err) => return Err(err.to_string()),
                };
                Ok(Some(Details {
                    title: todo.title,
                    url: todo.url,
                    description: todo.description,
                    comments: todo
                        .comments
                        .into_iter()
                        .map(|comment| format!("{}: {}", comment.creator.name, comment.text))
                        .collect(),
                    attachments: todo
                        .attachments
                        .into_iter()
                        .map(|file| (file.name, file.url))
                        .collect(),
                }))
            }
            Self::Jira { client, site, .. } => {
                let issue = match client.issue(&task.task_id) {
                    Ok(issue) => issue,
                    Err(jira::Error::NotFound { .. }) => return Ok(None),
                    Err(err) => return Err(err.to_string()),
                };
                Ok(Some(Details {
                    url: format!("{site}/browse/{}", issue.issue.key),
                    title: issue.issue.summary,
                    description: issue.description,
                    comments: issue
                        .comments
                        .into_iter()
                        .map(|comment| {
                            let author = comment
                                .author
                                .map_or_else(|| "Someone".to_owned(), |user| user.display_name);
                            format!("{author}: {}", comment.body)
                        })
                        .collect(),
                    attachments: issue
                        .attachments
                        .into_iter()
                        .map(|file| (file.filename, file.url))
                        .collect(),
                }))
            }
        }
    }

    /// Posts `text` on `task`, in tracker project `project`.
    pub(crate) fn comment(&self, task: &TaskRef, project: &str, text: &str) -> Result<(), String> {
        match self {
            Self::Basecamp { client, .. } => {
                let (project, id) = basecamp_task(task, project)?;
                client
                    .comment(project, id, text)
                    .map_err(|err| err.to_string())
            }
            Self::Jira { client, .. } => client
                .comment(&task.task_id, text)
                .map_err(|err| err.to_string()),
        }
    }

    /// Hands `task`, in tracker project `project`, back to whoever created it: in Basecamp,
    /// its creator takes the connection's person's place among its assignees; in Jira, it is
    /// assigned to its reporter and loses the `herder` label.
    pub(crate) fn hand_back(&self, task: &TaskRef, project: &str) -> Result<(), String> {
        match self {
            Self::Basecamp { client, me } => {
                let (project, id) = basecamp_task(task, project)?;
                let todo = client.todo(project, id).map_err(|err| err.to_string())?;
                client
                    .reassign(project, id, *me, todo.creator.id)
                    .map_err(|err| err.to_string())
            }
            Self::Jira { client, .. } => {
                let issue = client
                    .issue(&task.task_id)
                    .map_err(|err| err.to_string())?
                    .issue;
                if let Some(reporter) = &issue.reporter {
                    client
                        .assign(&task.task_id, &reporter.account_id)
                        .map_err(|err| err.to_string())?;
                }
                if issue.labels.iter().any(|label| label == JIRA_LABEL) {
                    client
                        .remove_label(&task.task_id, JIRA_LABEL)
                        .map_err(|err| err.to_string())?;
                }
                Ok(())
            }
        }
    }
}

/// An open task of the agent's, as a source lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) task_id: String,
    pub(crate) url: String,
    pub(crate) title: String,
}

/// A task assigned to a connection's own account, with the tracker project it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub(crate) found: Found,
    pub(crate) tracker_project: String,
    pub(crate) tracker_project_name: String,
}

/// A Jira issue as a task of its project, whose key names it.
fn jira_task(site: &str, issue: jira::Issue) -> Assigned {
    Assigned {
        found: Found {
            url: format!("{site}/browse/{}", issue.key),
            task_id: issue.key,
            title: issue.summary,
        },
        tracker_project_name: issue.project_key.clone(),
        tracker_project: issue.project_key,
    }
}

/// The tracker project `task` is in, as a source names it: a Basecamp project's id, from the
/// to-do's page, or a Jira project's key, from the issue's key; empty when neither tells.
pub(crate) fn tracker_project(task: &TaskRef) -> String {
    match task.tracker {
        Tracker::Basecamp => basecamp_project(&task.url)
            .map(|project| project.to_string())
            .unwrap_or_default(),
        Tracker::Jira => task
            .task_id
            .rsplit_once('-')
            .map(|(project, _)| project.to_owned())
            .unwrap_or_default(),
    }
}

/// What a task's prompt is filled in with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Details {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) description: String,
    /// Each comment as `author: text`, oldest first.
    pub(crate) comments: Vec<String>,
    /// Each attachment's name and URL.
    pub(crate) attachments: Vec<(String, String)>,
}

/// A Jira site as a web address: `example.atlassian.net` with `https://`, one with a scheme as
/// it is.
fn site_url(site: &str) -> String {
    let site = site.trim_end_matches('/');
    if site.contains("://") {
        site.to_owned()
    } else {
        format!("https://{site}")
    }
}

fn basecamp_id(id: &str, what: &str) -> Result<u64, String> {
    id.parse()
        .map_err(|_| format!("`{id}` is not a Basecamp {what}'s id"))
}

/// A Basecamp task's project and to-do ids: `project`, else the project its URL names.
fn basecamp_task(task: &TaskRef, project: &str) -> Result<(u64, u64), String> {
    let id = basecamp_id(&task.task_id, "to-do")?;
    let project = match project {
        "" => basecamp_project(&task.url)
            .ok_or_else(|| format!("{} names no Basecamp project", task.url))?,
        project => basecamp_id(project, "project")?,
    };
    Ok((project, id))
}

/// The Basecamp project a to-do's page is in, from its `/buckets/<project>/` part.
pub(crate) fn basecamp_project(url: &str) -> Option<u64> {
    let (_, rest) = url.split_once("/buckets/")?;
    rest.split('/').next()?.parse().ok()
}
