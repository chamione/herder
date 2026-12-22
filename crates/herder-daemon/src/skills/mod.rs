//! The skill library ([`herder_protocol::SkillsStatus`]): a folder per skill at
//! `<data_dir>/skills`, and the links that hand its enabled skills to each CLI.
//!
//! # The library
//!
//! Each skill is a plain folder `<data_dir>/skills/<name>` holding a `SKILL.md`. `put_skill`
//! replaces a skill's folder with exactly its files, writing them beside it first so a failed
//! write leaves the old folder; `delete_skill` removes it. `import_skill` clones the
//! repository it names with the git access the daemon's user has, then puts the folder as
//! `put_skill` would; nothing else here runs git. Which skills are disabled is kept in
//! `<data_dir>/skills.json`.
//!
//! # The hub's library
//!
//! A daemon linked to a hub (`docs/specs/hub-skills.md`) has the hub's library instead. The
//! hub sends all of it after each hello and whenever it changes, and [`Skills::mirror`] makes
//! the folders exactly that and takes its disabled skills as this machine's. A skill command
//! sent here is checked here, an import cloned here, and then forwarded to the hub over the
//! replication connection, which attaches itself with [`Skills::attach`]; the client is
//! answered once the hub applied it, by which time its new library is mirrored here. While
//! the hub cannot be reached, the command fails with `unavailable` and the library here stays
//! as last mirrored. When a daemon first links, before it mirrors anything, it uploads its own
//! skills the hub lacks ([`Skills::uploads`]); `skills.json` then records that the folders are
//! the hub's, so a later link uploads again only after an unlink.
//!
//! # Delivery
//!
//! `<data_dir>/skill-links` is herder's own layout of the enabled skills: `enabled`,
//! `claude/.claude/skills` and `cursor/skills` each hold a link per enabled skill to its
//! folder in the library, and nothing for a disabled one. Each CLI is pointed at its layout
//! when it starts:
//!
//! | CLI      | How                                                  | A running session sees a change |
//! | -------- | ---------------------------------------------------- | ------------------------------- |
//! | Claude   | `--add-dir <links>/claude`                           | at once: it watches the dir     |
//! | Codex    | `$CODEX_HOME/skills/herder` → `<links>/enabled`      | at its next turn                |
//! | Cursor   | `--plugin-dir <links>/cursor`, a plugin named herder | in sessions started after it    |
//! | OpenCode | `skills.paths` in `OPENCODE_CONFIG_CONTENT`          | in sessions started after it    |
//!
//! Claude 2.1.288 loads `.claude/skills` of every added dir, as plain `/name`, and follows a
//! link per skill but not a link in place of `.claude/skills` itself, hence the link per skill
//! in a real dir. The Codex link is the one thing herder adds to Codex's config dir; Codex's
//! app-server watches its skills. Cursor reads plugins and OpenCode its config only as they
//! start. Grok and Gemini take no extra skills.
//!
//! # A session's skills
//!
//! A session's skills (`session_skills`) are the enabled library skills its CLI loads, the
//! project skills checked in to its worktree, and its account's skills. Project skills are
//! every `<name>/SKILL.md` in a `.claude/skills` or `.agents/skills` dir, at the top of the
//! worktree or in a nested dir such as `web/.claude/skills`, where the session's CLI looks:
//! Claude in `.claude`, Codex in `.agents`, Cursor and OpenCode in both. Account skills are
//! every `SKILL.md` in the `skills` dir of a Claude or Codex account's config dir, or in a
//! folder within it, such as the skills Claude syncs from claude.ai, but none in a hidden
//! folder or in herder's own library. They are sent when the daemon starts for every session
//! not archived, when a session's CLI starts, and again whenever the library changes or a
//! client connects.

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use herder_protocol::{
    AccountId, AccountSkills, Bytes, CommandBody, CommandResult, ErrorCode, ErrorInfo, HubSkill,
    LibrarySkill, MAX_SKILL_BYTES, Provider, ProviderReload, SessionId, SessionSkill, SkillFile,
    SkillReload, SkillSource, SkillWriteBody, SkillWriteOutcome, SkillsStatus, is_valid_skill_name,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::warn;

use crate::fanout::Fanout;
use crate::worktree::git;

/// How long `import_skill`'s clone may take before it is given up.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the hub gets to apply a forwarded write.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// The CLIs herder hands the library to, and when their running sessions see a change.
const RELOAD: [(Provider, SkillReload); 4] = [
    (Provider::Claude, SkillReload::Live),
    (Provider::Codex, SkillReload::NextTurn),
    (Provider::Cursor, SkillReload::NextSession),
    (Provider::Opencode, SkillReload::NextSession),
];

/// Where a skill library publishes what clients see.
pub trait SkillsSink: Send + Sync {
    /// The library changed.
    fn skills_status(&self, status: SkillsStatus);
    /// A session's skills changed.
    fn session_skills(&self, session_id: &SessionId, skills: Vec<SessionSkill>);
}

impl SkillsSink for Fanout {
    fn skills_status(&self, status: SkillsStatus) {
        Fanout::skills_status(self, status);
    }

    fn session_skills(&self, session_id: &SessionId, skills: Vec<SessionSkill>) {
        Fanout::session_skills(self, session_id, skills);
    }
}

/// The skill library of one daemon.
pub struct Skills {
    data_dir: PathBuf,
    /// `<data_dir>/skills`.
    library: PathBuf,
    /// `<data_dir>/skill-links`.
    links: PathBuf,
    /// The CLIs on this machine the library reaches.
    providers: Vec<Provider>,
    sink: Arc<dyn SkillsSink>,
    /// Held across every change to the library, the links or what is disabled.
    state: Mutex<State>,
    /// The enabled library skills as names and descriptions, as last published; read at every
    /// CLI start, so it never waits for a change.
    enabled: std::sync::Mutex<Vec<(String, String)>>,
    /// Sessions whose skills were sent.
    sessions: std::sync::Mutex<HashMap<SessionId, Listed>>,
    /// Each account with the config dir its CLI reads skills from, as last set.
    accounts: std::sync::Mutex<Vec<(AccountId, PathBuf)>>,
    /// Each account's skills, as last published.
    account_skills: std::sync::Mutex<HashMap<AccountId, Vec<SessionSkill>>>,
    /// Whether the library is the hub's, and where its writes go.
    hub: std::sync::Mutex<HubLink>,
}

/// The hub a daemon's library is the hub's of.
#[derive(Default)]
struct HubLink {
    /// Whether the daemon is linked to a hub it connects to.
    linked: bool,
    /// The open replication connection, by its number, and where its writes go.
    connection: Option<(u64, mpsc::UnboundedSender<Forward>)>,
    /// Connections attached so far, to number the next.
    attached: u64,
}

/// A write for the hub, sent on the replication connection.
pub struct Forward {
    /// The write.
    pub write: SkillWriteBody,
    /// Where the hub's answer goes.
    pub answer: oneshot::Sender<SkillWriteOutcome>,
}

/// Detaches its connection when dropped.
pub struct Attached<'a> {
    skills: &'a Skills,
    number: u64,
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let mut hub = self.skills.hub_lock();
        if hub
            .connection
            .as_ref()
            .is_some_and(|(number, _)| *number == self.number)
        {
            hub.connection = None;
        }
    }
}

