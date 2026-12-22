//! Children on other machines (`docs/specs/scheduled-jobs.md`, Agents place their own work;
//! `docs/remote-children.md` §4, with the hub in place of the peer connection).
//!
//! # On the primary's host
//!
//! `spawn` with `needs` this machine does not meet places the child through the hub. The
//! host commits the primary's worktree as a checkpoint and pushes it to `origin`
//! ([`checkpoint::push_spawn`]); a repository with no `origin`, or a failed push, refuses the
//! spawn as `not_allowed` with the reason. It then sends `spawn_child`, with the child's id
//! chosen here, and waits for the hub to place it and the child's host to start it. A spawn
//! is sent again on every reconnect until it is answered, so a dropped connection starts no
//! second child. Once it started, the primary's journal gets `child_spawned` naming the
//! child's host, and the child is known here ([`RemoteChild`]).
//!
//! `send`, `answer` and `escalate` on the child go through the hub as `child_command`s and
//! wait for the child's host's answer; with the hub out of reach they fail `host_busy`.
//! Each `child_update` from the child's host is applied once: a report journals
//! `child_reported` in the primary and joins its `wait_for` queue in [`super::tasks::Tasks`],
//! a request joins the queue and `status`, a withdrawal leaves them, and a status change
//! says whether the child works. Each is acknowledged by its seq. `status` shows the child's
//! last known status, branch and report, so an unreachable child shows as it last was.
//!
//! What is known of remote children is kept in memory. After a restart the primary's journal
//! tells which children are remote, and where; until its next update, such a child is idle
//! once it has reported and running before.
//!
//! # On the child's host
//!
//! `spawn_child` creates the child as the host's first owner, which the hub sends only to a
//! machine an owner ticked in its Scheduled jobs integration: in the project's clone, on the account of the provider with the most room, at most at
//! the spawn's permission ceiling and the host's `[hub_work] max_permission`. Its worktree
//! starts from the checkpoint, fetched from `origin`, and its session names the primary and
//! the primary's host as its parent. The spawn's prompt is its first prompt, from the primary.
//!
//! The child's actor tells this module, instead of a local primary, of each report, status
//! change and request for the primary ([`RemoteChildren::tell`]). Each update carries the
//! child's journal seq; they go to the hub one at a time per child, each sent again until the
//! primary's host acknowledges it, so none is lost to a reconnect on either side. They are
//! kept in memory: a restart of the child's host drops those not acknowledged.
//!
//! `child_command`s from the primary run as the local task tools' do, once the child's host
//! checked that the child's parent sent them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use herder_protocol::{
    AgentMessage, AgentPost, AgentPromptOutcome, ChildCommand, ChildCommandBody,
    ChildCommandOutcome, ChildCommandResult, ChildRefusal, ChildRequest, ChildRequestRef,
    ChildSpawn, ChildSpawnOutcome, ChildSpawnResult, ChildUpdate, ChildUpdateBody, Cursor,
    EventBody, HostId, HostMessage, HubMessage, HubSessionsOutcome, Need, PermissionMode, Provider,
    Seq, SessionAnswerOutcome, SessionId, SessionMessageOutcome, SessionStatus,
};
use herder_store::Session;
use herder_tasktools::{
    AnswerInput, ChildStatus, ErrorCode, Request, RequestRef, SpawnOutput, ToolError, WaitForOutput,
};
use tokio::sync::{broadcast, oneshot, watch};
use tokio::time::Instant;
use tracing::{info, warn};

use super::actor::{self, PrimaryAct};
use super::hub_work::Platform;
use super::tasks::tool_error;
use super::{CreateRequest, RemoteSpawn, SessionManager};
use crate::hub::schedules::cap_permission;
use crate::worktree::checkpoint;

/// How long `spawn` waits for the hub to place a child and its host to start it, which
/// fetches the checkpoint first.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(300);

/// How long `send`, `answer` and `escalate` wait for the child's host.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// How long an update waits for its acknowledgement before it is sent again.
const RESEND_AFTER: Duration = Duration::from_secs(10);

/// Seconds an agent is told to wait when the hub is out of reach.
const RETRY_AFTER_SECS: u32 = 60;

/// This host's children on other machines, and the children it runs for primaries on others.
#[derive(Default)]
pub struct RemoteChildren {
    state: Mutex<State>,
    /// Bumped whenever there is something to send the hub.
    changed: watch::Sender<u64>,
    /// The id of the last command sent.
    requests: AtomicU64,
    /// What personal agents say in this host's bots' threads ([`super::bot_agents`]).
    posts: Posts,
}

