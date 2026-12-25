//! Children on other machines (`docs/specs/scheduled-jobs.md`, Agents place their own work):
//! the hub places a primary's child on one of its owners' hosts, as it places a run, and
//! carries the task traffic between the primary's host and the child's
//! ([`herder_protocol::remote_child`]).
//!
//! - `spawn_child` from the primary's host goes to the host [`Schedules::place_now`] picks,
//!   never the sender; with none, the hub answers the refusal itself: `host_busy` when a
//!   host fits but has no account with room, `not_allowed` when none fits or the Scheduled
//!   jobs integration is off.
//! - `child_spawn_result` goes back to the primary's host, `child_command` to the child's host
//!   and its `child_command_result` back to the host that sent the command. A command for a
//!   child whose host is not connected is refused `host_busy` by the hub.
//! - `child_update` goes to the primary's host it names, and `child_update_ack` to the child's
//!   host. An update the primary's host misses, as it is not connected, is sent again by the
//!   child's host until acknowledged.
//!
//! The hub carries these only between hosts one of its owners owns. It learns where each
//! session is from the spawns and updates it carried, and else from the sessions hosts
//! replicate to it; what it learned is kept in memory only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use herder_protocol::{
    ChildCommandOutcome, ChildCommandResult, ChildRefusal, ChildSpawn, ChildSpawnOutcome,
    ChildSpawnResult, HostId, HostMessage, HubMessage, SessionId,
};
use tracing::{debug, info};

use super::schedules::{Carries, OFF, Schedules, Unplaced, Work};
use super::{HubStore, blocking};

/// Seconds a primary's host is told to wait when no host can take its child now, or the
/// child's host is not connected.
pub(crate) const RETRY_AFTER_SECS: u32 = 60;

/// The hub's side of children on other machines.
pub(crate) struct Children {
    store: Arc<Mutex<HubStore>>,
    schedules: Arc<Schedules>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The host of each session the hub carried traffic for.
    hosts: HashMap<SessionId, HostId>,
    /// The host that sent each command not answered yet, by child and request id.
    commands: HashMap<(SessionId, u64), HostId>,
}

