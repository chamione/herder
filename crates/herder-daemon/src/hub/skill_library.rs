//! The hub's skill library (`docs/specs/hub-skills.md`): kept in the hub store, changed by
//! the hub's own clients and by hosts on behalf of theirs, and sent to every host after its
//! hello and on every change ([`SkillLibrary::subscribe`]).
//!
//! A write is checked as a daemon checks its own: a valid name, a `SKILL.md`, valid paths and
//! at most [`herder_protocol::MAX_SKILL_BYTES`]. An import from a client of the hub is cloned
//! here, beside the hub's database; a host clones its own and sends the files. The hub's
//! clients get the library as a `skills_status` that says it is the hub's; the hub runs no
//! CLIs, so it reaches no provider here.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, HubSkill, LibrarySkill, SkillWriteBody,
    SkillsStatus, Timestamp,
};
use tokio::sync::watch;
use tracing::warn;

use super::{HubStore, blocking};
use crate::fanout::Fanout;
use crate::skills::{check_put, clone_skill, description};

/// The hub's skill library.
pub(crate) struct SkillLibrary {
    store: Arc<Mutex<HubStore>>,
    fanout: Arc<Fanout>,
    /// Where imports are cloned: the hub database's dir.
    scratch: PathBuf,
    /// The library as last read from the store.
    library: watch::Sender<Arc<Vec<HubSkill>>>,
    /// Held across each write and the read of the library after it, so hosts never get an
    /// older library after a newer one.
    writing: tokio::sync::Mutex<()>,
}

impl SkillLibrary {
    /// The library in `store`, shown to the clients of `fanout`.
    pub(crate) fn new(store: Arc<Mutex<HubStore>>, fanout: Arc<Fanout>) -> Self {
        let (skills, scratch) = {
            // Every write is one transaction, so a poisoned store is consistent.
            let store = store.lock().unwrap_or_else(PoisonError::into_inner);
            let skills = store.skills().unwrap_or_else(|err| {
                warn!("cannot read the hub's skill library: {err}");
                Vec::new()
            });
            let scratch = store.path().parent().map(PathBuf::from).unwrap_or_default();
            (skills, scratch)
        };
        fanout.skills_status(status(&skills));
        Self {
            store,
            fanout,
            scratch,
            library: watch::Sender::new(Arc::new(skills)),
            writing: tokio::sync::Mutex::new(()),
        }
    }

    /// The library now, and each change.
    pub(crate) fn subscribe(&self) -> watch::Receiver<Arc<Vec<HubSkill>>> {
        self.library.subscribe()
    }

    /// Answers a skill library command from one of the hub's clients.
    pub(crate) async fn command(&self, command: CommandBody) -> Result<CommandResult, ErrorInfo> {
        let write = match command {
            CommandBody::PutSkill { name, files } => SkillWriteBody::Put { name, files },
            CommandBody::DeleteSkill { name } => SkillWriteBody::Delete { name },
            CommandBody::ImportSkill { git_url, path } => {
                let (name, files) = clone_skill(&self.scratch, &git_url, path.as_deref()).await?;
                SkillWriteBody::Put { name, files }
            }
            CommandBody::SetSkillEnabled { name, enabled } => {
                SkillWriteBody::SetEnabled { name, enabled }
            }
            _ => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "not a skill library command".into(),
                ));
            }
        };
        self.apply(write).await?;
        Ok(CommandResult::Applied)
    }

    /// Applies `write`, from a client of the hub or a host, or refuses it and changes nothing.
    pub(crate) async fn apply(&self, write: SkillWriteBody) -> Result<(), ErrorInfo> {
        if let SkillWriteBody::Put { name, files } | SkillWriteBody::Upload { name, files, .. } =
            &write
        {
            check_put(name, files)?;
        }
        let _writing = self.writing.lock().await;
        let at = Timestamp::now();
        let (applied, skills) = blocking(&self.store, move |store| {
            let applied = match write {
                SkillWriteBody::Put { name, files } => {
                    store.put_skill(&name, &files, at)?;
                    Ok(())
                }
                SkillWriteBody::Upload {
                    name,
                    files,
                    enabled,
                } => {
                    // The hub's copy of a skill of that name wins.
                    store.add_skill(&name, &files, enabled, at)?;
                    Ok(())
                }
                SkillWriteBody::Delete { name } => {
                    if store.delete_skill(&name)? {
                        Ok(())
                    } else {
                        Err(missing(&name))
                    }
                }
                SkillWriteBody::SetEnabled { name, enabled } => {
                    if store.set_skill_enabled(&name, enabled, at)? {
                        Ok(())
                    } else {
                        Err(missing(&name))
                    }
                }
            };
            Ok((applied, store.skills()?))
        })
        .await
        .map_err(|err| error(ErrorCode::Internal, format!("{err:#}")))?;
        applied?;
        self.fanout.skills_status(status(&skills));
        self.library.send_replace(Arc::new(skills));
        Ok(())
    }
}