/// Where the hub's [`AgentPost`]s go on to the bots.
struct Posts(broadcast::Sender<AgentPost>);

impl Default for Posts {
    fn default() -> Self {
        Self(broadcast::channel(super::bot_agents::POSTS).0)
    }
}

#[derive(Default)]
struct State {
    /// This host, once it is linked to a hub.
    host: Option<HostId>,
    /// Whether the hub connection is up.
    connected: bool,
    /// Messages for the hub not sent yet, oldest first.
    unsent: VecDeque<HostMessage>,
    /// Spawns of this host's primaries not answered yet, by child.
    spawns: HashMap<SessionId, Spawning>,
    /// Commands of this host's primaries not answered yet, by request id.
    commands: HashMap<u64, Commanded>,
    /// This host's primaries' children on other machines.
    children: HashMap<SessionId, RemoteChild>,
    /// The seq of the latest update applied, per child of this host's primaries.
    taken: HashMap<SessionId, Seq>,
    /// Children this host is starting for primaries elsewhere.
    starting: HashSet<SessionId>,
    /// Updates of the children this host runs for primaries elsewhere not acknowledged yet,
    /// oldest first, per child.
    updates: HashMap<SessionId, VecDeque<Unacked>>,
    /// The seq of the latest update told, per child this host runs.
    told: HashMap<SessionId, Seq>,
    /// This host's agents' asks of other machines' sessions not answered yet, by request id
    /// ([`super::hub_sessions`]).
    asks: HashMap<u64, Asked>,
}

/// An `overview`, `send_session` or answer waiting for the hub.
pub(super) enum Asked {
    Sessions(oneshot::Sender<HubSessionsOutcome>),
    Message(oneshot::Sender<SessionMessageOutcome>),
    /// An agent's answer to a session's question or approval request.
    Answer(oneshot::Sender<SessionAnswerOutcome>),
    /// A bot's prompt for a personal agent ([`super::bot_agents`]).
    Prompt(oneshot::Sender<AgentPromptOutcome>),
}

/// A spawn sent to the hub and not answered yet.
struct Spawning {
    spawn: ChildSpawn,
    /// Whether this connection carried it.
    sent: bool,
    /// The `spawn` call waiting for it; gone once it gave up.
    answer: Option<oneshot::Sender<ChildSpawnOutcome>>,
}

/// A command sent to a child on another machine and not answered yet.
struct Commanded {
    /// The `send`, `answer` or `escalate` call waiting for it.
    answer: oneshot::Sender<ChildCommandOutcome>,
    /// For a `send`, its primary: the child works once it took it.
    sent_by: Option<SessionId>,
}

/// An update sent, or to send, and not acknowledged yet.
struct Unacked {
    update: ChildUpdate,
    /// When this connection last sent it.
    sent: Option<Instant>,
}

/// A child of one of this host's primaries that runs on another machine, as last known.
#[derive(Clone, Debug)]
pub(crate) struct RemoteChild {
    pub(crate) primary: SessionId,
    pub(crate) task: String,
    pub(crate) branch: Option<String>,
    pub(crate) status: SessionStatus,
}

/// Holds a hub connection up; dropped when it closes.
pub(crate) struct Connected(Arc<RemoteChildren>);

impl Drop for Connected {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.connected = false;
        for spawning in state.spawns.values_mut() {
            spawning.sent = false;
        }
        for queue in state.updates.values_mut() {
            for unacked in queue {
                unacked.sent = None;
            }
        }
        // Their answers may never come: each caller hears the hub is out of reach.
        state.commands.clear();
        state.asks.clear();
    }
}

impl RemoteChildren {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is a few map writes, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// This host, `host`, replicates to a hub, which carries its children on other machines.
    pub(crate) fn link(&self, host: HostId) {
        self.lock().host = Some(host);
    }

    /// Wakes whenever there is something to send the hub.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The hub connection is up until the guard drops.
    pub(crate) fn connect(self: &Arc<Self>) -> Connected {
        self.lock().connected = true;
        Connected(Arc::clone(self))
    }

