//! Every session through the hub (`docs/specs/personal-agent.md`, Decided in P39.4): an
//! agent's `overview` lists the hub's other machines' sessions, and its `send_session` reaches
//! a session on one of them ([`herder_protocol::hub_sessions`]).
//!
//! The hub takes both only from a host one of its owners owns, for a person on the hub, as it
//! takes schedule commands. It answers `list_hub_sessions` from its session index, as the
//! person's own client sees it. It forwards a `session_message` to the host that has the
//! session now, under a request id of its own so two hosts' ids never meet, and that host's
//! result back to the sender; the receiving host authorizes the person by their role there.
//! It refuses a message itself when no machine has the session, when the session's machine is
//! not connected, or is not one of its owners'. What it forwarded is kept in memory, for
//! [`FORWARD_TTL`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use herder_protocol::{
    ErrorCode, ErrorInfo, HostId, HostMessage, HubMachine, HubMessage, HubSessions,
    HubSessionsOutcome, HubSessionsRequest, PersonId, SessionMessage, SessionMessageOutcome,
    SessionMessageRefusal, SessionMessageResult, UserId,
};
use tracing::warn;

use super::{Shared, blocking};

/// Seconds a sender is told to wait when the session's machine is not connected.
const RETRY_AFTER_SECS: u32 = 60;

/// How long the hub waits for the receiving host's result; longer than the sender waits.
const FORWARD_TTL: Duration = Duration::from_secs(120);

/// The messages the hub forwarded and has no result of yet.
#[derive(Default)]
pub(crate) struct SessionMessages {
    state: Mutex<Forwarded>,
}

#[derive(Default)]
struct Forwarded {
    /// The hub's id of the last message forwarded.
    last: u64,
    /// Each forwarded message not answered yet, by the hub's id.
    waiting: HashMap<u64, Waiting>,
}

struct Waiting {
    /// The host the message went to, the one whose result the hub takes.
    to: HostId,
    /// The host that sent it, and its own id of it.
    from: HostId,
    request_id: u64,
    sent: Instant,
}

