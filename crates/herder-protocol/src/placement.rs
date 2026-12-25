//! Sessions the hub places: a person, or their agent, creates a session "on the best
//! machine", and the hub picks the host (`docs/specs/personal-agent.md`, It runs on the best
//! machine).
//!
//! A client asks its hub with `place_session` and a [`PlacementSpec`]; an agent asks through
//! its host, with the `place_session` schedule command ([`crate::ScheduleCommandBody`]). The
//! hub places it by the rules it places a scheduled run or a child with `needs` by, among other
//! machines: on a connected machine where the person is an owner or a member, one marked 24/7
//! while any of those is, that meets the `needs`, has the project cloned and has a usable
//! account of the provider; among those, the one with the most account headroom, then the
//! fewest running sessions.
//!
//! The hub sends the chosen host [`crate::HubMessage::StartPlacedSession`]. The host creates
//! the session as the person, sends its first prompt, and answers
//! [`crate::HostMessage::PlacedSessionStarted`]. When no machine fits, or the one picked
//! refuses, the request waits, [`PlacementState::Waiting`] with why, until one does or the
//! person cancels it. Clients follow every request in the hub's [`Placement`] list,
//! `placements`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    HostId, Image, Need, PermissionMode, PersonId, PlacementId, ProjectId, PromptFile, Provider,
    SessionId, Timestamp,
};

/// What a person asks for when they create a session on the best machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacementSpec {
    /// The project the session works on, on a new worktree and branch of the chosen
    /// machine's clone; the machine must have one.
    pub project_id: ProjectId,
    /// The provider the session runs on; the machine must have an account of it with room.
    pub provider: Provider,
    /// Model, in the provider's own naming; absent for the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Starting permission mode; the project's default on the chosen machine when absent.
    /// Either way no more than that machine's highest permission mode for hub work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// What the machine must be or have besides; empty when any will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// The session's first prompt, sent once it is created; absent for none, or for one of
    /// `images` and `files` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Images sent with the first prompt, as [`crate::CommandBody::SendPrompt`] has them; the
    /// hub refuses at once what `send_prompt` would refuse for its type or size. The
    /// session goes only to a host that takes them ([`crate::HostFacts::placed_attachments`],
    /// [`crate::HostFacts::image_providers`]). A hub of 0.32.0 or older ignores them, and `files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    /// Files sent with the first prompt, as `images` are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PromptFile>,
}

/// A request to create a session on the best machine, and where it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Placement {
    /// The request.
    pub placement_id: PlacementId,
    /// Who asked; the session is theirs.
    pub person_id: PersonId,
    /// The project it works on.
    pub project_id: ProjectId,
    /// The provider it runs on.
    pub provider: Provider,
    /// What its machine must be or have besides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// When it was asked for.
    #[schemars(with = "crate::TimestampSchema")]
    pub requested_at: Timestamp,
    /// Where it stands.
    pub state: PlacementState,
}

/// Where a [`Placement`] stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlacementState {
    /// No machine takes it now; the hub tries again whenever a machine connects or changes.
    Waiting {
        /// Why, by the first placement rule no machine passes.
        reason: WaitReason,
        /// Why, for the person, such as "no online machine has herder cloned".
        message: String,
    },
    /// The hub sent it to `host_id`, which is creating the session.
    Starting {
        /// The machine.
        host_id: HostId,
    },
    /// The session exists.
    Placed {
        /// The machine it runs on.
        host_id: HostId,
        /// The session.
        session_id: SessionId,
    },
}

/// Why a [`Placement`] waits: the first placement rule no machine passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// No machine with the person as an owner or member is online (for work that runs only on
    /// machines marked 24/7, no such machine marked so).
    NoMachine,
    /// None of those meets the `needs`, or none takes the images or files sent along.
    Needs,
    /// None of those has the project cloned.
    NotCloned,
    /// None of those has an account of the provider.
    NoAccount,
    /// Every account of the provider on those has hit its limit.
    NoRoom,
    /// The machines that fit refused it or did not answer; the hub tries them again a minute
    /// later.
    Refused,
}

/// The hub asks a host to create a placed session, with
/// [`crate::HubMessage::StartPlacedSession`]. The host answers with
/// [`crate::HostMessage::PlacedSessionStarted`]; for a placement it already started, with the
/// same session rather than a second one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacedSessionStart {
    /// The request.
    pub placement_id: PlacementId,
    /// Who asked: the host creates the session as this person, who must be an owner or a
    /// member of it.
    pub person_id: PersonId,
    /// What they asked for.
    pub spec: PlacementSpec,
}

/// A host's answer to [`PlacedSessionStart`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacedSessionResult {
    /// The request.
    pub placement_id: PlacementId,
    /// How it went.
    pub outcome: PlacedSessionOutcome,
}

/// Whether a host created a placed session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PlacedSessionOutcome {
    /// The session exists, and its first prompt, if any, was sent.
    Started {
        /// The session.
        session_id: SessionId,
    },
    /// The host created none; the hub tries another machine.
    Refused {
        /// Why, for the person.
        message: String,
    },
}