    /// What to send the hub now, in order: messages not sent yet, spawns this connection did
    /// not carry, and each child's oldest update not acknowledged, once it is due.
    pub(crate) fn outbox(&self) -> Vec<HostMessage> {
        let mut state = self.lock();
        let mut messages: Vec<HostMessage> = state.unsent.drain(..).collect();
        for spawning in state.spawns.values_mut() {
            if !std::mem::replace(&mut spawning.sent, true) {
                messages.push(HostMessage::SpawnChild(spawning.spawn.clone()));
            }
        }
        let now = Instant::now();
        for queue in state.updates.values_mut() {
            if let Some(oldest) = queue.front_mut()
                && oldest
                    .sent
                    .is_none_or(|sent| now.duration_since(sent) >= RESEND_AFTER)
            {
                oldest.sent = Some(now);
                messages.push(HostMessage::ChildUpdate(oldest.update.clone()));
            }
        }
        messages
    }

    pub(super) fn send(&self, message: HostMessage) {
        self.lock().unsent.push_back(message);
        self.bump();
    }

    /// Queues `body` for the primary `primary` on `primary_host` of `child`, a child this host
    /// runs, as of its journal's `seq`.
    pub(super) fn tell(
        &self,
        child: &SessionId,
        primary: &SessionId,
        primary_host: &HostId,
        seq: Seq,
        body: ChildUpdateBody,
    ) {
        let mut state = self.lock();
        // Increasing per child, even when the journal did not grow in between.
        let told = state.told.get(child).copied().unwrap_or(0);
        let seq = seq.max(told + 1);
        state.told.insert(child.clone(), seq);
        let update = ChildUpdate {
            child_session_id: child.clone(),
            parent_session_id: primary.clone(),
            parent_host: primary_host.clone(),
            seq,
            body,
        };
        state
            .updates
            .entry(child.clone())
            .or_default()
            .push_back(Unacked { update, sent: None });
        drop(state);
        self.bump();
    }

    /// Sends the hub the message `message` makes of a new request id, whose answer goes to
    /// `asked`; `false`, sending nothing, while the hub connection is down.
    pub(super) fn ask(&self, message: impl FnOnce(u64) -> HostMessage, asked: Asked) -> bool {
        let request_id = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
        let mut state = self.lock();
        if !state.connected {
            return false;
        }
        state.asks.insert(request_id, asked);
        state.unsent.push_back(message(request_id));
        drop(state);
        self.bump();
        true
    }

    /// Hands the hub's answer to the request `request_id` to whoever still waits for it.
    pub(super) fn answered(&self, request_id: u64) -> Option<Asked> {
        self.lock().asks.remove(&request_id)
    }

    /// Whether this host is linked to a hub, and the connection is up.
    pub(super) fn reach(&self) -> (Option<HostId>, bool) {
        let state = self.lock();
        (state.host.clone(), state.connected)
    }

    /// Hands `post` to the bots; none hears it while no bot runs.
    pub(super) fn post(&self, post: AgentPost) {
        let _ = self.posts.0.send(post);
    }

    /// What personal agents say in this host's bots' threads, from now on.
    pub(super) fn posts(&self) -> broadcast::Receiver<AgentPost> {
        self.posts.0.subscribe()
    }
}

impl SessionManager {
    /// This host's children on other machines.
    pub(crate) fn remote_children(&self) -> &Arc<RemoteChildren> {
        &self.inner.remote
    }

    /// What this machine is.
    fn platform(&self) -> Platform {
        self.hub_work()
            .map_or_else(Platform::this, |work| work.platform().clone())
    }

    /// Whether this machine meets every one of `needs`.
    pub(super) fn meets(&self, needs: &[Need]) -> bool {
        let platform = self.platform();
        needs.iter().all(|need| platform.meets(*need))
    }