/// What a session's skills are made of: its CLI's provider, its account and its project
/// skills.
struct Listed {
    provider: Provider,
    account_id: AccountId,
    project: Vec<SessionSkill>,
}

#[derive(Debug, Default)]
struct State {
    /// What `<data_dir>/skills.json` holds.
    saved: Saved,
}

/// The library's settings on this machine, in `<data_dir>/skills.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    /// Skills not handed to any CLI here: this machine's choice, or the hub's as last
    /// mirrored.
    #[serde(default)]
    disabled: BTreeSet<String>,
    /// Whether the folders are the hub's, as last mirrored, so this machine's own skills were
    /// uploaded already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hub: bool,
}

impl Skills {
    /// The library kept in `data_dir`, reaching the CLIs of `providers` and published to
    /// `sink`. Creates the link layout; changes no skill.
    pub fn open(
        data_dir: &Path,
        providers: &[Provider],
        sink: Arc<dyn SkillsSink>,
    ) -> anyhow::Result<Self> {
        let saved = match fs::read(data_dir.join("skills.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(err) => return Err(err.into()),
        };
        let links = data_dir.join("skill-links");
        let skills = Self {
            data_dir: data_dir.to_owned(),
            library: data_dir.join("skills"),
            providers: RELOAD
                .iter()
                .map(|(provider, _)| provider.clone())
                .filter(|provider| providers.contains(provider))
                .collect(),
            sink,
            state: Mutex::new(State { saved }),
            enabled: std::sync::Mutex::new(Vec::new()),
            sessions: std::sync::Mutex::new(HashMap::new()),
            accounts: std::sync::Mutex::new(Vec::new()),
            account_skills: std::sync::Mutex::new(HashMap::new()),
            hub: std::sync::Mutex::default(),
            links,
        };
        for dir in skills.link_dirs() {
            fs::create_dir_all(dir)?;
        }
        let plugin = skills.links.join("cursor/.cursor-plugin");
        fs::create_dir_all(&plugin)?;
        fs::write(
            plugin.join("plugin.json"),
            serde_json::json!({
                "name": "herder",
                "description": "The skill library herder keeps on this machine",
            })
            .to_string(),
        )?;
        Ok(skills)
    }

    /// Publishes the library and the accounts' skills, read afresh; for the daemon's start and
    /// each client that connects. Skipped while a change runs, which publishes when done.
    pub async fn refresh(&self) {
        let Ok(state) = self.state.try_lock() else {
            return;
        };
        self.publish(&state).await;
    }

    /// Sets the accounts whose skills sessions see: each with the config dir its CLI reads
    /// skills from. They are read at the next publish.
    pub fn set_accounts(&self, accounts: Vec<(AccountId, PathBuf)>) {
        *self.accounts.lock().unwrap_or_else(PoisonError::into_inner) = accounts;
    }

    /// Records whether the daemon is linked to a hub it connects to: from then on the
    /// library is the hub's, and its writes go there. An unlink leaves the folders as they are,
    /// as the machine's own, which a later link uploads. Publishes the change in the
    /// background.
    pub fn set_linked(self: &Arc<Self>, linked: bool) {
        {
            let mut hub = self.hub_lock();
            if hub.linked == linked {
                return;
            }
            hub.linked = linked;
            hub.connection = None;
        }
        let skills = Arc::clone(self);
        tokio::spawn(async move {
            let mut state = skills.state.lock().await;
            if !skills.linked() && state.saved.hub {
                state.saved.hub = false;
                if let Err(err) = skills.save(&state.saved) {
                    warn!("cannot save the skill library's settings: {}", err.message);
                }
            }
            skills.publish(&state).await;
        });
    }

    /// Whether the library is the hub's.
    pub fn linked(&self) -> bool {
        self.hub_lock().linked
    }

    /// Sends writes to a replication connection that just opened, in place of any earlier
    /// one, until the returned guard drops.
    pub fn attach(&self) -> (Attached<'_>, mpsc::UnboundedReceiver<Forward>) {
        let (forwards, received) = mpsc::unbounded_channel();
        let mut hub = self.hub_lock();
        hub.attached += 1;
        let number = hub.attached;
        hub.connection = Some((number, forwards));
        drop(hub);
        let attached = Attached {
            skills: self,
            number,
        };
        (attached, received)
    }

    /// The uploads of this machine's own skills the hub's `library` lacks, each enabled as
    /// here; none once the folders are the hub's. A skill the hub would refuse is left out.
    pub async fn uploads(&self, library: &[HubSkill]) -> Vec<SkillWriteBody> {
        let state = self.state.lock().await;
        if state.saved.hub {
            return Vec::new();
        }
        let dir = self.library.clone();
        let disabled = state.saved.disabled.clone();
        let held: BTreeSet<String> = library.iter().map(|skill| skill.name.clone()).collect();
        let read = tokio::task::spawn_blocking(move || {
            library_names(&dir)
                .into_iter()
                .filter(|name| !held.contains(name))
                .filter_map(|name| {
                    let files = read_files(&dir.join(&name))
                        .inspect_err(|err| warn!("cannot read skill {name} to upload: {err}"))
                        .ok()?;
                    if let Err(err) = check_put(&name, &files) {
                        warn!("skill {name} is not uploaded to the hub: {}", err.message);
                        return None;
                    }
                    Some(SkillWriteBody::Upload {
                        enabled: !disabled.contains(&name),
                        name,
                        files,
                    })
                })
                .collect()
        });
        read.await.unwrap_or_else(|err| {
            warn!("reading the skills to upload panicked: {err}");
            Vec::new()
        })
    }

    /// Makes the library exactly the hub's `library`: adds and replaces changed skills,
    /// removes those it lacks, takes its disabled skills, and relinks and publishes.
    pub async fn mirror(&self, library: Vec<HubSkill>) {
        let mut state = self.state.lock().await;
        let dir = self.library.clone();
        let wanted: BTreeSet<String> = library.iter().map(|skill| skill.name.clone()).collect();
        let disabled: BTreeSet<String> = library
            .iter()
            .filter(|skill| !skill.enabled)
            .map(|skill| skill.name.clone())
            .collect();
        let written = tokio::task::spawn_blocking(move || {
            for skill in &library {
                let path = dir.join(&skill.name);
                // As read back: ordered by path.
                let mut files = skill.files.clone();
                files.sort_by(|a, b| a.path.cmp(&b.path));
                if !is_valid_skill_name(&skill.name)
                    || read_files(&path).is_ok_and(|held| held == files)
                {
                    continue;
                }
                if let Err(err) = put_dir(&dir, &skill.name, &skill.files) {
                    warn!(
                        "cannot write the hub's skill {}: {}",
                        skill.name, err.message
                    );
                }
            }
            for name in library_names(&dir) {
                if !wanted.contains(&name)
                    && let Err(err) = fs::remove_dir_all(dir.join(&name))
                {
                    warn!("cannot remove skill {name}, which the hub dropped: {err}");
                }
            }
        })
        .await;
        if let Err(err) = written {
            warn!("mirroring the hub's skills panicked: {err}");
        }
        state.saved.disabled = disabled;
        state.saved.hub = true;
        if let Err(err) = self.save(&state.saved) {
            warn!("cannot save the skill library's settings: {}", err.message);
        }
        self.publish(&state).await;
    }

    /// Answers the four skill library commands: here, or, while the library is the hub's,
    /// through the hub.
    pub async fn command(&self, command: CommandBody) -> Result<CommandResult, ErrorInfo> {
        if self.linked() {
            let write = self.write_for_hub(command).await?;
            self.forward(write).await?;
            return Ok(CommandResult::Applied);
        }
        let mut state = self.state.lock().await;
        match command {
            CommandBody::PutSkill { name, files } => {
                check_put(&name, &files)?;
                self.put(&name, &files)?;
            }
            CommandBody::DeleteSkill { name } => {
                if !is_valid_skill_name(&name) || !self.library.join(&name).is_dir() {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("the library has no skill {name}"),
                    ));
                }
                fs::remove_dir_all(self.library.join(&name)).map_err(internal)?;
            }
            CommandBody::ImportSkill { git_url, path } => {
                let (name, files) = clone_skill(&self.data_dir, &git_url, path.as_deref()).await?;
                self.put(&name, &files)?;
            }
            CommandBody::SetSkillEnabled { name, enabled } => {
                if !library(&self.library)
                    .iter()
                    .any(|(skill, _)| *skill == name)
                {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("the library has no skill {name}"),
                    ));
                }
                if enabled {
                    state.saved.disabled.remove(&name);
                } else {
                    state.saved.disabled.insert(name);
                }
                self.save(&state.saved)?;
            }
            _ => return Err(not_a_skill_command()),
        }
        self.publish(&state).await;
        Ok(CommandResult::Applied)
    }

    /// `command` as a write for the hub, checked as this machine would check it; an import is
    /// cloned here.
    async fn write_for_hub(&self, command: CommandBody) -> Result<SkillWriteBody, ErrorInfo> {
        Ok(match command {
            CommandBody::PutSkill { name, files } => {
                check_put(&name, &files)?;
                SkillWriteBody::Put { name, files }
            }
            CommandBody::DeleteSkill { name } => SkillWriteBody::Delete { name },
            CommandBody::ImportSkill { git_url, path } => {
                let (name, files) = clone_skill(&self.data_dir, &git_url, path.as_deref()).await?;
                SkillWriteBody::Put { name, files }
            }
            CommandBody::SetSkillEnabled { name, enabled } => {
                SkillWriteBody::SetEnabled { name, enabled }
            }
            _ => return Err(not_a_skill_command()),
        })
    }

    /// Sends `write` to the hub and waits until it applied it.
    async fn forward(&self, write: SkillWriteBody) -> Result<(), ErrorInfo> {
        let unreachable = || {
            error(
                ErrorCode::Unavailable,
                "this machine cannot reach its hub now, which keeps the skill library; nothing \
                 changed, try again later",
            )
        };
        let connection = self
            .hub_lock()
            .connection
            .as_ref()
            .map(|(_, forwards)| forwards.clone())
            .ok_or_else(unreachable)?;
        let (answer, answered) = oneshot::channel();
        connection
            .send(Forward { write, answer })
            .map_err(|_| unreachable())?;
        match tokio::time::timeout(ANSWER_TIMEOUT, answered).await {
            Ok(Ok(SkillWriteOutcome::Applied)) => Ok(()),
            Ok(Ok(SkillWriteOutcome::Refused { error })) => Err(error),
            Ok(Err(_)) => Err(unreachable()),
            // A hub older than skills on the hub skips the write.
            Err(_) => Err(error(
                ErrorCode::Unavailable,
                "this machine's hub did not answer; it may run a herder too old to keep the \
                 skill library, so update it",
            )),
        }
    }

    fn save(&self, saved: &Saved) -> Result<(), ErrorInfo> {
        let bytes = serde_json::to_vec(saved).map_err(internal)?;
        fs::write(self.data_dir.join("skills.json"), bytes).map_err(internal)
    }

    fn hub_lock(&self) -> std::sync::MutexGuard<'_, HubLink> {
        // Every update is a field write or two, so a poisoned link is consistent.
        self.hub.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Readies the library for a start of `provider`'s CLI, whose config dir is `config_dir`:
    /// the dir to hand it as [`herder_adapters::StartRequest::skills`], if any. For Codex, links
    /// `skills/herder` in its config dir to the enabled skills instead.
    pub fn launch(&self, provider: &Provider, config_dir: Option<&Path>) -> Option<PathBuf> {
        if !self.providers.contains(provider) {
            return None;
        }
        match provider {
            Provider::Claude => Some(self.links.join("claude")),
            Provider::Cursor => Some(self.links.join("cursor")),
            Provider::Opencode => Some(self.links.join("enabled")),
            Provider::Codex => {
                match config_dir {
                    Some(dir) => {
                        if let Err(err) = link_codex(dir, &self.links.join("enabled")) {
                            warn!(
                                "cannot link the skill library into {}: {err:#}",
                                dir.display()
                            );
                        }
                    }
                    None => warn!("Codex has no config dir to link the skill library into"),
                }
                None
            }
            _ => None,
        }
    }

    /// A session runs, or its CLI started, as `provider`'s on `account_id` in `worktree`:
    /// finds its project skills and sends its skills, and sends them again whenever the
    /// library changes.
    pub async fn session_started(
        &self,
        session_id: &SessionId,
        provider: &Provider,
        account_id: &AccountId,
        worktree: &Path,
    ) {
        let worktree = worktree.to_owned();
        let found = {
            let provider = provider.clone();
            tokio::task::spawn_blocking(move || project_skills(&worktree, &provider)).await
        };
        let project = found.unwrap_or_else(|err| {
            warn!(%session_id, "finding the project's skills panicked: {err}");
            Vec::new()
        });
        let listed = Listed {
            provider: provider.clone(),
            account_id: account_id.clone(),
            project,
        };
        let skills = self.session_list(&listed);
        self.sessions_lock().insert(session_id.clone(), listed);
        self.sink.session_skills(session_id, skills);
    }

    /// A session was archived: it has no skills any more.
    pub fn session_archived(&self, session_id: &SessionId) {
        if self.sessions_lock().remove(session_id).is_some() {
            self.sink.session_skills(session_id, Vec::new());
        }
    }

    fn sessions_lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Listed>> {
        // Every update is one insert or remove, so a poisoned map is consistent.
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The skills of a session: the enabled library skills its provider gets, its project
    /// skills and its account's skills.
    fn session_list(&self, listed: &Listed) -> Vec<SessionSkill> {
        let mut skills = Vec::new();
        if self.providers.contains(&listed.provider) {
            let enabled = self.enabled.lock().unwrap_or_else(PoisonError::into_inner);
            skills.extend(enabled.iter().map(|(name, description)| SessionSkill {
                name: name.clone(),
                description: description.clone(),
                source: SkillSource::Library,
                path: None,
            }));
        }
        skills.extend(listed.project.iter().cloned());
        let accounts = self
            .account_skills
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        skills.extend(
            accounts
                .get(&listed.account_id)
                .into_iter()
                .flatten()
                .cloned(),
        );
        skills.sort_by(|a, b| {
            (&a.name, a.source as u8, &a.path).cmp(&(&b.name, b.source as u8, &b.path))
        });
        skills
    }

    fn link_dirs(&self) -> [PathBuf; 3] {
        [
            self.links.join("enabled"),
            self.links.join("claude/.claude/skills"),
            self.links.join("cursor/skills"),
        ]
    }

    /// Replaces skill `name`'s folder with exactly `files`, already checked.
    fn put(&self, name: &str, files: &[SkillFile]) -> Result<(), ErrorInfo> {
        put_dir(&self.library, name, files)
    }

    /// Reads each account's skills afresh, keeps them for the sessions' lists, and returns
    /// those of the accounts that have any.
    async fn scan_accounts(&self) -> Vec<AccountSkills> {
        let accounts = self
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let links = self.links.clone();
        let scanned = tokio::task::spawn_blocking(move || {
            accounts
                .into_iter()
                .map(|(account_id, dir)| (account_id, account_skills(&dir, &links)))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_else(|err| {
            warn!("finding the accounts' skills panicked: {err}");
            Vec::new()
        });
        *self
            .account_skills
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = scanned.iter().cloned().collect();
        let mut listed: Vec<AccountSkills> = scanned
            .into_iter()
            .filter(|(_, skills)| !skills.is_empty())
            .map(|(account_id, skills)| AccountSkills { account_id, skills })
            .collect();
        listed.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        listed
    }

    /// Brings the links in line with the library, then publishes the library and every
    /// session's skills.
    async fn publish(&self, state: &State) {
        let library = library(&self.library);
        let enabled: Vec<(String, String)> = library
            .iter()
            .filter(|(name, _)| !state.saved.disabled.contains(name))
            .cloned()
            .collect();
        for dir in self.link_dirs() {
            if let Err(err) = sync_links(&dir, &self.library, &enabled) {
                warn!("cannot link the skill library in {}: {err}", dir.display());
            }
        }
        *self.enabled.lock().unwrap_or_else(PoisonError::into_inner) = enabled;
        let accounts = self.scan_accounts().await;
        let status = SkillsStatus {
            hub: self.linked(),
            skills: library
                .into_iter()
                .map(|(name, description)| {
                    let enabled = !state.saved.disabled.contains(&name);
                    LibrarySkill {
                        providers: if enabled {
                            self.providers.clone()
                        } else {
                            Vec::new()
                        },
                        name,
                        description,
                        enabled,
                    }
                })
                .collect(),
            reload: RELOAD
                .iter()
                .filter(|(provider, _)| self.providers.contains(provider))
                .map(|(provider, reload)| ProviderReload {
                    provider: provider.clone(),
                    reload: *reload,
                })
                .collect(),
            accounts,
        };
        self.sink.skills_status(status);
        let sessions: Vec<_> = self
            .sessions_lock()
            .iter()
            .map(|(session_id, listed)| (session_id.clone(), self.session_list(listed)))
            .collect();
        for (session_id, skills) in sessions {
            self.sink.session_skills(&session_id, skills);
        }
    }
}

/// Clones the repository `url` into `scratch_dir` and reads the skill folder `path` of it, its
/// top when absent: the skill's name, after the folder, and its files, checked as `put_skill`'s
/// are. Leaves no clone behind.
pub(crate) async fn clone_skill(
    scratch_dir: &Path,
    url: &str,
    path: Option<&str>,
) -> Result<(String, Vec<SkillFile>), ErrorInfo> {
    let path = path
        .map(|path| path.trim_matches('/'))
        .filter(|path| !path.is_empty());
    if let Some(path) = path
        && !is_valid_path(path)
    {
        return Err(error(
            ErrorCode::BadRequest,
            format!("{path} is not a folder within the repository"),
        ));
    }
    let name = match path {
        Some(path) => path.rsplit('/').next().unwrap_or(path),
        None => repo_name(url),
    }
    .to_owned();
    if !is_valid_skill_name(&name) {
        return Err(error(
            ErrorCode::BadRequest,
            format!("{name} is not a valid skill name"),
        ));
    }
    // Its own clone, as imports forwarded to a hub run side by side.
    let clone = scratch_dir.join(format!("skills.import-{}", ulid::Ulid::generate()));
    remove_dir(&clone).map_err(internal)?;
    let cloned = network(git(
        scratch_dir,
        [
            OsStr::new("clone"),
            OsStr::new("--quiet"),
            OsStr::new("--depth"),
            OsStr::new("1"),
            OsStr::new("--"),
            OsStr::new(url),
            clone.as_os_str(),
        ],
    ))
    .await;
    let read = cloned
        .map_err(|err| {
            error(
                ErrorCode::BadRequest,
                format!("cannot clone {}: {}", redact(url), redact_in(&err, url)),
            )
        })
        .and_then(|()| {
            let source = match path {
                Some(path) => clone.join(path),
                None => clone.clone(),
            };
            if !source.join("SKILL.md").is_file() {
                return Err(error(
                    ErrorCode::BadRequest,
                    format!("{} has no SKILL.md", path.unwrap_or("the repository's top")),
                ));
            }
            let files = read_files(&source).map_err(internal)?;
            check_put(&name, &files)?;
            Ok(files)
        });
    if let Err(err) = remove_dir(&clone) {
        warn!("cannot remove {}: {err}", clone.display());
    }
    Ok((name, read?))
}

/// Runs a git command that may reach a remote, giving up after [`NETWORK_TIMEOUT`].
async fn network(
    run: impl Future<Output = Result<String, crate::worktree::Error>>,
) -> Result<(), String> {
    match tokio::time::timeout(NETWORK_TIMEOUT, run).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err(format!(
            "git did not finish within {} s",
            NETWORK_TIMEOUT.as_secs()
        )),
    }
}

/// Refuses a `put_skill` the protocol refuses, before anything is touched.
pub(crate) fn check_put(name: &str, files: &[SkillFile]) -> Result<(), ErrorInfo> {
    if !is_valid_skill_name(name) {
        return Err(error(
            ErrorCode::BadRequest,
            format!("{name} is not a valid skill name"),
        ));
    }
    if let Some(file) = files.iter().find(|file| !is_valid_path(&file.path)) {
        return Err(error(
            ErrorCode::BadRequest,
            format!("{} is not a valid path in a skill", file.path),
        ));
    }
    if !files.iter().any(|file| file.path == "SKILL.md") {
        return Err(error(ErrorCode::BadRequest, "a skill needs a SKILL.md"));
    }
    let bytes: usize = files.iter().map(|file| file.data.0.len()).sum();
    if bytes > MAX_SKILL_BYTES {
        return Err(error(
            ErrorCode::BadRequest,
            format!("a skill's files may have {MAX_SKILL_BYTES} bytes together"),
        ));
    }
    Ok(())
}

/// Whether `path` is `/`-separated with no empty, `.`, `..` or `.git` component.
fn is_valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part != ".git")
}

