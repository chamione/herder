//! Opaque identifier newtypes.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! id {
    ($(#[$doc:meta] $name:ident),+ $(,)?) => {$(
        #[$doc]
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an existing identifier string.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// The identifier as a string.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )+};
}

id! {
    /// Identifies a session; a ULID string, opaque to receivers.
    SessionId,
    /// Identifies a turn within a session; a ULID string, opaque to receivers.
    TurnId,
    /// Identifies an item within a session; a ULID string, opaque to receivers.
    ItemId,
    /// Identifies an approval request within a session; a ULID string, opaque to receivers.
    ApprovalId,
    /// Identifies a question within a session; a ULID string, opaque to receivers.
    QuestionId,
    /// Identifies a host running a daemon; a ULID string, opaque to receivers.
    HostId,
    /// Identifies a provider account on a host; the name its owner gave it, opaque to receivers.
    AccountId,
    /// Identifies a named user of a daemon; a ULID string, opaque to receivers.
    UserId,
    /// Identifies a person across every daemon that knows them; a UUID string, opaque to receivers.
    PersonId,
    /// Identifies a paired client device; a ULID string, opaque to receivers.
    DeviceId,
    /// Opaque management identifier for a browser session on its issuing hub.
    BrowserSessionId,
    /// Identifies a terminal on a host; a ULID string, opaque to receivers.
    TerminalId,
    /// Client-chosen idempotency key of a command; a ULID string, opaque to the daemon.
    CommandId,
    /// Identifies an image a prompt carried, within its session; a ULID string, opaque.
    AttachmentId,
    /// Identifies a web artifact across all its versions; opaque to receivers.
    ArtifactId,
    /// Identifies an immutable version of a web artifact; opaque to receivers.
    ArtifactVersionId,
    /// Identifies a person's request to edit a web artifact, on its hub; a ULID string, opaque.
    ArtifactEditId,
    /// Identifies a scheduled job on its hub; a ULID string, opaque to receivers.
    ScheduleId,
    /// Identifies one run of a scheduled job on its hub; a ULID string, opaque to receivers.
    RunId,
    /// Identifies a request for a session on the best machine, on its hub; a ULID, opaque.
    PlacementId,
    /// Identifies a prompt waiting in its session's queue; a ULID string, opaque.
    PromptId,
    /// Identifies a chat bot on a host; the name its owner gave it, opaque to receivers.
    BotId,
    /// Identifies a fact a bot remembers, within its bot; a ULID string, opaque to receivers.
    FactId,
    /// Identifies an entry of a personal agent's ledger, on its hub; a ULID string, opaque.
    LedgerEntryId,
}