    /// `spawn` of a child of `primary` with `needs` this machine does not meet: through the
    /// hub, on another machine.
    pub(super) async fn spawn_remote(
        &self,
        primary: &Session,
        spawn: RemoteSpawnRequest,
    ) -> Result<SpawnOutput, ToolError> {
        let remote = &self.inner.remote;
        let (host, connected) = remote.reach();
        let Some(host) = host else {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                "this machine is not linked to a hub, so it cannot place a child on a machine \
                 that has what it needs; leave `needs` out to spawn it here",
            ));
        };
        if !connected {
            return Err(ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "this machine cannot reach its hub now; keep working or call wait_for, then \
                     retry in {RETRY_AFTER_SECS} seconds"
                ),
            ));
        }
        let project = self
            .inner
            .journal
            .projects()
            .of_repo(&primary.repo)
            .cloned()
            .ok_or_else(|| {
                ToolError::new(
                    ErrorCode::NotAllowed,
                    "your repository is not one of this machine's projects, so no other machine \
                     knows it",
                )
            })?;
        let config = self.inner.checkpoints.get().ok_or_else(|| {
            ToolError::new(
                ErrorCode::NotAllowed,
                "this machine takes no checkpoints, so it cannot hand your work to another",
            )
        })?;
        let child = SessionId::new(ulid::Ulid::generate().to_string());
        let worktree = Path::new(&primary.worktree);
        let checkpoint = checkpoint::push_spawn(config, worktree, &primary.session_id, &child)
            .await
            .map_err(|err| {
                ToolError::new(
                    ErrorCode::NotAllowed,
                    format!(
                        "cannot push your work to `origin` for a child on another machine: \
                             {err}"
                    ),
                )
            })?;
        let message = ChildSpawn {
            child_session_id: child.clone(),
            parent_session_id: primary.session_id.clone(),
            parent_host: host,
            project_id: project.project_id,
            checkpoint,
            task: spawn.task,
            prompt: spawn.prompt,
            provider: spawn.provider,
            model: spawn.model,
            permission_ceiling: spawn.permission_mode,
            hop_count: spawn.hop_count,
            needs: spawn.needs,
        };
        let (answer, answered) = oneshot::channel();
        remote.lock().spawns.insert(
            child.clone(),
            Spawning {
                spawn: message,
                sent: false,
                answer: Some(answer),
            },
        );
        remote.bump();
        info!(child_session_id = %child, parent = %primary.session_id, "child sent to the hub");
        let outcome = tokio::time::timeout(SPAWN_TIMEOUT, answered).await;
        match outcome {
            Ok(Ok(ChildSpawnOutcome::Created { branch, .. })) => Ok(SpawnOutput { child, branch }),
            Ok(Ok(ChildSpawnOutcome::Refused { reason, message })) => Err(refused(reason, message)),
            Ok(Err(_)) | Err(_) => Err(ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "no machine has started the child {child} yet; it may still start, so call \
                     status before spawning it again"
                ),
            )),
        }
    }

    /// Takes one of the hub's messages about children on other machines. Starting a child
    /// and running a command happen in the background; their answers go out when ready.
    pub(crate) async fn child_message(&self, message: HubMessage) {
        let remote = &self.inner.remote;
        match message {
            HubMessage::SpawnChild(spawn) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    if let Some(result) = manager.start_remote_child(spawn).await {
                        manager
                            .inner
                            .remote
                            .send(HostMessage::ChildSpawnResult(result));
                    }
                });
            }
            HubMessage::ChildSpawnResult(result) => self.spawned(result).await,
            HubMessage::ChildCommand(command) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    let result = ChildCommandResult {
                        request_id: command.request_id,
                        child_session_id: command.child_session_id.clone(),
                        outcome: manager.run_child_command(command).await,
                    };
                    manager
                        .inner
                        .remote
                        .send(HostMessage::ChildCommandResult(result));
                });
            }
            HubMessage::ChildCommandResult(result) => {
                let waiting = remote.lock().commands.remove(&result.request_id);
                let Some(waiting) = waiting else {
                    return;
                };
                // Before any update this connection carries next, such as the report of the
                // turn the prompt starts.
                if let (Some(primary), ChildCommandOutcome::Done { .. }) =
                    (&waiting.sent_by, &result.outcome)
                {
                    let child = &result.child_session_id;
                    self.inner.tasks.set_working(primary, child, true);
                }
                let _ = waiting.answer.send(result.outcome);
            }
            HubMessage::ChildUpdate(update) => {
                let cursor = Cursor {
                    session_id: update.child_session_id.clone(),
                    after_seq: update.seq,
                };
                if let Err(err) = self.child_update(update).await {
                    // Not acknowledged: the child's host sends it again.
                    warn!("cannot take a child's update: {err:#}");
                    return;
                }
                remote.send(HostMessage::ChildUpdateAck(cursor));
            }
            HubMessage::ChildUpdateAck(cursor) => {
                let mut state = remote.lock();
                if let Some(queue) = state.updates.get_mut(&cursor.session_id) {
                    while queue
                        .front()
                        .is_some_and(|oldest| oldest.update.seq <= cursor.after_seq)
                    {
                        queue.pop_front();
                    }
                    if queue.is_empty() {
                        state.updates.remove(&cursor.session_id);
                    }
                }
                drop(state);
                remote.bump();
            }
            _ => {}
        }
    }

    /// The hub's answer to a spawn of one of this host's primaries: a child that started is
    /// journaled in its primary and followed, whether or not `spawn` still waits.
    async fn spawned(&self, result: ChildSpawnResult) {
        let remote = &self.inner.remote;
        let Some(spawning) = remote.lock().spawns.remove(&result.child_session_id) else {
            return;
        };
        if let ChildSpawnOutcome::Created { host_id, branch } = &result.outcome {
            let child = result.child_session_id.clone();
            let primary = spawning.spawn.parent_session_id.clone();
            let task = spawning.spawn.task.clone();
            info!(child_session_id = %child, host_id = %host_id, "child started on another machine");
            let body = EventBody::ChildSpawned {
                child_session_id: child.clone(),
                host_id: Some(host_id.clone()),
                task: task.clone(),
            };
            if let Err(err) = self.inner.journal.record(primary.clone(), None, body).await {
                warn!(%child, "cannot journal a child on another machine in {primary}: {err:#}");
            }
            remote.lock().children.insert(
                child.clone(),
                RemoteChild {
                    primary: primary.clone(),
                    task,
                    branch: branch.clone(),
                    status: SessionStatus::Running,
                },
            );
            self.inner.tasks.set_working(&primary, &child, true);
        }
        if let Some(answer) = spawning.answer {
            let _ = answer.send(result.outcome);
        }
    }

    /// Applies `update` from a child of one of this host's primaries, unless it was applied
    /// already; an update for no child of theirs is dropped.
    async fn child_update(&self, update: ChildUpdate) -> anyhow::Result<()> {
        let (primary, child) = (&update.parent_session_id, &update.child_session_id);
        if self.remote_child(primary, child).await?.is_none() {
            warn!(%child, %primary, "an update for no child of this host's sessions");
            return Ok(());
        }
        let remote = &self.inner.remote;
        if remote
            .lock()
            .taken
            .get(child)
            .is_some_and(|taken| *taken >= update.seq)
        {
            return Ok(());
        }
        let tasks = &self.inner.tasks;
        match update.body {
            ChildUpdateBody::Reported {
                turn_id,
                summary,
                status,
            } => {
                let body = EventBody::ChildReported {
                    child_session_id: child.clone(),
                    turn_id: turn_id.clone(),
                    summary: summary.clone(),
                };
                self.inner
                    .journal
                    .record(primary.clone(), None, body)
                    .await?;
                remote.set_status(child, status);
                let output = WaitForOutput::Report {
                    child: child.clone(),
                    turn_id,
                    summary,
                    status,
                };
                tasks.report(primary, child, output, working(status));
            }
            ChildUpdateBody::Status { status } => {
                remote.set_status(child, status);
                // A turn's end comes with its report, just after the status it ends in: only
                // the report says the child stopped working, as for a child here.
                if working(status) {
                    tasks.set_working(primary, child, true);
                }
            }
            ChildUpdateBody::Requested { request } => {
                tasks.route(primary, child, &task_request(request));
            }
            ChildUpdateBody::Withdrawn { request } => {
                tasks.withdraw(primary, child, &task_request_ref(request));
            }
        }
        remote.lock().taken.insert(child.clone(), update.seq);
        Ok(())
    }

    /// `child` when it is a child of `primary` on another machine, as last known.
    pub(super) async fn remote_child(
        &self,
        primary: &SessionId,
        child: &SessionId,
    ) -> anyhow::Result<Option<RemoteChild>> {
        if let Some(known) = self.inner.remote.lock().children.get(child) {
            return Ok((known.primary == *primary).then(|| known.clone()));
        }
        Ok(self
            .remote_children_of(primary)
            .await?
            .into_iter()
            .find_map(|(id, known)| (id == *child).then_some(known)))
    }

    /// `primary`'s children on other machines, oldest first, as last known; those not known
    /// since this host started are found in its journal.
    pub(super) async fn remote_children_of(
        &self,
        primary: &SessionId,
    ) -> anyhow::Result<Vec<(SessionId, RemoteChild)>> {
        let mut spawned = Vec::new();
        let mut reported = HashSet::new();
        for event in self.inner.journal.all(primary.clone()).await? {
            match event.body {
                EventBody::ChildSpawned {
                    child_session_id,
                    host_id: Some(_),
                    task,
                } => spawned.push((child_session_id, task)),
                EventBody::ChildReported {
                    child_session_id, ..
                } => {
                    reported.insert(child_session_id);
                }
                _ => {}
            }
        }
        let mut state = self.inner.remote.lock();
        let mut children = Vec::new();
        for (child, task) in spawned {
            let status = if reported.contains(&child) {
                SessionStatus::Idle
            } else {
                SessionStatus::Running
            };
            let known = state
                .children
                .entry(child.clone())
                .or_insert_with(|| RemoteChild {
                    primary: primary.clone(),
                    task,
                    branch: None,
                    status,
                })
                .clone();
            children.push((child, known));
        }
        Ok(children)
    }

    /// `status` of `primary`'s children on other machines, with `reports`, each child's latest.
    pub(super) async fn remote_status(
        &self,
        primary: &SessionId,
        reports: &mut HashMap<SessionId, String>,
    ) -> Result<Vec<ChildStatus>, ToolError> {
        let children = self
            .remote_children_of(primary)
            .await
            .map_err(|err| ToolError::new(ErrorCode::Internal, format!("{err:#}")))?;
        Ok(children
            .into_iter()
            .map(|(child, known)| ChildStatus {
                last_report: reports.remove(&child),
                open_questions: self.inner.tasks.open(&child),
                task: known.task,
                child,
                branch: known.branch,
                status: known.status,
            })
            .collect())
    }

    /// Sends `body` from `primary` to its child `child` on another machine and waits for the
    /// child's host; whether a prompt waits behind the child's running turn.
    pub(super) async fn command_remote(
        &self,
        primary: &SessionId,
        child: &SessionId,
        body: ChildCommandBody,
    ) -> Result<bool, ToolError> {
        let remote = &self.inner.remote;
        let unreachable = || {
            ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "the hub cannot be reached now, so the child {child} on another machine \
                     cannot be; retry in {RETRY_AFTER_SECS} seconds"
                ),
            )
        };
        if !remote.reach().1 {
            return Err(unreachable());
        }
        let request_id = remote.requests.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = oneshot::channel();
        let sent_by = matches!(body, ChildCommandBody::Send { .. }).then(|| primary.clone());
        {
            let mut state = remote.lock();
            state
                .commands
                .insert(request_id, Commanded { answer, sent_by });
            state
                .unsent
                .push_back(HostMessage::ChildCommand(ChildCommand {
                    request_id,
                    child_session_id: child.clone(),
                    parent_session_id: primary.clone(),
                    body,
                }));
        }
        remote.bump();
        match tokio::time::timeout(COMMAND_TIMEOUT, answered).await {
            Ok(Ok(ChildCommandOutcome::Done { queued })) => Ok(queued),
            Ok(Ok(ChildCommandOutcome::Refused { reason, message })) => {
                Err(refused(reason, message))
            }
            Ok(Err(_)) => Err(unreachable()),
            Err(_) => {
                remote.lock().commands.remove(&request_id);
                Err(ToolError::host_busy(
                    RETRY_AFTER_SECS,
                    format!(
                        "the child's machine did not answer within {COMMAND_TIMEOUT:?}; retry \
                         in {RETRY_AFTER_SECS} seconds"
                    ),
                ))
            }
        }
    }

    /// Starts the child `spawn` asks for on this host; the answer, or `None` for a spawn sent
    /// again while its child is being started.
    async fn start_remote_child(&self, spawn: ChildSpawn) -> Option<ChildSpawnResult> {
        let child = spawn.child_session_id.clone();
        if !self.inner.remote.lock().starting.insert(child.clone()) {
            return None;
        }
        let outcome = match self.create_remote_child(&spawn).await {
            Ok(outcome) => outcome,
            Err((reason, message)) => {
                info!(child_session_id = %child, "refused a child from the hub: {message}");
                ChildSpawnOutcome::Refused { reason, message }
            }
        };
        self.inner.remote.lock().starting.remove(&child);
        Some(ChildSpawnResult {
            child_session_id: child,
            parent_session_id: spawn.parent_session_id,
            outcome,
        })
    }

    async fn create_remote_child(
        &self,
        spawn: &ChildSpawn,
    ) -> Result<ChildSpawnOutcome, (ChildRefusal, String)> {
        let not_allowed = |message: String| (ChildRefusal::NotAllowed, message);
        let internal = |err: anyhow::Error| not_allowed(format!("{err:#}"));
        let Some(host) = self.inner.remote.reach().0 else {
            return Err(not_allowed("this machine is not linked to a hub".into()));
        };
        let child = &spawn.child_session_id;
        if let Some(session) = self
            .inner
            .journal
            .session(child.clone())
            .await
            .map_err(internal)?
        {
            // Started already: the spawn was sent again.
            if session.parent.as_ref() != Some(&spawn.parent_session_id) {
                return Err(not_allowed(format!("session {child} exists already")));
            }
            return Ok(ChildSpawnOutcome::Created {
                host_id: host,
                branch: session.branch,
            });
        }
        let work = self
            .hub_work()
            .ok_or_else(|| not_allowed("the machine picked takes no work from a hub".into()))?;
        let by = work
            .runs_as()
            .ok_or_else(|| not_allowed("the machine picked has no owner to run it as".into()))?;
        let (repo, _) = self
            .resolve_repo(None, Some(spawn.project_id.clone()))
            .map_err(|err| not_allowed(err.message))?;
        let account_id = self
            .inner
            .available_account(&spawn.provider, None)
            .ok_or_else(|| {
                (
                    ChildRefusal::HostBusy {
                        retry_after_secs: RETRY_AFTER_SECS,
                    },
                    format!(
                        "the machine picked has no {} account with room now",
                        spawn.provider.as_str()
                    ),
                )
            })?;
        checkpoint::fetch_spawn(
            Path::new(&repo),
            &spawn.parent_session_id,
            child,
            &spawn.checkpoint,
            checkpoint::PUSH_TIMEOUT,
        )
        .await
        .map_err(|err| {
            not_allowed(format!(
                "cannot fetch the parent's work from `origin`: {err}"
            ))
        })?;
        let permission_mode = cap_permission(spawn.permission_ceiling, work.max_permission());
        let request = CreateRequest {
            repo,
            branch: None,
            account_id,
            model: spawn.model.clone().filter(|model| !model.is_empty()),
            permission_mode,
            parent: Some(spawn.parent_session_id.clone()),
            task: Some(spawn.task.clone()),
            failover_pin: None,
            chat: false,
            origin: None,
            remote: Some(RemoteSpawn {
                session_id: child.clone(),
                parent_host: spawn.parent_host.clone(),
                checkpoint: spawn.checkpoint.clone(),
            }),
            personal_agent: None,
            schedule_run: None,
        };
        let (_, branch) = self
            .create_session(Some(by), request)
            .await
            .map_err(|err| not_allowed(err.message))?;
        let message = AgentMessage {
            sender_session_id: spawn.parent_session_id.clone(),
            message_id: format!("spawn-{child}"),
            hop_count: spawn.hop_count,
            permission_ceiling: spawn.permission_ceiling,
        };
        self.deliver_agent_message(child, spawn.prompt.clone(), message)
            .await
            .map_err(|err| not_allowed(err.message))?;
        info!(
            child_session_id = %child,
            parent = %spawn.parent_session_id,
            parent_host = %spawn.parent_host,
            ?permission_mode,
            "started a child for a primary on another machine"
        );
        Ok(ChildSpawnOutcome::Created {
            host_id: host,
            branch,
        })
    }

    /// Runs `command` from a primary on another machine on its child here.
    async fn run_child_command(&self, command: ChildCommand) -> ChildCommandOutcome {
        match self.child_command(command).await {
            Ok(queued) => ChildCommandOutcome::Done { queued },
            Err(error) => {
                let (reason, message) = refusal(error);
                ChildCommandOutcome::Refused { reason, message }
            }
        }
    }

    async fn child_command(&self, command: ChildCommand) -> Result<bool, ToolError> {
        let ChildCommand {
            child_session_id: child,
            parent_session_id: primary,
            body,
            ..
        } = command;
        let session = self
            .inner
            .journal
            .session(child.clone())
            .await
            .map_err(|err| ToolError::new(ErrorCode::Internal, format!("{err:#}")))?
            .filter(|session| {
                session.parent.as_ref() == Some(&primary) && session.parent_host.is_some()
            })
            .ok_or_else(|| {
                ToolError::new(
                    ErrorCode::NotFound,
                    format!("{child} is not a child of {primary} on this machine"),
                )
            })?;
        let act = match body {
            ChildCommandBody::Send {
                text,
                hop_count,
                permission_ceiling,
            } => {
                // A finished child was archived; the follow-up brings it back on its branch.
                if session.status == SessionStatus::Archived {
                    self.send(child.clone(), None, actor::Request::Unarchive)
                        .await
                        .map_err(tool_error)?;
                }
                let message = AgentMessage {
                    sender_session_id: primary,
                    message_id: ulid::Ulid::generate().to_string(),
                    hop_count,
                    permission_ceiling,
                };
                let sent = self
                    .deliver_agent_message(&child, text, message)
                    .await
                    .map_err(tool_error)?;
                return Ok(sent.queued);
            }
            ChildCommandBody::AnswerQuestion {
                question_id,
                answer,
            } => PrimaryAct::Answer(AnswerInput::Question {
                child: child.clone(),
                question_id,
                answer,
            }),
            ChildCommandBody::DecideApproval {
                approval_id,
                decision,
            } => PrimaryAct::Answer(AnswerInput::Approval {
                child: child.clone(),
                approval_id,
                decision,
            }),
            ChildCommandBody::Escalate { request, note } => PrimaryAct::Escalate {
                request: task_request_ref(request),
                note,
            },
        };
        let (done, result) = oneshot::channel();
        let request = actor::Request::FromPrimary { primary, act, done };
        self.send(child, None, request).await.map_err(tool_error)?;
        result
            .await
            .map_err(|_| ToolError::new(ErrorCode::Internal, "the child session stopped"))??;
        Ok(false)
    }
}