/// Replaces the folder `<library>/<name>` with exactly `files`, already checked: writes them
/// beside it, then swaps the two, so a failed write leaves the old folder.
fn put_dir(library: &Path, name: &str, files: &[SkillFile]) -> Result<(), ErrorInfo> {
    fs::create_dir_all(library).map_err(internal)?;
    // A leading dot is no valid skill name, so the library never lists these.
    let fresh = library.join(format!(".{name}.new"));
    let old = library.join(format!(".{name}.old"));
    if let Err(err) = write_files(&fresh, files) {
        let _ = remove_dir(&fresh);
        return Err(err);
    }
    let dir = library.join(name);
    remove_dir(&old).map_err(internal)?;
    if dir.exists() {
        fs::rename(&dir, &old).map_err(internal)?;
    }
    fs::rename(&fresh, &dir).map_err(internal)?;
    remove_dir(&old).map_err(internal)
}

/// The names of every skill folder in the library at `dir`, with or without a `SKILL.md`.
fn library_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_valid_skill_name(name))
        .collect();
    names.sort();
    names
}

/// Makes the new folder `dir` hold exactly `files`.
fn write_files(dir: &Path, files: &[SkillFile]) -> Result<(), ErrorInfo> {
    remove_dir(dir).map_err(internal)?;
    fs::create_dir_all(dir).map_err(internal)?;
    for file in files {
        let path = dir.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        fs::write(&path, &file.data.0).map_err(internal)?;
        let mode = if file.executable { 0o755 } else { 0o644 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).map_err(internal)?;
    }
    Ok(())
}

