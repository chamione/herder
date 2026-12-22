//! Skills: folders of instructions, each with a `SKILL.md` (the Agent Skills format), that the
//! provider CLIs load.
//!
//! The skill library is one folder per skill in each daemon's data dir, outside any worktree;
//! the daemon links the enabled skills where each provider CLI looks for skills. Sessions also
//! see the project skills checked in to their worktree and the skills in their account's own
//! config dir.
//!
//! A machine linked to a hub has the hub's library (`docs/specs/hub-skills.md`): the hub keeps
//! every skill, and whether it is enabled, in its own store, and sends the whole library to
//! each host with [`crate::HubMessage::Skills`] after the hello and whenever it changes. A host
//! writes that copy into its data dir, and keeps serving it while the hub is unreachable. A
//! write sent to a host (`put_skill`, `delete_skill`, `import_skill`, `set_skill_enabled`) goes
//! on to the hub as a [`crate::HostMessage::SkillWrite`], and is answered once the hub's
//! [`crate::HubMessage::SkillWriteResult`] says it applied; while the hub is unreachable it
//! fails with `unavailable`. When a host first links, it uploads the skills of its own the hub
//! lacks. A machine with no hub keeps a library of its own, whose disabled skills only it
//! knows.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, ErrorInfo, Provider, Timestamp};

/// Most characters a skill name may have.
pub const MAX_SKILL_NAME_CHARS: usize = 64;

/// Most bytes the files of one `put_skill` may have together.
pub const MAX_SKILL_BYTES: usize = 5 * 1024 * 1024;

/// Whether `name` may name a skill, as the Agent Skills format allows: 1 to
/// [`MAX_SKILL_NAME_CHARS`] lowercase ASCII letters, digits and hyphens, neither starting nor
/// ending with a hyphen nor holding two in a row. It is also the skill's folder name.
pub fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SKILL_NAME_CHARS
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// One file of a skill's folder, for `put_skill` and the hub's library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillFile {
    /// Path within the skill's folder, `/`-separated, without `.` or `..` components, e.g.
    /// `SKILL.md` or `scripts/run.sh`.
    pub path: String,
    /// The file's bytes.
    pub data: Bytes,
    /// Whether the file is executable, as a script the skill runs is; `false` when absent.
    #[serde(default)]
    pub executable: bool,
}

/// The skill library as one daemon has it, and how its skills reach the provider CLIs there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillsStatus {
    /// Whether the library is the hub's, shared by every machine linked to it, as on a hub and
    /// on a host linked to one; absent while it is this machine's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hub: bool,
    /// The library's skills, ordered by name.
    pub skills: Vec<LibrarySkill>,
    /// When each provider CLI on this machine picks up a change to the skills.
    pub reload: Vec<ProviderReload>,
    /// The skills each account's CLI loads from the account's own config dir, such as
    /// `~/.claude/skills`, for the accounts that have any, ordered by account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountSkills>,
}

/// The skills an account's CLI loads from the account's own config dir.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountSkills {
    /// The account.
    pub account_id: AccountId,
    /// Its skills, each with `source` `account`, ordered by name, then by path.
    pub skills: Vec<SessionSkill>,
}

/// A skill of the library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LibrarySkill {
    /// The skill's name, its folder in the library.
    pub name: String,
    /// What the skill is for, from its `SKILL.md`.
    pub description: String,
    /// Whether the skill is enabled, as `set_skill_enabled` set it: on every machine when the
    /// library is the hub's, else on this one; a new skill is.
    pub enabled: bool,
    /// The providers whose CLIs on this machine load the skill; empty while it is disabled.
    pub providers: Vec<Provider>,
}

/// When one provider's CLI picks up a change to the skills.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderReload {
    /// The provider.
    pub provider: Provider,
    /// When its running sessions see a change.
    pub reload: SkillReload,
}

/// When a provider CLI picks up a change to the skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillReload {
    /// At once, within a running turn.
    Live,
    /// At the session's next turn.
    NextTurn,
    /// Only in sessions started after the change.
    NextSession,
}

/// A skill a session's agent may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSkill {
    /// The skill's name.
    pub name: String,
    /// What the skill is for, from its `SKILL.md`.
    pub description: String,
    /// Where the skill comes from.
    pub source: SkillSource,
    /// A project skill's folder, relative to the worktree, e.g. `.claude/skills/deploy` or
    /// `web/.agents/skills/deploy`; an account skill's, relative to the account's config dir,
    /// e.g. `skills/pdf`; absent for a library skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Where a session's skill comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// The skill library, enabled on the session's machine.
    Library,
    /// The project: checked in to the session's worktree, where its provider looks for skills.
    Project,
    /// The account: in the `skills` dir of the account's own config dir, where its CLI looks
    /// for the user's skills.
    Account,
}

/// A skill of the hub's library, as [`crate::HubMessage::Skills`] carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubSkill {
    /// The skill's name, its folder in each host's library.
    pub name: String,
    /// Whether the skill is enabled on every machine.
    pub enabled: bool,
    /// Every file of the skill's folder.
    pub files: Vec<SkillFile>,
    /// When the skill last changed on the hub.
    #[schemars(with = "crate::TimestampSchema")]
    pub updated_at: Timestamp,
}

/// A host's change to the hub's library, sent with [`crate::HostMessage::SkillWrite`] for a
/// skill command one of its clients sent, or for its own skills when it first links. The hub
/// takes it only from a paired host, applies it as it would the same command from its own
/// owner, and answers every one with [`crate::HubMessage::SkillWriteResult`]; a hub older than
/// this message skips it, so the host hears nothing back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillWrite {
    /// Chosen by the host to match the answer.
    pub request_id: u64,
    /// The change.
    pub write: SkillWriteBody,
}

/// The changes a host makes to the hub's library: each the client command of the same name,
/// and the upload of a skill of the host's own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SkillWriteBody {
    /// `put_skill`, or an `import_skill` the host already cloned.
    Put {
        /// The skill.
        name: String,
        /// Every file of the skill's folder.
        files: Vec<SkillFile>,
    },
    /// `delete_skill`.
    Delete {
        /// The skill.
        name: String,
    },
    /// `set_skill_enabled`.
    SetEnabled {
        /// The skill.
        name: String,
        /// Whether it is to be enabled.
        enabled: bool,
    },
    /// A skill the host had before it linked, added unless the hub has one of that name: the
    /// hub's copy wins. Applied either way.
    Upload {
        /// The skill.
        name: String,
        /// Every file of the skill's folder.
        files: Vec<SkillFile>,
        /// Whether the host had it enabled.
        enabled: bool,
    },
}

/// The hub's answer to a [`SkillWrite`], sent with [`crate::HubMessage::SkillWriteResult`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillWriteResult {
    /// The write's `request_id`.
    pub request_id: u64,
    /// How it went.
    pub outcome: SkillWriteOutcome,
}

/// How a [`SkillWrite`] went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SkillWriteOutcome {
    /// The hub applied it; its new library follows with [`crate::HubMessage::Skills`].
    Applied,
    /// The hub refused it and changed nothing, as it would refuse the command from its own
    /// client, such as `not_found` for a skill it does not have.
    Refused {
        /// Why.
        error: ErrorInfo,
    },
}