/// The refusal of a write to the skill `name`, which the library lacks.
fn missing(name: &str) -> ErrorInfo {
    error(
        ErrorCode::NotFound,
        format!("the library has no skill {name}"),
    )
}

/// `skills` as the hub's clients see them.
fn status(skills: &[HubSkill]) -> SkillsStatus {
    SkillsStatus {
        hub: true,
        skills: skills
            .iter()
            .map(|skill| LibrarySkill {
                name: skill.name.clone(),
                description: skill
                    .files
                    .iter()
                    .find(|file| file.path == "SKILL.md")
                    .map(|file| description(&String::from_utf8_lossy(&file.data.0)))
                    .unwrap_or_default(),
                enabled: skill.enabled,
                providers: Vec::new(),
            })
            .collect(),
        reload: Vec::new(),
        accounts: Vec::new(),
    }
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{Bytes, SkillFile};

    use super::*;

    fn md(name: &str) -> Vec<SkillFile> {
        vec![SkillFile {
            path: "SKILL.md".into(),
            data: Bytes(format!("---\nname: {name}\ndescription: Do {name}\n---\n").into_bytes()),
            executable: false,
        }]
    }

    #[tokio::test]
    async fn the_hub_answers_its_own_clients_skill_commands() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            HubStore::open(dir.path().join("hub.db")).unwrap(),
        ));
        let library = SkillLibrary::new(store, Arc::new(Fanout::default()));
        let mut hosts = library.subscribe();
        assert!(hosts.borrow_and_update().is_empty());

        library
            .command(CommandBody::PutSkill {
                name: "review".into(),
                files: md("review"),
            })
            .await
            .unwrap();
        assert!(hosts.has_changed().unwrap(), "hosts are sent the change");
        let sent = hosts.borrow_and_update().clone();
        assert_eq!(sent[0].name, "review");
        assert_eq!(status(&sent).skills[0].description, "Do review");
        assert!(status(&sent).hub);

        library
            .command(CommandBody::SetSkillEnabled {
                name: "review".into(),
                enabled: false,
            })
            .await
            .unwrap();
        assert!(!hosts.borrow_and_update()[0].enabled);

        // An upload of a name the hub has leaves the hub's copy.
        library
            .apply(SkillWriteBody::Upload {
                name: "review".into(),
                files: md("theirs"),
                enabled: true,
            })
            .await
            .unwrap();
        let kept = hosts.borrow_and_update()[0].clone();
        assert_eq!((kept.files, kept.enabled), (md("review"), false));

        // Refusals change nothing.
        let refused = library
            .command(CommandBody::PutSkill {
                name: "no-skill-md".into(),
                files: Vec::new(),
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        for command in [
            CommandBody::DeleteSkill {
                name: "missing".into(),
            },
            CommandBody::SetSkillEnabled {
                name: "missing".into(),
                enabled: true,
            },
        ] {
            let refused = library.command(command).await.unwrap_err();
            assert_eq!(refused.code, ErrorCode::NotFound);
        }
        assert!(!hosts.has_changed().unwrap());

        library
            .command(CommandBody::DeleteSkill {
                name: "review".into(),
            })
            .await
            .unwrap();
        assert!(hosts.borrow_and_update().is_empty());
    }
}