/// The files of the folder `dir`, with whether each is executable, ordered by path; leaves
/// out `.git` and links, which could point anywhere.
fn read_files(dir: &Path) -> std::io::Result<Vec<SkillFile>> {
    fn walk(dir: &Path, prefix: &str, files: &mut Vec<SkillFile>) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" || kind.is_symlink() {
                continue;
            }
            let path = format!("{prefix}{name}");
            if kind.is_dir() {
                walk(&entry.path(), &format!("{path}/"), files)?;
            } else {
                let executable = entry.metadata()?.permissions().mode() & 0o111 != 0;
                files.push(SkillFile {
                    path,
                    data: Bytes(fs::read(entry.path())?),
                    executable,
                });
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Removes `dir` and everything in it, if it is there.
fn remove_dir(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The skills of the library at `dir`, as names and descriptions, ordered by name: every
/// folder with a valid skill name and a `SKILL.md`.
fn library(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut skills: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !is_valid_skill_name(&name) || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let text = fs::read_to_string(entry.path().join("SKILL.md")).ok()?;
            Some((name, description(&text)))
        })
        .collect();
    skills.sort();
    skills
}

/// The `description` in the front matter of a `SKILL.md`; empty when it has none.
pub(crate) fn description(skill_md: &str) -> String {
    front_matter(skill_md, "description")
}