impl RemoteChildren {
    fn set_status(&self, child: &SessionId, status: SessionStatus) {
        if let Some(known) = self.lock().children.get_mut(child) {
            known.status = status;
        }
    }
}

/// What `spawn` sends the hub besides what the primary's session says.
pub(super) struct RemoteSpawnRequest {
    pub(super) task: String,
    pub(super) prompt: String,
    pub(super) provider: Provider,
    pub(super) model: Option<String>,
    pub(super) permission_mode: PermissionMode,
    pub(super) hop_count: u32,
    pub(super) needs: Vec<Need>,
}

/// Whether a child in `status` after a turn ended works: a queued turn runs or waits for
/// room.
fn working(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::WaitingForCapacity
    )
}

/// A refusal from the hub or the child's host, as the tool reports it.
fn refused(reason: ChildRefusal, message: String) -> ToolError {
    match reason {
        ChildRefusal::NotAllowed => ToolError::new(ErrorCode::NotAllowed, message),
        ChildRefusal::HostBusy { retry_after_secs } => {
            ToolError::host_busy(retry_after_secs, message)
        }
        ChildRefusal::NotFound => ToolError::new(ErrorCode::NotFound, message),
        ChildRefusal::AlreadyResolved => ToolError::new(ErrorCode::AlreadyResolved, message),
    }
}

