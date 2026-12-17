//! Artifact edits the hub routes to this host: each runs in a fresh chat session as the person
//! who asked, one of this host's owners, on the host's own accounts. The session gets the
//! latest source in its folder and the artifact's version history, nothing of the sessions that
//! published earlier versions, and publishes the result as the artifact's next version: its
//! `publish` names the edit, which the hub checks (herder-sh/herder#927).
//!
//! The host tells the hub its owners, whose edits it runs, and reports each edit as started,
//! finished with the agent's last message, or failed. What it knows of its edits is kept in
//! one private file in the data dir: an edit the hub sends again is answered with its status,
//! never started twice, and one a restart cut short is reported failed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use herder_protocol::{
    ArtifactEdit, ArtifactEditId, ArtifactEditStatus, ArtifactId, ArtifactVersionId, CommandBody,
    CommandResult, EventBody, ItemBody, PermissionMode, PersonId, Role, SessionId, SessionStatus,
    UserId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{info, warn};

use super::SessionManager;
use crate::auth::Auth;

/// File in the data dir keeping this host's edits.
const FILE: &str = "artifact-edits.json";

/// How often a running edit's session is checked for the end of its turn.
const POLL: Duration = Duration::from_millis(500);

/// What this host knows of one edit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Run {
    artifact_id: ArtifactId,
    base_version_id: ArtifactVersionId,
    /// `None` while the session is being created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<ArtifactEditStatus>,
}

/// The edit an editing session runs, for its `publish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EditingSession {
    pub(crate) edit_id: ArtifactEditId,
    pub(crate) artifact_id: ArtifactId,
    pub(crate) base_version_id: ArtifactVersionId,
}

/// This host's artifact edits.
pub struct ArtifactEdits {
    auth: Arc<Auth>,
    directory: PathBuf,
    runs: Mutex<BTreeMap<ArtifactEditId, Run>>,
    /// Bumped whenever a status changes, for the hub connection to send it.
    changed: watch::Sender<u64>,
}

impl ArtifactEdits {
    /// Opens the edits kept in `data_dir`; one a restart cut short is failed.
    pub fn open(auth: Arc<Auth>, data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(FILE);
        let mut runs: BTreeMap<ArtifactEditId, Run> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        for run in runs.values_mut() {
            if matches!(run.status, None | Some(ArtifactEditStatus::Started { .. })) {
                run.status = Some(ArtifactEditStatus::Failed {
                    message: "the host restarted during this edit; ask again".to_owned(),
                });
            }
        }
        let edits = Self {
            auth,
            directory: data_dir.to_owned(),
            runs: Mutex::new(runs),
            changed: watch::Sender::new(0),
        };
        edits.save(&edits.lock())?;
        Ok(edits)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<ArtifactEditId, Run>> {
        // Every change is one assignment, so a poisoned map is consistent.
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, runs: &BTreeMap<ArtifactEditId, Run>) -> Result<()> {
        let bytes = serde_json::to_vec(runs)?;
        crate::data_dir::write_private(&self.directory, FILE, &bytes)
    }

    /// Sets `edit_id`'s status, keeps it, and tells the hub connection.
    fn set(&self, edit_id: &ArtifactEditId, status: ArtifactEditStatus) {
        let mut runs = self.lock();
        if let Some(run) = runs.get_mut(edit_id) {
            run.status = Some(status);
        }
        if let Err(err) = self.save(&runs) {
            warn!(%edit_id, "cannot keep an artifact edit's status: {err:#}");
        }
        drop(runs);
        self.changed.send_modify(|count| *count += 1);
    }

    /// The people whose edits this host runs: its owners.
    pub(crate) fn editors(&self) -> Vec<PersonId> {
        self.auth
            .people()
            .into_iter()
            .filter(|person| person.role == Role::Owner)
            .map(|person| person.person_id)
            .collect()
    }

    /// Wakes on every status change.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The status of every edit that has one.
    pub(crate) fn statuses(&self) -> Vec<(ArtifactEditId, ArtifactEditStatus)> {
        self.lock()
            .iter()
            .filter_map(|(id, run)| Some((id.clone(), run.status.clone()?)))
            .collect()
    }

    /// The edit `session_id` runs, if it is an editing session.
    pub(crate) fn of_session(&self, session_id: &SessionId) -> Option<EditingSession> {
        self.lock()
            .iter()
            .find_map(|(edit_id, run)| match &run.status {
                Some(ArtifactEditStatus::Started {
                    session_id: started,
                }) if started == session_id => Some(EditingSession {
                    edit_id: edit_id.clone(),
                    artifact_id: run.artifact_id.clone(),
                    base_version_id: run.base_version_id.clone(),
                }),
                _ => None,
            })
    }
}

impl SessionManager {
    /// Runs the artifact edits the hub routes to this host, as `edits` keeps them; once.
    pub fn edit_artifacts(&self, edits: Arc<ArtifactEdits>) -> Result<()> {
        self.inner
            .artifact_edits
            .set(edits)
            .map_err(|_| anyhow::anyhow!("artifact edits are run already"))
    }