impl SessionMessages {
    fn lock(&self) -> MutexGuard<'_, Forwarded> {
        // Every change is one map write, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether the hub carries sessions for `person` from `host`; why not, when it does not.
fn authorize(shared: &Shared, host: &HostId, person: &PersonId) -> Result<(), ErrorInfo> {
    if !shared.schedules.owned_host(host) {
        return Err(forbidden(
            "this machine is not one of the hub owner's machines, so the hub shows it no other \
             machine's sessions",
        ));
    }
    if shared.auth.role(&UserId::new(person.as_str())).is_none() {
        return Err(forbidden(
            "the person who prompted this session is not on the hub; an owner invites them",
        ));
    }
    Ok(())
}

/// The hub's answer to `request` from `host`.
pub(super) async fn list(
    shared: &Shared,
    host: &HostId,
    request: HubSessionsRequest,
) -> HubSessions {
    let outcome = match authorize(shared, host, &request.person) {
        Err(error) => HubSessionsOutcome::Rejected { error },
        Ok(()) => match machines(shared, host).await {
            Ok(machines) => HubSessionsOutcome::Listed { machines },
            Err(err) => {
                warn!("cannot list the hub's sessions for a host: {err:#}");
                HubSessionsOutcome::Rejected {
                    error: ErrorInfo {
                        code: ErrorCode::Internal,
                        message: "cannot read the hub database".into(),
                    },
                }
            }
        },
    };
    HubSessions {
        request_id: request.request_id,
        outcome,
    }
}

/// Every machine that replicates here but `asking`, with its sessions where they are now.
async fn machines(shared: &Shared, asking: &HostId) -> anyhow::Result<Vec<HubMachine>> {
    let (hosts, index) =
        blocking(&shared.store, |store| Ok((store.hosts()?, store.index()?))).await?;
    let presence = shared.fleet.presence();
    let mut machines: BTreeMap<HostId, HubMachine> = BTreeMap::new();
    for host in hosts {
        if host.host_id == *asking {
            continue;
        }
        machines
            .entry(host.host_id.clone())
            .or_insert_with(|| HubMachine {
                online: presence.online(&host.host_id),
                host_id: host.host_id,
                name: host.host_name,
                sessions: Vec::new(),
            });
    }
    for (host, summary) in index {
        if let Some(machine) = machines.get_mut(&host) {
            machine.sessions.push(summary);
        }
    }
    Ok(machines.into_values().collect())
}

/// Takes one of `host`'s session messages or results; the answer to send it, if any.
pub(super) async fn host_message(
    shared: &Shared,
    host: &HostId,
    message: HostMessage,
) -> Option<HubMessage> {
    match message {
        HostMessage::SessionMessage(message) => forward(shared, host, message).await,
        HostMessage::SessionMessageResult(mut result) => {
            let mut state = shared.session_messages.lock();
            let from_target = state
                .waiting
                .get(&result.request_id)
                .is_some_and(|waiting| waiting.to == *host);
            if !from_target {
                return None;
            }
            let waiting = state.waiting.remove(&result.request_id)?;
            drop(state);
            result.request_id = waiting.request_id;
            // A sender that went away gave up on it.
            shared
                .schedules
                .send_to(&waiting.from, HubMessage::SessionMessageResult(result));
            None
        }
        _ => None,
    }
}

/// Forwards `message` from `host` to the host that has its session; the refusal to answer
/// with when it goes nowhere.
async fn forward(
    shared: &Shared,
    host: &HostId,
    mut message: SessionMessage,
) -> Option<HubMessage> {
    let request_id = message.request_id;
    let refuse = |reason, text: String| {
        Some(HubMessage::SessionMessageResult(SessionMessageResult {
            request_id,
            outcome: SessionMessageOutcome::Refused {
                reason,
                message: text,
            },
        }))
    };
    let busy = SessionMessageRefusal::HostBusy {
        retry_after_secs: RETRY_AFTER_SECS,
    };
    if let Err(error) = authorize(shared, host, &message.person) {
        return refuse(SessionMessageRefusal::NotAllowed, error.message);
    }
    let session = message.session_id.clone();
    let target = {
        let session = session.clone();
        blocking(&shared.store, move |store| store.host_of(&session)).await
    };
    let target = match target {
        Ok(Some(target)) if target != *host => target,
        Ok(_) => {
            return refuse(
                SessionMessageRefusal::NotFound,
                format!("no other machine of the hub has session {session}; `overview` lists them"),
            );
        }
        Err(err) => {
            warn!("cannot look up a session's host: {err:#}");
            return refuse(busy, "the hub cannot read its database now".into());
        }
    };
    if !shared.fleet.presence().online(&target) {
        return refuse(
            busy,
            format!(
                "the machine that has session {session} is not connected to the hub now; retry \
                 in {RETRY_AFTER_SECS} seconds"
            ),
        );
    }
    if !shared.schedules.owned_host(&target) {
        return refuse(
            SessionMessageRefusal::NotAllowed,
            format!(
                "session {session} is on a machine none of the hub's owners owns, which the hub \
                 carries no messages to"
            ),
        );
    }
    let id = {
        let mut state = shared.session_messages.lock();
        state
            .waiting
            .retain(|_, waiting| waiting.sent.elapsed() < FORWARD_TTL);
        state.last += 1;
        let id = state.last;
        state.waiting.insert(
            id,
            Waiting {
                to: target.clone(),
                from: host.clone(),
                request_id,
                sent: Instant::now(),
            },
        );
        id
    };
    message.request_id = id;
    if shared
        .schedules
        .send_to(&target, HubMessage::SessionMessage(message))
    {
        return None;
    }
    shared.session_messages.lock().waiting.remove(&id);
    refuse(
        busy,
        format!("the machine that has session {session} just went away; retry later"),
    )
}

fn forbidden(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Forbidden,
        message: message.into(),
    }
}
