//! The personal agent's state on a hub (`docs/specs/personal-agent.md`): per person, its
//! name, its ledger and personal memory; per hub, the default name and the agent prompt.
//!
//! Everything lives in the hub's store, so the agent can move between machines. A person
//! reads and changes only their own name, ledger and memory, with the personal agent commands
//! (`get_personal_agent` and the rest); the hub answers each for the person who sent it and
//! never names another. Owners alone change the hub's default name and agent prompt, and turn
//! its Personal agent integration on or off, which everyone reads with their own agent.
//!
//! A session acting for its person, the personal agent itself, changes them through its host:
//! the host carries the command to its hub with [`crate::HostMessage::PersonalAgentCommand`],
//! for that person, and the hub answers with [`crate::HubMessage::PersonalAgentCommandResult`],
//! as [`crate::ScheduleCommand`] does for jobs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    CommandBody, CommandResult, ErrorInfo, FactId, HostId, LedgerEntryId, PersonId, SessionId,
    Timestamp,
};

/// The name every personal agent on a hub has until its owners change the default, or its
/// person names it.
pub const DEFAULT_AGENT_NAME: &str = "Collie";

/// Most characters of an agent's name, on one line.
pub const MAX_AGENT_NAME_CHARS: usize = 40;

/// Most bytes of a hub's agent prompt.
pub const MAX_AGENT_PROMPT_BYTES: usize = 16 * 1024;

/// Most facts a person's memory holds.
pub const MAX_PERSONAL_FACTS: usize = 100;

/// Most characters of one fact, on one line.
pub const MAX_PERSONAL_FACT_CHARS: usize = 300;

/// Most entries a person's ledger holds; the agent deletes old ones to make room.
pub const MAX_LEDGER_ENTRIES: usize = 500;

/// Most bytes of one ledger entry's text: its goal, decisions, PRs and open questions
/// together.
pub const MAX_LEDGER_ENTRY_BYTES: usize = 16 * 1024;

/// A person's personal agent, answering `get_personal_agent`, `set_personal_agent_name`,
/// `set_personal_agent_defaults` and `set_personal_agent_enabled`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalAgent {
    /// Whether the hub's Personal agent integration is on, which owners turn on and everyone
    /// reads; off until an owner turns it on. While off, no personal agent runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// The agent's name: the one its person gave it, or else the hub's default.
    pub name: String,
    /// Whether its person named it; false while it has the hub's default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named: bool,
    /// The hub's default name, which owners set; [`DEFAULT_AGENT_NAME`] until they do.
    pub default_name: String,
    /// The hub's agent prompt, which every personal agent on it gets; empty until an owner
    /// writes one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// Where the agent runs now: the machine and its session, which the apps pin at the top
    /// of the session list. Absent while none runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<LedgerSession>,
    /// Why none runs now, for the person, such as "no machine marked 24/7 is online"; absent
    /// while one runs or is starting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

/// The hub asks a host to start a person's personal agent, with
/// [`crate::HubMessage::StartPersonalAgent`]: a chat session created as the person, marked as
/// their agent (`personal_agent` in its `session_created`), sent `prompt`. The host answers
/// with [`crate::HostMessage::PlacedSessionStarted`] under the same `placement_id`; for one it
/// already started, with the same session rather than a second one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalAgentStart {
    /// The request, as the hub's placements number them.
    pub placement_id: crate::PlacementId,
    /// Whose agent it is: the host creates it as this person, who must be an owner or a
    /// member of it.
    pub person_id: PersonId,
    /// Its first prompt: what it carries on from, its ledger, memory and recent conversation.
    pub prompt: String,
}

/// Where a piece of work in the ledger stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LedgerStatus {
    /// Being worked on.
    Active,
    /// Waiting: on its person's decision, a machine, or other work.
    Blocked,
    /// Finished: merged, deployed, or answered.
    Done,
    /// Given up, or no longer wanted.
    Dropped,
}

/// The session a ledger entry's work runs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LedgerSession {
    /// The session.
    pub session_id: SessionId,
    /// The machine it runs on.
    pub host_id: HostId,
}

/// What the agent writes in a ledger entry: every field of it but its id and times.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LedgerEntrySpec {
    /// What the work is for, on one line.
    pub goal: String,
    /// The session doing it; absent before one starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<LedgerSession>,
    /// Where it stands.
    pub status: LedgerStatus,
    /// Decisions made along the way, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// The pull requests it opened, by URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<String>,
    /// Questions still open, for the agent or its person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<String>,
}

/// One piece of work in a person's ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LedgerEntry {
    /// The entry.
    pub entry_id: LedgerEntryId,
    /// What it holds.
    #[serde(flatten)]
    pub spec: LedgerEntrySpec,
    /// When it was written first.
    #[schemars(with = "crate::TimestampSchema")]
    pub created_at: Timestamp,
    /// When it was last changed.
    #[schemars(with = "crate::TimestampSchema")]
    pub updated_at: Timestamp,
}

/// One fact a person's agent remembers about them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalFact {
    /// The fact, within its person's memory.
    pub id: FactId,
    /// The fact: one line, at most [`MAX_PERSONAL_FACT_CHARS`].
    pub text: String,
    /// When it was learned, or last changed.
    #[schemars(with = "crate::TimestampSchema")]
    pub learned_at: Timestamp,
}