/// The value of `key` in the front matter of a `SKILL.md`; empty when it has none. Takes a
/// plain, quoted, folded (`>`) or literal (`|`) value, the last two joined into one line.
fn front_matter(skill_md: &str, key: &str) -> String {
    let mut lines = skill_md.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return String::new();
    }
    let front: Vec<&str> = lines.take_while(|line| line.trim_end() != "---").collect();
    let Some(at) = front.iter().position(|line| {
        line.strip_prefix(key)
            .is_some_and(|rest| rest.starts_with(':'))
    }) else {
        return String::new();
    };
    let value = front[at][key.len() + 1..].trim();
    let block = value.is_empty() || value.starts_with(['>', '|']);
    if !block {
        return unquote(value).to_owned();
    }
    front[at + 1..]
        .iter()
        .take_while(|line| line.starts_with([' ', '\t']) || line.trim().is_empty())
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|value| value.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Makes `dir` hold a link to `<library>/<name>` for each of `enabled`, and nothing else.
fn sync_links(dir: &Path, library: &Path, enabled: &[(String, String)]) -> std::io::Result<()> {
    let wanted: BTreeSet<&str> = enabled.iter().map(|(name, _)| name.as_str()).collect();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let keep = entry
            .file_name()
            .to_str()
            .is_some_and(|name| wanted.contains(name))
            && entry.file_type()?.is_symlink();
        if !keep {
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
    }
    for name in wanted {
        let link = dir.join(name);
        if fs::symlink_metadata(&link).is_err() {
            symlink(library.join(name), link)?;
        }
    }
    Ok(())
}

