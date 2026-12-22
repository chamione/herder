//! Bots talk to the sender's personal agent (`docs/specs/personal-agent.md`, Chat surfaces;
//! Decided in P39.8).
//!
//! A host whose Slack or Telegram bot gets a message from a person on its hub sends it to the
//! hub as an [`AgentPrompt`], for that person. The hub forwards it, under a request id of its
//! own and with the agent's session, to the host the person's agent runs on now, which sends
//! it to the agent as a prompt from the person, with their role there. That host's
//! [`AgentPromptResult`] goes back the same way; the hub answers itself when no agent takes
//! the prompt, such as while hub work is off or the agent waits for a machine.
//!
//! A person who presses Stop in a bot's thread sends an [`AgentStop`] the same way, which
//! interrupts their agent's running turn; it is answered with an [`AgentPromptResult`] too.
//!
//! The agent's answer to a prompt, and what it says on its own about work started from a
//! thread, come back as an [`AgentPost`], which the hub sends to the host whose bot holds the
//! thread. The hub works them out from the agent's journal as it replicates; nothing here is
//! an event or a client command.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Image, PersonId, PromptFile, PromptId, QuestionId, SessionId, ThreadLink};

/// A person's message to a bot, for their personal agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentPrompt {
    /// Chosen by the sender to match the result: the bot's host's own when it sends it, the
    /// hub's when the hub forwards it.
    pub request_id: u64,
    /// Who wrote it, as the hub knows them: the agent it goes to is theirs.
    pub person: PersonId,
    /// The agent's session; absent from the bot's host, which does not know where the agent
    /// runs, and set by the hub when it forwards the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The id the agent's host queues it under, which the `user_message` item that starts its
    /// turn carries as its id: how the hub finds that turn in the agent's journal. Absent from
    /// the bot's host, and chosen by the hub when it forwards the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<PromptId>,
    /// The thread it was written in, where the agent's answer goes.
    pub thread: ThreadLink,
    /// The question the agent asked its person in that thread, which this answers; set by the
    /// hub when it forwards a prompt written there while the question is open. The agent's host
    /// sends it as a prompt instead once the question is no longer open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<QuestionId>,
    /// The prompt, with what the thread said before it when it carries that.
    pub text: String,
    /// Images it carries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    /// Other files it carries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PromptFile>,
}

/// How an [`AgentPrompt`] or an [`AgentStop`] went: the agent's host's answer, or the hub's own
/// when no agent took it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentPromptResult {
    /// The prompt's or stop's `request_id`.
    pub request_id: u64,
    /// What happened.
    pub outcome: AgentPromptOutcome,
}

/// What became of an [`AgentPrompt`] or an [`AgentStop`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AgentPromptOutcome {
    /// The agent took it; for a stop, its running turn was stopped.
    Delivered {
        /// Whether it waits behind a running turn or a queued prompt.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queued: bool,
        /// Whether it answered the prompt's `question_id`, rather than becoming a prompt: it
        /// starts no turn, and the running turn goes on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        answered: bool,
    },
    /// No agent took it; for a stop, nothing was stopped.
    Refused {
        /// Why, for the person, with what fixes it: such as hub work being off, or the agent
        /// waiting for a machine.
        message: String,
    },
}

/// A person pressed Stop in a bot's thread: their personal agent's running turn stops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentStop {
    /// Chosen by the sender to match the result, as an [`AgentPrompt`]'s is, from the same ids.
    pub request_id: u64,
    /// Who pressed it, as the hub knows them: the agent it stops is theirs.
    pub person: PersonId,
    /// The agent's session; absent from the bot's host, and set by the hub when it forwards
    /// the stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// What a person's agent says in a bot's thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentPost {
    /// Whose agent says it.
    pub person: PersonId,
    /// Where it goes.
    pub thread: ThreadLink,
    /// What it says, as Markdown.
    pub text: String,
    /// Whether it ends the turn a prompt from this thread started; false for what the agent
    /// says on its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply: bool,
}
