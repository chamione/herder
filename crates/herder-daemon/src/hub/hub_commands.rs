//! The host side of the commands a session asks this host's hub, carried over the replication
//! connection ([`super::Replicator`]) for the person the agent acts for: an agent's `schedule`
//! tool (`docs/specs/scheduled-jobs.md`, Decided in P36.8), and a personal agent's reads and
//! changes of its person's ledger, memory and name (`docs/specs/personal-agent.md`, Decided
//! in P39.5).
//!
//! The replicator attaches itself here while it is connected. A request made while it is not,
//! or that the hub does not answer within [`ANSWER_TIMEOUT`], fails: the hub keeps the jobs
//! and the personal agents' state, and the host keeps nothing of them.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use herder_protocol::{
    CommandResult, ErrorCode, ErrorInfo, PersonId, PersonalAgentCommandBody, PersonalAgentOutcome,
    ScheduleCommandBody, ScheduleCommandOutcome,
};
use tokio::sync::{mpsc, oneshot};

/// How long the hub gets to answer a request.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Where this host's schedule and personal agent commands go while it is connected to its
/// hub.
#[derive(Default)]
pub struct HubCommands {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The open replication connection, by its number, and where its requests go.
    connection: Option<(u64, mpsc::UnboundedSender<Ask>)>,
    /// Connections attached so far, to number the next.
    attached: u64,
}

/// A command for the hub for `person`, sent on the replication connection.
pub(super) struct Ask {
    pub(super) person: PersonId,
    pub(super) command: Carried,
}

/// The command an [`Ask`] carries, and where its answer goes.
pub(super) enum Carried {
    Schedule {
        command: ScheduleCommandBody,
        answer: oneshot::Sender<ScheduleCommandOutcome>,
    },
    PersonalAgent {
        command: PersonalAgentCommandBody,
        answer: oneshot::Sender<PersonalAgentOutcome>,
    },
}

/// Detaches its connection when dropped.
pub(super) struct Attached<'a> {
    commands: &'a HubCommands,
    number: u64,
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let mut state = self.commands.lock();
        if state
            .connection
            .as_ref()
            .is_some_and(|(number, _)| *number == self.number)
        {
            state.connection = None;
        }
    }
}

impl HubCommands {
    /// Sends requests to a connection that just opened, in place of any earlier one, until
    /// the returned guard drops.
    pub(super) fn attach(&self) -> (Attached<'_>, mpsc::UnboundedReceiver<Ask>) {
        let (asks, received) = mpsc::unbounded_channel();
        let mut state = self.lock();
        state.attached += 1;
        let number = state.attached;
        state.connection = Some((number, asks));
        drop(state);
        let attached = Attached {
            commands: self,
            number,
        };
        (attached, received)
    }

    /// Runs `command` on the hub for `person`, who is authorized for it on this host: the
    /// result the person's own client would get, or why the hub refused it.
    pub async fn schedule(
        &self,
        person: PersonId,
        command: ScheduleCommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let (answer, answered) = oneshot::channel();
        let command = Carried::Schedule { command, answer };
        self.ask(
            person,
            command,
            answered,
            "the scheduled jobs",
            "schedule jobs",
        )
        .await?
        .into_result()
    }

    /// Runs the personal agent command `command` on the hub for `person`, whose agent asks:
    /// the result the person's own client would get, or why the hub refused it.
    pub async fn personal_agent(
        &self,
        person: PersonId,
        command: PersonalAgentCommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let (answer, answered) = oneshot::channel();
        let command = Carried::PersonalAgent { command, answer };
        let keeps = "the personal agent's ledger and memory";
        self.ask(person, command, answered, keeps, "keep a personal agent")
            .await?
            .into_result()
    }

    /// Sends `command` for `person` and waits for its answer on `answered`. `keeps` says what
    /// the hub keeps and `does` what a hub too old cannot do, for the refusals.
    async fn ask<T>(
        &self,
        person: PersonId,
        command: Carried,
        answered: oneshot::Receiver<T>,
        keeps: &str,
        does: &str,
    ) -> Result<T, ErrorInfo> {
        let connection = self
            .lock()
            .connection
            .as_ref()
            .map(|(_, asks)| asks.clone());
        let unreachable = || {
            unavailable(&format!(
                "this machine cannot reach its hub now, which keeps {keeps}; try again later"
            ))
        };
        let connection = connection.ok_or_else(unreachable)?;
        connection
            .send(Ask { person, command })
            .map_err(|_| unreachable())?;
        match tokio::time::timeout(ANSWER_TIMEOUT, answered).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err(unreachable()),
            // A hub older than the command skips it.
            Err(_) => Err(unavailable(&format!(
                "this machine's hub did not answer; it may run a herder too old to {does}, so \
                 update it"
            ))),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every update is a field write or two, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A command that cannot reach the hub; `unsupported`, which the `schedule` tool tells the
/// agent as `unavailable`.
pub(crate) fn unavailable(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Unsupported,
        message: message.into(),
    }
}