impl Children {
    pub(crate) fn new(store: Arc<Mutex<HubStore>>, schedules: Arc<Schedules>) -> Self {
        Self {
            store,
            schedules,
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is one map write, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The host of `session`: as the hub last carried it, else as its host replicates it.
    async fn host_of(&self, session: &SessionId) -> Option<HostId> {
        if let Some(host) = self.lock().hosts.get(session) {
            return Some(host.clone());
        }
        let id = session.clone();
        blocking(&self.store, move |store| store.host_of(&id))
            .await
            .ok()
            .flatten()
    }

    /// Takes one of `host`'s messages about children on other machines; the answer to send it,
    /// if any.
    pub(crate) async fn host_message(
        &self,
        host: &HostId,
        message: HostMessage,
    ) -> Option<HubMessage> {
        if !self.schedules.owned_host(host) {
            debug!(host_id = %host, "a host none of the hub's owners owns sent child traffic");
            return refusal(message);
        }
        match message {
            HostMessage::SpawnChild(spawn) => self.spawn(host, spawn),
            HostMessage::ChildSpawnResult(result) => {
                if let ChildSpawnOutcome::Created { .. } = result.outcome {
                    self.lock()
                        .hosts
                        .insert(result.child_session_id.clone(), host.clone());
                }
                if let Some(primary) = self.host_of(&result.parent_session_id).await {
                    self.forward(&primary, HubMessage::ChildSpawnResult(result));
                }
                None
            }
            HostMessage::ChildCommand(command) => {
                let child = command.child_session_id.clone();
                let target = self.host_of(&child).await;
                let key = (child.clone(), command.request_id);
                let request_id = command.request_id;
                self.lock().commands.insert(key.clone(), host.clone());
                let sent = target
                    .is_some_and(|target| self.forward(&target, HubMessage::ChildCommand(command)));
                if sent {
                    return None;
                }
                self.lock().commands.remove(&key);
                Some(HubMessage::ChildCommandResult(ChildCommandResult {
                    request_id,
                    child_session_id: child,
                    outcome: ChildCommandOutcome::Refused {
                        reason: ChildRefusal::HostBusy {
                            retry_after_secs: RETRY_AFTER_SECS,
                        },
                        message: "the child's machine is not connected to the hub now; the \
                                  child carries on there, and its reports come once it is back"
                            .into(),
                    },
                }))
            }
            HostMessage::ChildCommandResult(result) => {
                let key = (result.child_session_id.clone(), result.request_id);
                let sender = self.lock().commands.remove(&key);
                if let Some(sender) = sender {
                    self.forward(&sender, HubMessage::ChildCommandResult(result));
                }
                None
            }
            HostMessage::ChildUpdate(update) => {
                self.lock()
                    .hosts
                    .insert(update.child_session_id.clone(), host.clone());
                let primary = update.parent_host.clone();
                // Missed while the primary's host is away: the child's host sends it again.
                self.forward(&primary, HubMessage::ChildUpdate(update));
                None
            }
            HostMessage::ChildUpdateAck(cursor) => {
                if let Some(child) = self.host_of(&cursor.session_id).await {
                    self.forward(&child, HubMessage::ChildUpdateAck(cursor));
                }
                None
            }
            _ => None,
        }
    }

    /// Places `spawn` from `host` on another host and sends it there; the refusal to answer
    /// with when it goes nowhere.
    fn spawn(&self, host: &HostId, spawn: ChildSpawn) -> Option<HubMessage> {
        let refuse = |reason, message: String| {
            Some(HubMessage::ChildSpawnResult(ChildSpawnResult {
                child_session_id: spawn.child_session_id.clone(),
                parent_session_id: spawn.parent_session_id.clone(),
                outcome: ChildSpawnOutcome::Refused { reason, message },
            }))
        };
        if spawn.parent_host != *host {
            return refuse(
                ChildRefusal::NotAllowed,
                "a host spawns children only of its own sessions".into(),
            );
        }
        let work = Work {
            project_id: Some(&spawn.project_id),
            provider: Some(&spawn.provider),
            needs: &spawn.needs,
            person: None,
            carries: Carries::default(),
        };
        let target = match self.schedules.place_now(work, host) {
            Ok(target) => target,
            Err(Unplaced::Off) => return refuse(ChildRefusal::NotAllowed, OFF.into()),
            Err(Unplaced::Busy) => {
                return refuse(
                    ChildRefusal::HostBusy {
                        retry_after_secs: RETRY_AFTER_SECS,
                    },
                    format!(
                        "the machines that have the project and what the child needs have no \
                         {} account with room now",
                        spawn.provider.as_str()
                    ),
                );
            }
            Err(Unplaced::NoHost) => {
                return refuse(ChildRefusal::NotAllowed, unplaced(&spawn));
            }
        };
        let (child, primary) = (
            spawn.child_session_id.clone(),
            spawn.parent_session_id.clone(),
        );
        {
            let mut state = self.lock();
            state.hosts.insert(primary, host.clone());
            state.hosts.insert(child.clone(), target.clone());
        }
        if !self.forward(&target, HubMessage::SpawnChild(spawn.clone())) {
            return refuse(
                ChildRefusal::HostBusy {
                    retry_after_secs: RETRY_AFTER_SECS,
                },
                "the machine picked for the child just went away".into(),
            );
        }
        info!(child_session_id = %child, from = %host, to = %target, "child placed");
        None
    }

    /// Sends `message` to `host` when one of the hub's owners owns it and it is connected;
    /// whether it went.
    fn forward(&self, host: &HostId, message: HubMessage) -> bool {
        self.schedules.owned_host(host) && self.schedules.send_to(host, message)
    }
}

/// Why no machine takes `spawn`, for the agent.
fn unplaced(spawn: &ChildSpawn) -> String {
    let needs: Vec<String> = spawn
        .needs
        .iter()
        .map(|need| {
            serde_json::to_value(need)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect();
    let needs = if needs.is_empty() {
        String::new()
    } else {
        format!(" and has {}", needs.join(", "))
    };
    format!(
        "no machine marked 24/7 is connected, has project {} and a {} account{needs}; an owner \
         can mark a machine that has what the child needs 24/7 on its page in the herder app, \
         or clone the project on one",
        spawn.project_id,
        spawn.provider.as_str()
    )
}

/// What a host none of the hub's owners owns is told: its spawns and commands are refused.
fn refusal(message: HostMessage) -> Option<HubMessage> {
    let message_text = "this hub carries children only between its owners' machines".to_owned();
    match message {
        HostMessage::SpawnChild(spawn) => Some(HubMessage::ChildSpawnResult(ChildSpawnResult {
            child_session_id: spawn.child_session_id,
            parent_session_id: spawn.parent_session_id,
            outcome: ChildSpawnOutcome::Refused {
                reason: ChildRefusal::NotAllowed,
                message: message_text,
            },
        })),
        HostMessage::ChildCommand(command) => {
            Some(HubMessage::ChildCommandResult(ChildCommandResult {
                request_id: command.request_id,
                child_session_id: command.child_session_id,
                outcome: ChildCommandOutcome::Refused {
                    reason: ChildRefusal::NotAllowed,
                    message: message_text,
                },
            }))
        }
        _ => None,
    }
}