/// Links `<config_dir>/skills/herder` to `enabled`, replacing a link that points elsewhere;
/// anything else in its place is the user's and is left alone.
fn link_codex(config_dir: &Path, enabled: &Path) -> std::io::Result<()> {
    let skills = config_dir.join("skills");
    fs::create_dir_all(&skills)?;
    let link = skills.join("herder");
    match fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if fs::read_link(&link)? == enabled {
                return Ok(());
            }
            fs::remove_file(&link)?;
        }
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} is not herder's", link.display()),
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    symlink(enabled, link)
}

/// Dirs never searched for project skills: they hold no checked-in project files.
const SKIPPED_DIRS: [&str; 3] = [".git", "node_modules", "target"];

/// How deep below the worktree project skills are looked for.
const MAX_DEPTH: usize = 8;

/// The project skills in `worktree` that `provider`'s CLI loads, ordered by path.
fn project_skills(worktree: &Path, provider: &Provider) -> Vec<SessionSkill> {
    let kinds: &[&str] = match provider {
        Provider::Claude => &[".claude"],
        Provider::Codex => &[".agents"],
        _ => &[".claude", ".agents"],
    };
    let mut skills = Vec::new();
    find_project_skills(worktree, Path::new(""), kinds, 0, &mut skills);
    skills.sort_by(|a, b| a.path.cmp(&b.path));
    skills
}