/// A personal agent command a host carries to its hub for one of its people, sent with
/// [`crate::HostMessage::PersonalAgentCommand`]: the person's agent reading or changing their
/// own state. The hub takes it only from a host its owner owns, as its latest
/// [`crate::HostFacts`] say, and answers it as it would the person's own client, with
/// [`crate::HubMessage::PersonalAgentCommandResult`]; a hub older than this message skips it,
/// so the host hears nothing back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalAgentCommand {
    /// Chosen by the host to match the answer.
    pub request_id: u64,
    /// The person whose agent asks, as the hub knows them.
    pub person: PersonId,
    /// The command.
    pub command: PersonalAgentCommandBody,
}

/// The personal agent commands a host carries, each the client command of the same name.
/// The hub's default name and agent prompt, and whether the integration is on, are not among
/// them: owners set those themselves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PersonalAgentCommandBody {
    /// `get_personal_agent`.
    GetPersonalAgent,
    /// `set_personal_agent_name`.
    SetPersonalAgentName {
        /// The name; absent returns to the hub's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// `list_ledger`.
    ListLedger,
    /// `put_ledger_entry`.
    PutLedgerEntry {
        /// The entry to replace; a new entry when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_id: Option<LedgerEntryId>,
        /// Every field of it.
        entry: LedgerEntrySpec,
    },
    /// `delete_ledger_entry`.
    DeleteLedgerEntry {
        /// The entry.
        entry_id: LedgerEntryId,
    },
    /// `get_personal_memory`.
    GetPersonalMemory,
    /// `set_personal_fact`.
    SetPersonalFact {
        /// The fact to change; a new fact when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fact_id: Option<FactId>,
        /// The fact.
        text: String,
    },
    /// `delete_personal_fact`.
    DeletePersonalFact {
        /// The fact.
        fact_id: FactId,
    },
}

impl From<PersonalAgentCommandBody> for CommandBody {
    fn from(command: PersonalAgentCommandBody) -> Self {
        match command {
            PersonalAgentCommandBody::GetPersonalAgent => CommandBody::GetPersonalAgent,
            PersonalAgentCommandBody::SetPersonalAgentName { name } => {
                CommandBody::SetPersonalAgentName { name }
            }
            PersonalAgentCommandBody::ListLedger => CommandBody::ListLedger,
            PersonalAgentCommandBody::PutLedgerEntry { entry_id, entry } => {
                CommandBody::PutLedgerEntry { entry_id, entry }
            }
            PersonalAgentCommandBody::DeleteLedgerEntry { entry_id } => {
                CommandBody::DeleteLedgerEntry { entry_id }
            }
            PersonalAgentCommandBody::GetPersonalMemory => CommandBody::GetPersonalMemory,
            PersonalAgentCommandBody::SetPersonalFact { fact_id, text } => {
                CommandBody::SetPersonalFact { fact_id, text }
            }
            PersonalAgentCommandBody::DeletePersonalFact { fact_id } => {
                CommandBody::DeletePersonalFact { fact_id }
            }
        }
    }
}

/// The hub's answer to a [`PersonalAgentCommand`], sent with
/// [`crate::HubMessage::PersonalAgentCommandResult`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalAgentCommandResult {
    /// The command's `request_id`.
    pub request_id: u64,
    /// How it went.
    pub outcome: PersonalAgentOutcome,
}

/// How a [`PersonalAgentCommand`] went: the result the person's own client would get, or why
/// it was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PersonalAgentOutcome {
    /// The person's agent, as the `personal_agent` result.
    PersonalAgent {
        /// The agent.
        agent: PersonalAgent,
    },
    /// The person's ledger, as the `ledger` result.
    Ledger {
        /// Every entry, most recently changed first.
        entries: Vec<LedgerEntry>,
    },
    /// The entry written, as the `ledger_entry` result.
    LedgerEntry {
        /// The entry.
        entry: LedgerEntry,
    },
    /// The person's memory, as the `personal_memory` result.
    PersonalMemory {
        /// Every fact, oldest first.
        facts: Vec<PersonalFact>,
    },
    /// `delete_ledger_entry` applied, as the `applied` result.
    Applied,
    /// The hub refused it and changed nothing: `forbidden` for a host its owner does not own
    /// or a person not on the hub, and as the client command is refused otherwise.
    Rejected {
        /// Why.
        error: ErrorInfo,
    },
}

impl PersonalAgentOutcome {
    /// The outcome of a personal agent command that answered `result`; `None` for a result
    /// no such command answers with.
    pub fn from_result(result: CommandResult) -> Option<Self> {
        Some(match result {
            CommandResult::PersonalAgent { agent } => Self::PersonalAgent { agent },
            CommandResult::Ledger { entries } => Self::Ledger { entries },
            CommandResult::LedgerEntry { entry } => Self::LedgerEntry { entry },
            CommandResult::PersonalMemory { facts } => Self::PersonalMemory { facts },
            CommandResult::Applied => Self::Applied,
            _ => return None,
        })
    }

    /// The outcome as the client command's result or error.
    pub fn into_result(self) -> Result<CommandResult, ErrorInfo> {
        match self {
            Self::PersonalAgent { agent } => Ok(CommandResult::PersonalAgent { agent }),
            Self::Ledger { entries } => Ok(CommandResult::Ledger { entries }),
            Self::LedgerEntry { entry } => Ok(CommandResult::LedgerEntry { entry }),
            Self::PersonalMemory { facts } => Ok(CommandResult::PersonalMemory { facts }),
            Self::Applied => Ok(CommandResult::Applied),
            Self::Rejected { error } => Err(error),
        }
    }
}