    /// This host's artifact edits; `None` when it runs none.
    pub(crate) fn artifact_edits(&self) -> Option<&Arc<ArtifactEdits>> {
        self.inner.artifact_edits.get()
    }

    /// Takes `edit` from the hub: starts it, unless this host has it already, whose status
    /// is then sent again.
    pub(crate) fn take_artifact_edit(&self, edit: ArtifactEdit) {
        let Some(edits) = self.artifact_edits().cloned() else {
            return;
        };
        {
            let mut runs = edits.lock();
            if runs.contains_key(&edit.edit_id) {
                drop(runs);
                edits.changed.send_modify(|count| *count += 1);
                return;
            }
            runs.insert(
                edit.edit_id.clone(),
                Run {
                    artifact_id: edit.artifact_id.clone(),
                    base_version_id: edit.base_version_id.clone(),
                    status: None,
                },
            );
            if let Err(err) = edits.save(&runs) {
                warn!(edit_id = %edit.edit_id, "cannot keep an artifact edit: {err:#}");
            }
        }
        let sessions = self.clone();
        tokio::spawn(async move {
            let edit_id = edit.edit_id.clone();
            let status = match sessions.run_artifact_edit(&edits, edit).await {
                Ok(status) => status,
                Err(message) => ArtifactEditStatus::Failed { message },
            };
            info!(%edit_id, ?status, "artifact edit ended");
            edits.set(&edit_id, status);
        });
    }