fn find_project_skills(
    worktree: &Path,
    relative: &Path,
    kinds: &[&str],
    depth: usize,
    skills: &mut Vec<SessionSkill>,
) {
    let dir = worktree.join(relative);
    for kind in kinds {
        let found = relative.join(kind).join("skills");
        let Ok(entries) = fs::read_dir(worktree.join(&found)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(text) = fs::read_to_string(entry.path().join("SKILL.md")) else {
                continue;
            };
            skills.push(SessionSkill {
                description: description(&text),
                source: SkillSource::Project,
                path: Some(found.join(&name).to_string_lossy().into_owned()),
                name,
            });
        }
    }
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir && !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_str()) {
            find_project_skills(worktree, &relative.join(&name), kinds, depth + 1, skills);
        }
    }
}

/// How deep below an account's `skills` dir its skills are looked for: deep enough for the
/// skills Claude syncs from claude.ai, `skills/synced/<bucket>/<name>`.
const MAX_ACCOUNT_DEPTH: usize = 4;

/// The skills in the `skills` dir of the account config dir `config_dir`, ordered by name,
/// then by path: every folder with a `SKILL.md`, named by its front matter's `name`, else by
/// the folder, but none in a hidden folder or within `links`, herder's own layout of the
/// library, which Codex's config dir links to.
fn account_skills(config_dir: &Path, links: &Path) -> Vec<SessionSkill> {
    let links = links.canonicalize().unwrap_or_else(|_| links.to_owned());
    let mut skills = Vec::new();
    find_account_skills(config_dir, Path::new("skills"), &links, 0, &mut skills);
    skills.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    skills
}