/// A tool's failure on the child's host, as the refusal the primary's host gets.
fn refusal(error: ToolError) -> (ChildRefusal, String) {
    let reason = match error.code {
        ErrorCode::NotFound | ErrorCode::NotYourChild => ChildRefusal::NotFound,
        ErrorCode::AlreadyResolved => ChildRefusal::AlreadyResolved,
        ErrorCode::HostBusy => ChildRefusal::HostBusy {
            retry_after_secs: error.retry_after_secs.unwrap_or(RETRY_AFTER_SECS),
        },
        _ => ChildRefusal::NotAllowed,
    };
    (reason, error.message)
}

/// A request for the primary as the hub carries it.
pub(super) fn child_request(request: &Request) -> ChildRequest {
    match request.clone() {
        Request::Question {
            question_id,
            text,
            choices,
            multi_select,
        } => ChildRequest::Question {
            question_id,
            text,
            choices,
            multi_select,
        },
        Request::Approval {
            approval_id,
            summary,
        } => ChildRequest::Approval {
            approval_id,
            summary,
        },
    }
}

/// A request by id as the hub carries it.
pub(super) fn child_request_ref(request: &RequestRef) -> ChildRequestRef {
    match request.clone() {
        RequestRef::Question(question_id) => ChildRequestRef::Question { question_id },
        RequestRef::Approval(approval_id) => ChildRequestRef::Approval { approval_id },
    }
}

fn task_request(request: ChildRequest) -> Request {
    match request {
        ChildRequest::Question {
            question_id,
            text,
            choices,
            multi_select,
        } => Request::Question {
            question_id,
            text,
            choices,
            multi_select,
        },
        ChildRequest::Approval {
            approval_id,
            summary,
        } => Request::Approval {
            approval_id,
            summary,
        },
    }
}

fn task_request_ref(request: ChildRequestRef) -> RequestRef {
    match request {
        ChildRequestRef::Question { question_id } => RequestRef::Question(question_id),
        ChildRequestRef::Approval { approval_id } => RequestRef::Approval(approval_id),
    }
}