    /// Runs `edit` to the end of its session's turn.
    async fn run_artifact_edit(
        &self,
        edits: &ArtifactEdits,
        edit: ArtifactEdit,
    ) -> Result<ArtifactEditStatus, String> {
        // A person is their own user here.
        let by = UserId::new(edit.person_id.as_str());
        if edits.auth.role(&by) != Some(Role::Owner) {
            return Err("you are not an owner of this host, so it runs no edits for you".into());
        }
        let created = self
            .handle(
                by.clone(),
                CommandBody::CreateSession {
                    repo: None,
                    project_id: None,
                    chat: true,
                    branch: None,
                    account_id: None,
                    provider: None,
                    model: None,
                    // Its files are its own; the artifact it reads is anyone's, so commands
                    // wait for the owner.
                    permission_mode: Some(PermissionMode::AutoEdit),
                    failover_pin: None,
                },
            )
            .await
            .map_err(|err| err.message)?;
        let CommandResult::SessionCreated { session_id } = created else {
            return Err("the host created no session".into());
        };
        let folder = self
            .worktree(&session_id)
            .await
            .map_err(|err| err.message)?;
        let name = file_name(&edit.file.name);
        let source = folder.join(&name);
        let data = edit.file.data.0.clone();
        tokio::task::spawn_blocking(move || std::fs::write(&source, data))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| format!("cannot write the source: {err}"))?;
        edits.set(
            &edit.edit_id,
            ArtifactEditStatus::Started {
                session_id: session_id.clone(),
            },
        );
        let text = prompt(&edit, &name);
        self.handle(
            by,
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text,
                images: Vec::new(),
                files: Vec::new(),
            },
        )
        .await
        .map_err(|err| err.message)?;
        let reply = self.first_turn_end(&session_id).await?;
        Ok(ArtifactEditStatus::Finished { reply })
    }

    /// Waits until `session_id`'s first turn ended; its last message, or why it failed.
    pub(crate) async fn first_turn_end(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<String>, String> {
        let (mut after, mut started, mut status, mut reply) = (0, false, None, None);
        loop {
            let events = self
                .read_since(session_id, after, 512)
                .await
                .map_err(|err| format!("{err:#}"))?;
            for event in &events {
                after = event.seq;
                match &event.body {
                    EventBody::TurnStarted { .. } => started = true,
                    EventBody::SessionStatusChanged { status: now, .. } => status = Some(*now),
                    EventBody::ItemAdded { item } => {
                        if let ItemBody::AssistantMessage { text } = &item.body {
                            reply = Some(text.clone());
                        }
                    }
                    _ => {}
                }
            }
            match status {
                Some(SessionStatus::Idle) if started => return Ok(reply),
                Some(
                    SessionStatus::Error
                    | SessionStatus::NeedsLogin
                    | SessionStatus::Archived
                    | SessionStatus::Moved,
                ) => {
                    return Err(reply.unwrap_or_else(|| {
                        "the agent stopped before it finished; see the session on the host"
                            .to_owned()
                    }));
                }
                _ => {}
            }
            if events.is_empty() {
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

/// A plain file name for `name`, which came from the hub.
fn file_name(name: &str) -> String {
    Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.starts_with('.'))
        .map_or_else(|| "artifact.html".to_owned(), str::to_owned)
}

/// What the editing session's agent is asked: the request, with the artifact, its file and
/// its history.
fn prompt(edit: &ArtifactEdit, name: &str) -> String {
    let mut history = String::new();
    for (index, version) in edit.versions.iter().enumerate() {
        let number = edit.versions.len() - index;
        history.push_str(&format!(
            "- Version {number}, {}: \"{}\"",
            version.published_at.strftime("%Y-%m-%d %H:%M UTC"),
            version.title
        ));
        if let Some(request) = &version.request {
            history.push_str(&format!(" (made for this request: {request})"));
        }
        history.push('\n');
    }
    format!(
        "Edit the web artifact \"{title}\". Its latest version is `{name}` in your working \
         directory.\n\n\
         The request:\n{request}\n\n\
         Its versions, newest first:\n{history}\n\
         Change `{name}` as asked, keeping it one self-contained file that works offline. \
         Then publish it once with the `publish` tool: `path` \"{name}\", `artifact` \
         \"{artifact}\", and a short `title`. Finish with one or two sentences on what you \
         changed.",
        title = edit.title,
        request = edit.request,
        artifact = edit.artifact_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_keeps_a_plain_name() {
        assert_eq!(file_name("report.html"), "report.html");
        assert_eq!(file_name("../../etc/passwd"), "passwd");
        assert_eq!(file_name("/abs/page.svg"), "page.svg");
        assert_eq!(file_name(".."), "artifact.html");
        assert_eq!(file_name(".bashrc"), "artifact.html");
        assert_eq!(file_name(""), "artifact.html");
    }

    #[test]
    fn an_edit_cut_short_by_a_restart_is_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Arc::new(Auth::open(tmp.path()).unwrap());
        let runs = BTreeMap::from([
            (
                ArtifactEditId::new("running"),
                Run {
                    artifact_id: ArtifactId::new("a"),
                    base_version_id: ArtifactVersionId::new("v"),
                    status: Some(ArtifactEditStatus::Started {
                        session_id: SessionId::new("s"),
                    }),
                },
            ),
            (
                ArtifactEditId::new("done"),
                Run {
                    artifact_id: ArtifactId::new("a"),
                    base_version_id: ArtifactVersionId::new("v"),
                    status: Some(ArtifactEditStatus::Finished { reply: None }),
                },
            ),
        ]);
        std::fs::write(tmp.path().join(FILE), serde_json::to_vec(&runs).unwrap()).unwrap();
        let edits = ArtifactEdits::open(auth, tmp.path()).unwrap();
        let statuses: BTreeMap<_, _> = edits.statuses().into_iter().collect();
        assert!(matches!(
            statuses[&ArtifactEditId::new("running")],
            ArtifactEditStatus::Failed { .. }
        ));
        assert_eq!(
            statuses[&ArtifactEditId::new("done")],
            ArtifactEditStatus::Finished { reply: None }
        );
        assert!(edits.of_session(&SessionId::new("s")).is_none());
    }
}