fn find_account_skills(
    config_dir: &Path,
    relative: &Path,
    links: &Path,
    depth: usize,
    skills: &mut Vec<SessionSkill>,
) {
    let Ok(entries) = fs::read_dir(config_dir.join(relative)) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        if name.starts_with('.')
            || !path.is_dir()
            || path
                .canonicalize()
                .is_ok_and(|real| real.starts_with(links))
        {
            continue;
        }
        let found = relative.join(&name);
        match fs::read_to_string(path.join("SKILL.md")) {
            Ok(text) => {
                let named = front_matter(&text, "name");
                skills.push(SessionSkill {
                    name: if named.is_empty() { name } else { named },
                    description: description(&text),
                    source: SkillSource::Account,
                    path: Some(found.to_string_lossy().into_owned()),
                });
            }
            Err(_) if depth < MAX_ACCOUNT_DEPTH => {
                find_account_skills(config_dir, &found, links, depth + 1, skills);
            }
            Err(_) => {}
        }
    }
}

/// The repository's name in `url`, without `.git`: a skill imported from its top is named so.
fn repo_name(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    let last = url.rsplit(['/', ':']).next().unwrap_or(url);
    last.strip_suffix(".git").unwrap_or(last)
}

/// `url` without any credentials it holds, as `https://user:token@host/...` does.
pub(crate) fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    match rest[..end].rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{host}{}", &rest[end..]),
        None => url.to_owned(),
    }
}

/// `message` with `url` in it redacted.
pub(crate) fn redact_in(message: &str, url: &str) -> String {
    message.replace(url, &redact(url))
}

fn error(code: ErrorCode, message: impl Into<String>) -> ErrorInfo {
    ErrorInfo {
        code,
        message: message.into(),
    }
}

fn not_a_skill_command() -> ErrorInfo {
    error(ErrorCode::Unsupported, "not a skill library command")
}

fn internal(err: impl std::fmt::Display) -> ErrorInfo {
    error(ErrorCode::Internal, err.to_string())
}
