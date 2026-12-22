//! Tasks: a primary session runs child sessions through the task tools ([`herder_tasktools`]).
//!
//! A child is a full session on this host, in the primary's repository with its own worktree
//! and branch, created with the primary as its `parent`. It starts on the primary's account,
//! provider and failover pin, with the primary's model and permission mode unless `spawn` picks
//! others; a child on another provider uses the same account selection as a new session and,
//! unless `spawn` names a model, on that provider's default model; its permission mode may never exceed the primary's, and a child cannot spawn (a task
//! is one level deep). A primary may have any number of children. While the host admits no more turns for want of memory, load or
//! pressure ([`crate::resources::admission`]), `spawn` is refused as `host_busy` with a hint to
//! retry after [`RETRY_AFTER_SECS`]; while only the turn limit binds, the child is created and
//! its first turn waits for a slot. While `wait_for` blocks, the primary's turn lends its slot
//! to other turns, so its children can run. Every prompt the primary sends is journaled in the child with no `by`, since the agent sent it.
//!
//! When a child's turn ends, however it ended, the child journals `child_reported` in the
//! primary, with its final assistant message of the turn or a short failure status, and the
//! report joins the primary's queue in [`Tasks`]. `wait_for` takes events from that queue
//! oldest first, each once. The queue lives in memory: a daemon restart drops reports no
//! `wait_for` took, which stay in the primary's journal and in `status`.
//!
//! A child is done once it is idle with nothing queued and every pull request it has is merged,
//! at least one. A child that completes a turn done is archived right after its report is
//! journaled and before `wait_for` hears of it; an idle child is archived as soon as its last
//! pull request merges ([`crate::prs`]). Its worktree is removed days later, its branch kept. A
//! child without pull requests stays idle until archived by hand. A failed or interrupted turn,
//! and a primary, never archive a session. `send` to an archived child unarchives it before the
//! prompt.
//!
//! A child's question or approval request routed to the primary ([`super::routing`]) joins
//! the same queue, and stays in `status.open_questions` until it is answered, escalated, or
//! its turn ends; a request that leaves the primary before a `wait_for` took it leaves the
//! queue too. `answer` and `escalate` go to the child's actor, which settles them in order
//! with any user's answer.
//!
//! A `spawn` with `needs` this machine does not meet places the child on another machine
//! through the hub ([`super::remote_children`]); every task tool works on such a child, and
//! its reports and requests join the same queue.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use herder_protocol::{
    AccountId, ChildCommandBody, CommandResult, ErrorInfo, Event, EventBody, PermissionMode,
    Provider, SecretError, SecretErrorCode, SecretRef, SessionId, SessionStatus, UserId,
};
use herder_store::Session;
use herder_tasktools::{
    AnswerInput, AnswerOutput, CallToolResult, ChildStatus, CommandInput, ErrorCode, EscalateInput,
    EscalateOutput, Kind, OverviewInput, OverviewOutput, Request, RequestRef, SecretEntry,
    SecretsInput, SecretsOutput, SendInput, SendOutput, SendSessionInput, SendSessionOutput,
    SpawnInput, SpawnOutput, StatusInput, StatusOutput, ToolCall, ToolError, WaitForInput,
    WaitForOutput,
};
use serde::Serialize;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::actor::{self, PrimaryAct};
use super::remote_children::{self, RemoteSpawnRequest};
use super::{CreateRequest, Inner, SessionManager};
use crate::hub::schedules::cap_permission;
use crate::mcp::{Brief, BriefFuture, Control, SecretsFuture, ToolFuture, ToolHandler};
use crate::resources::admission::RETRY_AFTER_SECS;

/// What every primary session waits for: its children's reports, and which children are
/// working.
pub(crate) struct Tasks {
    state: Mutex<State>,
    /// Bumped on every change, waking every `wait_for` to look again.
    changed: watch::Sender<()>,
}

#[derive(Default)]
struct State {
    /// Each child with a turn running or a prompt queued, with its primary.
    working: HashMap<SessionId, SessionId>,
    /// Each primary's events no `wait_for` returned yet, oldest first, with the child each is
    /// from: reports, and requests routed to the primary.
    events: HashMap<SessionId, VecDeque<(SessionId, WaitForOutput)>>,
    /// Each child's requests waiting for its primary's answer, oldest first, with the ids the
    /// primary sees.
    open: HashMap<SessionId, Vec<Request>>,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: watch::Sender::new(()),
        }
    }
}

impl Tasks {
    /// Whether `child` of `primary` has a turn running or a prompt queued.
    pub(super) fn set_working(&self, primary: &SessionId, child: &SessionId, working: bool) {
        let mut state = self.lock();
        let changed = if working {
            state
                .working
                .insert(child.clone(), primary.clone())
                .is_none()
        } else {
            state.working.remove(child).is_some()
        };
        drop(state);
        if changed {
            self.changed.send_modify(|()| {});
        }
    }

    /// `child` finished a turn: `output` waits for `primary`'s `wait_for`, and `working` says
    /// whether the child goes on with a queued prompt.
    pub(super) fn report(
        &self,
        primary: &SessionId,
        child: &SessionId,
        output: WaitForOutput,
        working: bool,
    ) {
        let mut state = self.lock();
        state
            .events
            .entry(primary.clone())
            .or_default()
            .push_back((child.clone(), output));
        if working {
            state.working.insert(child.clone(), primary.clone());
        } else {
            state.working.remove(child);
        }
        drop(state);
        self.changed.send_modify(|()| {});
    }

    /// `request` of `child` now waits for `primary`'s answer: through `wait_for` and `status`.
    pub(super) fn route(&self, primary: &SessionId, child: &SessionId, request: &Request) {
        let request = request.clone();
        let mut state = self.lock();
        state
            .open
            .entry(child.clone())
            .or_default()
            .push(request.clone());
        let output = WaitForOutput::Request {
            child: child.clone(),
            request,
        };
        state
            .events
            .entry(primary.clone())
            .or_default()
            .push_back((child.clone(), output));
        drop(state);
        self.changed.send_modify(|()| {});
    }

    /// `request` of `child` no longer waits for `primary`: it was answered or escalated, or its
    /// turn ended. A `wait_for` that has not returned it yet never will.
    pub(super) fn withdraw(&self, primary: &SessionId, child: &SessionId, request: &RequestRef) {
        let matches = |open: &Request| match (open, request) {
            (Request::Question { question_id, .. }, RequestRef::Question(id)) => question_id == id,
            (Request::Approval { approval_id, .. }, RequestRef::Approval(id)) => approval_id == id,
            _ => false,
        };
        let mut state = self.lock();
        if let Some(open) = state.open.get_mut(child) {
            open.retain(|open| !matches(open));
        }
        if let Some(events) = state.events.get_mut(primary) {
            events.retain(|(_, event)| {
                !matches!(event, WaitForOutput::Request { child: from, request }
                    if from == child && matches(request))
            });
        }
    }

    /// `child`'s requests waiting for its primary's answer, oldest first.
    pub(super) fn open(&self, child: &SessionId) -> Vec<Request> {
        self.lock().open.get(child).cloned().unwrap_or_default()
    }

    /// The oldest event of `primary`'s, from `child` when given, that no earlier call
    /// returned; waits up to `timeout` for one while an awaited child works.
    async fn wait(
        &self,
        primary: &SessionId,
        child: Option<&SessionId>,
        timeout: Duration,
    ) -> WaitForOutput {
        let deadline = Instant::now() + timeout;
        // Subscribed before looking, so a change after the look wakes the wait.
        let mut changed = self.changed.subscribe();
        loop {
            {
                let mut state = self.lock();
                if let Some(output) = state.take(primary, child) {
                    return output;
                }
                if !state.busy(primary, child) {
                    return WaitForOutput::Idle;
                }
            }
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => return WaitForOutput::Timeout,
                changed = changed.changed() => {
                    // The sender lives as long as `self`.
                    if changed.is_err() {
                        return WaitForOutput::Idle;
                    }
                }
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is valid after any panic: every update is a single insert or remove.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn take(&mut self, primary: &SessionId, child: Option<&SessionId>) -> Option<WaitForOutput> {
        let events = self.events.get_mut(primary)?;
        let at = events
            .iter()
            .position(|(from, _)| child.is_none_or(|child| child == from))?;
        events.remove(at).map(|(_, output)| output)
    }

    fn busy(&self, primary: &SessionId, child: Option<&SessionId>) -> bool {
        match child {
            Some(child) => self.working.contains_key(child),
            None => self.working.values().any(|parent| parent == primary),
        }
    }
}

/// The task tools, run by the session manager.
pub(crate) struct TaskTools {
    /// Weak, since the manager owns the MCP server that owns this.
    pub(super) inner: Weak<Inner>,
}

impl ToolHandler for TaskTools {
    fn call(&self, caller: SessionId, call: ToolCall) -> ToolFuture {
        let inner = self.inner.upgrade();
        Box::pin(async move {
            let Some(inner) = inner else {
                return ToolError::new(ErrorCode::Internal, "the daemon is shutting down").into();
            };
            let manager = SessionManager { inner };
            let result = match call {
                ToolCall::Spawn(input) => success(manager.spawn(caller, input).await),
                ToolCall::Send(input) => success(manager.send_child(caller, input).await),
                ToolCall::SendSession(input) => success(manager.send_session(caller, input).await),
                ToolCall::Status(input) => success(manager.child_status(caller, input).await),
                ToolCall::WaitFor(input) => {
                    // The caller's turn uses no CPU while it waits for its children: its slot
                    // goes to them meanwhile.
                    let parked = manager.inner.admission.get().and_then(|a| a.park(&caller));
                    let output = manager.wait_for(caller, input).await;
                    drop(parked);
                    success(output)
                }
                ToolCall::Answer(input) => success(manager.answer(caller, input).await),
                ToolCall::Escalate(input) => success(manager.escalate(caller, input).await),
                ToolCall::Publish(input) => success(manager.publish(caller, input).await),
                ToolCall::Overview(OverviewInput {}) => success(manager.overview(caller).await),
                ToolCall::Command(input) => success(manager.command(caller, input).await),
                ToolCall::Secrets(SecretsInput {}) => success(manager.list_secrets().await),
                ToolCall::StoreSecret(input) => success(manager.store_secret(caller, input).await),
                ToolCall::RequestSecret(input) => {
                    success(manager.request_secret(caller, input).await)
                }
                ToolCall::Schedule(input) => success(manager.schedule(caller, input).await),
                ToolCall::Remember(input) => success(manager.remember(caller, input).await),
                ToolCall::Forget(input) => success(manager.forget(caller, input).await),
                ToolCall::Ledger(input) => success(manager.ledger(caller, input).await),
                ToolCall::Memory(input) => success(manager.memory(caller, input).await),
                ToolCall::SearchHistory(input) => {
                    success(manager.search_history(caller, input).await)
                }
                ToolCall::StartSession(input) => {
                    success(manager.start_session(caller, input).await)
                }
                ToolCall::Promote(input) => success(manager.promote(caller, input).await),
            };
            result.unwrap_or_else(CallToolResult::from)
        })
    }

    fn brief(&self, caller: SessionId) -> BriefFuture {
        let inner = self.inner.upgrade();
        Box::pin(async move {
            let manager = SessionManager { inner: inner? };
            if let Some(text) = manager.bot_brief(&caller).await {
                return Some(Brief {
                    kind: Kind::Bot,
                    text,
                });
            }
            let text = manager.agent_brief(&caller).await?;
            Some(Brief {
                kind: Kind::PersonalAgent,
                text,
            })
        })
    }

    fn fetch_secrets(&self, caller: SessionId, secrets: Vec<SecretRef>) -> SecretsFuture {
        let inner = self.inner.upgrade();
        Box::pin(async move {
            let secrets_of_host = inner
                .as_ref()
                .and_then(|inner| inner.secrets.get().cloned());
            match secrets_of_host {
                Some(host) => host.fetch(&caller, &secrets).await,
                None => Err(no_hub()),
            }
        })
    }
}

/// Why a session of a host without secrets gets none.
pub(super) fn no_hub() -> SecretError {
    SecretError {
        code: SecretErrorCode::NoHub,
        message:
            "this host is not linked to a hub with Secrets on, so it has no secrets; an owner \
         links it to one in the herder app, on the machine's page under Secrets"
                .into(),
        secret: None,
        candidates: Vec::new(),
    }
}

/// Who sent the latest prompt in `events` that a person sent. A fork's history before its
/// `session_forked` was prompted on another host, `by` that host's users, none of them this
/// daemon's: the fork stands for the user who forked it until someone prompts it here. A
/// promoted helper's prompts before its `session_promoted` came from its agent, for no one: it
/// stands for the user who promoted it.
fn prompter(events: &[Event]) -> Option<UserId> {
    for event in events.iter().rev() {
        match &event.body {
            EventBody::ItemAdded { item }
                if matches!(item.body, herder_protocol::ItemBody::UserMessage { .. })
                    && event.by.is_some() =>
            {
                return event.by.clone();
            }
            EventBody::SessionForked { .. } | EventBody::SessionPromoted { .. } => {
                return event.by.clone();
            }
            _ => {}
        }
    }
    None
}

fn success<T: Serialize>(output: Result<T, ToolError>) -> Result<CallToolResult, ToolError> {
    CallToolResult::success(&output?).map_err(|err| tool_internal(err.to_string()))
}

pub(super) fn tool_internal(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::Internal, message)
}

/// A session command's failure as a tool error.
pub(super) fn tool_error(error: ErrorInfo) -> ToolError {
    use herder_protocol::ErrorCode as Command;
    let code = match error.code {
        Command::NotFound => ErrorCode::NotFound,
        Command::BadRequest
        | Command::Conflict
        | Command::Unsupported
        | Command::Forbidden
        | Command::ReadOnly => ErrorCode::NotAllowed,
        _ => ErrorCode::Internal,
    };
    ToolError::new(code, error.message)
}

/// `path` as one shell word: as it is when it needs no quoting, otherwise single-quoted.
fn shell_word(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c));
    if plain {
        path.into_owned()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// Permission modes from least to most allowed.
pub(super) fn rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::ReadOnly => 0,
        PermissionMode::Ask => 1,
        PermissionMode::AutoEdit => 2,
        PermissionMode::FullAccess => 3,
    }
}

impl SessionManager {
    /// `overview`: the daemon as its apps see it.
    async fn overview(&self, caller: SessionId) -> Result<OverviewOutput, ToolError> {
        let overview = self.control()?.overview().await.map_err(tool_error)?;
        let (machines, machines_unavailable) = self.hub_machines(&caller).await;
        Ok(OverviewOutput {
            you: caller,
            sessions: overview.sessions,
            projects: overview.projects,
            accounts: overview.accounts,
            machines,
            machines_unavailable,
        })
    }

    /// `command`: runs a herder command as the user `caller` acts for.
    async fn command(
        &self,
        caller: SessionId,
        input: CommandInput,
    ) -> Result<CommandResult, ToolError> {
        if let Some(answered) = self.answer_hub_session(&caller, &input.command).await {
            return answered;
        }
        let control = self.control()?;
        let user_id = self.acts_for(caller.clone()).await?;
        control
            .command(caller, user_id, input.command)
            .await
            .map_err(tool_error)
    }

    /// `secrets`: the secrets this host's hub grants it, never their values.
    async fn list_secrets(&self) -> Result<SecretsOutput, ToolError> {
        let unavailable = |message: String| ToolError::new(ErrorCode::Unavailable, message);
        let secrets = self.inner.secrets.get().ok_or_else(|| {
            unavailable(
                "this host is not linked to a hub with Secrets on, so it has no secrets; an owner \
         links it to one in the herder app, on the machine's page under Secrets"
                    .into(),
            )
        })?;
        let listed = secrets
            .list()
            .await
            .map_err(|error| unavailable(error.message))?;
        let mut sets_of: HashMap<&str, usize> = HashMap::new();
        for secret in &listed {
            *sets_of.entry(secret.name.as_str()).or_default() += 1;
        }
        let secrets = listed
            .iter()
            .map(|secret| SecretEntry {
                secret: SecretRef {
                    set: (sets_of[secret.name.as_str()] > 1).then(|| secret.set.clone()),
                    name: secret.name.clone(),
                },
                name: secret.name.clone(),
                set: secret.set.clone(),
                description: secret.description.clone(),
            })
            .collect();
        let herder = self
            .inner
            .mcp
            .get()
            .map_or_else(|| "herder".to_owned(), |mcp| shell_word(mcp.herder()));
        Ok(SecretsOutput {
            secrets,
            run: format!("{herder} secret run"),
        })
    }

    pub(super) fn control(&self) -> Result<Arc<dyn Control>, ToolError> {
        self.inner.control.get().cloned().ok_or_else(|| {
            ToolError::new(
                ErrorCode::NotAllowed,
                "this daemon is not driven by its agents",
            )
        })
    }

    /// The user who sent the latest prompt of `session`, or for a child its primary's, that
    /// a person sent: the prompt behind the current turn, as agents' messages and the daemon's
    /// follow-ups prompt for no one. An agent acts for them; see [`prompter`].
    pub(super) async fn acts_for(&self, mut session: SessionId) -> Result<UserId, ToolError> {
        loop {
            let events = self
                .inner
                .journal
                .all(session.clone())
                .await
                .map_err(|err| tool_internal(format!("{err:#}")))?;
            let Some(created) = events.first() else {
                return Err(tool_internal(format!("session {session} does not exist")));
            };
            let promoted = events
                .iter()
                .any(|event| matches!(event.body, EventBody::SessionPromoted { .. }));
            if let EventBody::SessionCreated {
                parent: Some(parent),
                parent_host: None,
                ..
            } = &created.body
                && !promoted
            {
                session = parent.clone();
                continue;
            }
            return prompter(&events).ok_or_else(|| {
                ToolError::new(
                    ErrorCode::NotAllowed,
                    "no user of this daemon prompted your session, so it runs no herder commands",
                )
            });
        }
    }

    /// Pick the other provider's account as a new session would, or explain why none is available.
    fn account_of(&self, provider: &Provider) -> Result<AccountId, ToolError> {
        if let Some(account_id) = self.inner.available_account(provider, None) {
            return Ok(account_id);
        }
        let accounts = self.inner.accounts_lock();
        let mut candidates = accounts
            .iter()
            .filter(|(_, account)| account.provider == *provider)
            .peekable();
        let reason = if candidates.peek().is_none() {
            "there is no account on this host"
        } else if candidates.all(|(id, _)| self.inner.limits.needs_login(id).is_some()) {
            "all accounts need sign-in"
        } else {
            "no account is currently available"
        };
        Err(ToolError::new(
            ErrorCode::NotAllowed,
            format!(
                "{}: {reason}; omit `provider` or choose an available provider",
                provider.as_str()
            ),
        ))
    }

    async fn spawn(&self, caller: SessionId, input: SpawnInput) -> Result<SpawnOutput, ToolError> {
        let primary = self.caller(&caller).await?;
        // Refuse before creating a child if automated relay depth is exhausted.
        let relayed = self
            .agent_message(&caller, String::new())
            .await
            .map_err(tool_error)?;
        if primary.parent.is_some() {
            return Err(ToolError::new(
                ErrorCode::DepthExceeded,
                "you are a child session, and children cannot spawn children; do the work \
                 yourself or report back to your primary session",
            ));
        }
        // A personal agent's helper works on a project of its own; any other child in its
        // primary's repository.
        let project = match (&primary.personal_agent, input.project_id.clone()) {
            (Some(_), Some(project_id)) => Some(
                self.resolve_repo(None, Some(project_id))
                    .map_err(tool_error)?,
            ),
            (Some(_), None) => {
                return Err(ToolError::new(
                    ErrorCode::InvalidArguments,
                    "a helper works on a project: pass its `project_id`, as `overview` lists \
                     them",
                ));
            }
            (None, Some(_)) => {
                return Err(ToolError::new(
                    ErrorCode::InvalidArguments,
                    "only a personal agent names a child's `project_id`: your children work in \
                     your repository",
                ));
            }
            (None, None) => None,
        };
        let authority = self.authority(&primary);
        let default_mode = match &project {
            Some((_, project)) => cap_permission(
                project
                    .as_ref()
                    .and_then(|project| project.default_permission_mode)
                    .unwrap_or(PermissionMode::Ask),
                authority,
            ),
            None => primary.permission_mode,
        };
        let permission_mode = input.permission_mode.unwrap_or(default_mode);
        if rank(permission_mode) > rank(authority) {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                format!(
                    "a child's permission mode may not exceed yours ({}); pass {} or lower, or \
                     omit it",
                    mode_name(authority),
                    mode_name(authority)
                ),
            ));
        }
        if project.is_some() && !self.meets(&input.needs) {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                "a helper runs on this machine, which lacks what it needs; start work that \
                 needs another machine with `start_session`",
            ));
        }
        // A machine that has what the child needs takes it: this one, or one the hub picks.
        if !self.meets(&input.needs) {
            let provider = input.provider.unwrap_or_else(|| primary.provider.clone());
            let model = match input.model {
                Some(model) => Some(model),
                None if provider == primary.provider => Some(primary.model.clone()),
                None => None,
            };
            let spawn = RemoteSpawnRequest {
                task: input.task,
                prompt: input.prompt,
                provider,
                model: model.filter(|model| !model.is_empty()),
                permission_mode,
                hop_count: relayed.hop_count,
                needs: input.needs,
            };
            return self.spawn_remote(&primary, spawn).await;
        }
        // On the primary's provider the child keeps its account and model.
        let other_provider = input
            .provider
            .as_ref()
            .filter(|provider| **provider != primary.provider);
        let account_id = match other_provider {
            None => primary.account_id.clone(),
            Some(provider) => self.account_of(provider)?,
        };
        // Admission, after every check on the arguments and before anything is created: the
        // host's capacity.
        let settings = self
            .inner
            .journal
            .settings(caller.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?;
        if let Some(admission) = self.inner.admission.get()
            && let Some(constraint) = admission.host_constraint()
        {
            return Err(ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "this machine has no room for another agent now: {}. Keep working or call \
                     wait_for, then retry in {RETRY_AFTER_SECS} seconds",
                    admission.explain(constraint)
                ),
            ));
        }
        let model = match (input.model, other_provider) {
            (Some(model), _) => model,
            (None, None) => primary.model.clone(),
            (None, Some(_)) => String::new(),
        };
        let request = CreateRequest {
            repo: project
                .as_ref()
                .map_or_else(|| primary.repo.clone(), |(repo, _)| repo.clone()),
            branch: None,
            account_id,
            model: Some(model).filter(|model| !model.is_empty()),
            permission_mode,
            parent: Some(caller.clone()),
            task: Some(input.task.clone()),
            // The task fails over, or stays put, as one.
            failover_pin: settings.failover_pin,
            // A chat's child chats too, in a folder of its own; a personal agent's helper
            // works on its project.
            chat: primary.chat && project.is_none(),
            // Its primary's origin tells which bot started the task.
            origin: None,
            remote: None,
            personal_agent: None,
            schedule_run: None,
        };
        let (child, branch) = self
            .create_session(None, request)
            .await
            .map_err(tool_error)?;
        let body = EventBody::ChildSpawned {
            child_session_id: child.clone(),
            host_id: None,
            task: input.task,
        };
        self.inner
            .journal
            .record(caller, None, body)
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?;
        self.prompt(&child, input.prompt)
            .await
            .map_err(tool_error)?;
        Ok(SpawnOutput { child, branch })
    }

    /// Authenticate provenance from the session journal, not tool arguments. Provider echoes
    /// have no user author or daemon provenance and cannot reset relay depth.
    pub(super) async fn agent_message(
        &self,
        caller: &SessionId,
        message_id: String,
    ) -> Result<herder_protocol::AgentMessage, ErrorInfo> {
        let events = self
            .inner
            .journal
            .all(caller.clone())
            .await
            .map_err(super::internal)?;
        let source = self
            .inner
            .journal
            .session(caller.clone())
            .await
            .map_err(super::internal)?
            .ok_or_else(|| {
                super::error(
                    herder_protocol::ErrorCode::NotFound,
                    "sender does not exist",
                )
            })?;
        let context = events
            .iter()
            .rev()
            .find_map(|event| {
                if let EventBody::ItemAdded { item } = &event.body
                    && item.parent_call_id.is_none()
                    && matches!(item.body, herder_protocol::ItemBody::UserMessage { .. })
                    && (event.by.is_some() || item.agent_message.is_some())
                {
                    Some(
                        item.agent_message
                            .as_ref()
                            .map(|message| (message.hop_count, message.permission_ceiling)),
                    )
                } else {
                    None
                }
            })
            .flatten();
        let authority = self.authority(&source);
        let (hops, inherited) = context.unwrap_or((0, authority));
        let permission_ceiling = if rank(inherited) < rank(authority) {
            inherited
        } else {
            authority
        };
        if hops >= 8 {
            return Err(super::error(
                herder_protocol::ErrorCode::Forbidden,
                "agent message relay limit reached; wait for a human prompt",
            ));
        }
        Ok(herder_protocol::AgentMessage {
            sender_session_id: caller.clone(),
            message_id,
            hop_count: hops + 1,
            permission_ceiling,
        })
    }

    async fn send_session(
        &self,
        caller: SessionId,
        input: SendSessionInput,
    ) -> Result<SendSessionOutput, ToolError> {
        if caller == input.session_id {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                "cannot send a message to yourself",
            ));
        }
        if input.text.trim().is_empty()
            || input.text.len() > 64 * 1024
            || input.message_id.is_empty()
            || input.message_id.len() > 128
        {
            return Err(ToolError::new(
                ErrorCode::InvalidArguments,
                "text must be nonempty and at most 64 KiB; message_id must be 1–128 bytes",
            ));
        }
        let source = self.caller(&caller).await?;
        if matches!(
            source.status,
            SessionStatus::Archived | SessionStatus::Moved
        ) {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                "the sending session is read-only",
            ));
        }
        let message = self
            .agent_message(&caller, input.message_id)
            .await
            .map_err(tool_error)?;
        // A session this host does not have may be on another machine of its hub.
        let target = self
            .inner
            .journal
            .session(input.session_id.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?;
        // A personal agent orders the top of each tree: another session's child gets orders
        // from its parent only. The hub checks a child on another machine.
        if source.personal_agent.is_some()
            && let Some(parent) = target.as_ref().and_then(|target| target.parent.as_ref())
            && *parent != caller
        {
            return Err(ToolError::new(
                ErrorCode::NotAllowed,
                format!(
                    "session {} is a child of session {parent}, which runs it: message the \
                     parent instead",
                    input.session_id
                ),
            ));
        }
        let here = target.is_some();
        if !here
            && let Some(sent) = self
                .send_hub_session(
                    &caller,
                    &input.session_id,
                    input.text.clone(),
                    message.clone(),
                )
                .await
        {
            return sent;
        }
        self.deliver_agent_message(&input.session_id, input.text, message)
            .await
            .map_err(tool_error)
    }

    async fn send_child(
        &self,
        caller: SessionId,
        input: SendInput,
    ) -> Result<SendOutput, ToolError> {
        let child = match self.child_anywhere(&caller, &input.child).await? {
            Child::Here(child) => *child,
            Child::Remote => {
                let relayed = self
                    .agent_message(&caller, String::new())
                    .await
                    .map_err(tool_error)?;
                let body = ChildCommandBody::Send {
                    text: input.text,
                    hop_count: relayed.hop_count,
                    permission_ceiling: relayed.permission_ceiling,
                };
                let queued = self.command_remote(&caller, &input.child, body).await?;
                return Ok(SendOutput { queued });
            }
        };
        // A finished child was archived; the follow-up brings it back on its branch.
        if child.status == SessionStatus::Archived {
            self.send(input.child.clone(), None, actor::Request::Unarchive)
                .await
                .map_err(tool_error)?;
        }
        let queued = self
            .prompt(&input.child, input.text)
            .await
            .map_err(tool_error)?;
        Ok(SendOutput { queued })
    }

    async fn child_status(
        &self,
        caller: SessionId,
        input: StatusInput,
    ) -> Result<StatusOutput, ToolError> {
        let journal = &self.inner.journal;
        let mut children = journal
            .children(caller.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?;
        if let Some(wanted) = &input.children {
            for id in wanted {
                if !children.iter().any(|child| child.session_id == *id) {
                    self.child_anywhere(&caller, id).await?;
                }
            }
            children.retain(|child| wanted.contains(&child.session_id));
        }
        let mut reports = HashMap::new();
        for event in journal
            .all(caller.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?
        {
            if let EventBody::ChildReported {
                child_session_id,
                summary,
                ..
            } = event.body
            {
                reports.insert(child_session_id, summary);
            }
        }
        let mut children: Vec<ChildStatus> = children
            .into_iter()
            .map(|child| ChildStatus {
                last_report: reports.remove(&child.session_id),
                open_questions: self.inner.tasks.open(&child.session_id),
                task: child.task.unwrap_or_default(),
                child: child.session_id,
                branch: child.branch,
                status: child.status,
            })
            .collect();
        // Children on other machines, as last known.
        let mut remote = self.remote_status(&caller, &mut reports).await?;
        if let Some(wanted) = &input.children {
            remote.retain(|child| wanted.contains(&child.child));
        }
        children.extend(remote);
        // Session ids are ULIDs: oldest first.
        children.sort_by(|a, b| a.child.as_str().cmp(b.child.as_str()));
        Ok(StatusOutput { children })
    }

    async fn wait_for(
        &self,
        caller: SessionId,
        input: WaitForInput,
    ) -> Result<WaitForOutput, ToolError> {
        if !(1..=600).contains(&input.timeout_secs) {
            return Err(ToolError::new(
                ErrorCode::InvalidArguments,
                "`timeout_secs` must be from 1 to 600",
            ));
        }
        if let Some(child) = &input.child {
            self.child_anywhere(&caller, child).await?;
        }
        let timeout = Duration::from_secs(input.timeout_secs.into());
        Ok(self
            .inner
            .tasks
            .wait(&caller, input.child.as_ref(), timeout)
            .await)
    }

    async fn answer(
        &self,
        caller: SessionId,
        input: AnswerInput,
    ) -> Result<AnswerOutput, ToolError> {
        let child = match &input {
            AnswerInput::Question { child, .. } | AnswerInput::Approval { child, .. } => {
                child.clone()
            }
        };
        self.act(caller, child, PrimaryAct::Answer(input)).await?;
        Ok(AnswerOutput {})
    }

    async fn escalate(
        &self,
        caller: SessionId,
        input: EscalateInput,
    ) -> Result<EscalateOutput, ToolError> {
        let EscalateInput {
            child,
            request,
            note,
        } = input;
        let note = note.filter(|note| !note.trim().is_empty());
        self.act(caller, child, PrimaryAct::Escalate { request, note })
            .await?;
        Ok(EscalateOutput {})
    }

    /// Has `child`, when it is one of `caller`'s children, apply `act` from `caller`.
    async fn act(
        &self,
        caller: SessionId,
        child: SessionId,
        act: PrimaryAct,
    ) -> Result<(), ToolError> {
        if let Child::Remote = self.child_anywhere(&caller, &child).await? {
            let body = match act {
                PrimaryAct::Answer(AnswerInput::Question {
                    question_id,
                    answer,
                    ..
                }) => ChildCommandBody::AnswerQuestion {
                    question_id,
                    answer,
                },
                PrimaryAct::Answer(AnswerInput::Approval {
                    approval_id,
                    decision,
                    ..
                }) => ChildCommandBody::DecideApproval {
                    approval_id,
                    decision,
                },
                PrimaryAct::Escalate { request, note } => ChildCommandBody::Escalate {
                    request: remote_children::child_request_ref(&request),
                    note,
                },
            };
            return self.command_remote(&caller, &child, body).await.map(drop);
        }
        let (done, result) = oneshot::channel();
        let request = actor::Request::FromPrimary {
            primary: caller,
            act,
            done,
        };
        self.send(child, None, request).await.map_err(tool_error)?;
        result
            .await
            .map_err(|_| tool_internal("the child session stopped"))?
    }

    /// The calling session; it holds a token, so it exists.
    pub(super) async fn caller(&self, caller: &SessionId) -> Result<Session, ToolError> {
        self.inner
            .journal
            .session(caller.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?
            .ok_or_else(|| tool_internal(format!("the calling session {caller} does not exist")))
    }

    /// `child`, when it is one of `caller`'s children, here or on another machine.
    async fn child_anywhere(
        &self,
        caller: &SessionId,
        child: &SessionId,
    ) -> Result<Child, ToolError> {
        match self.child(caller, child).await {
            Err(error) if error.code == ErrorCode::NotFound => {
                let remote = self
                    .remote_child(caller, child)
                    .await
                    .map_err(|err| tool_internal(format!("{err:#}")))?;
                remote.map(|_| Child::Remote).ok_or(error)
            }
            found => found.map(|session| Child::Here(Box::new(session))),
        }
    }

    /// `child`, when it is one of `caller`'s children.
    pub(super) async fn child(
        &self,
        caller: &SessionId,
        child: &SessionId,
    ) -> Result<Session, ToolError> {
        let session = self
            .inner
            .journal
            .session(child.clone())
            .await
            .map_err(|err| tool_internal(format!("{err:#}")))?
            .ok_or_else(|| {
                ToolError::new(
                    ErrorCode::NotFound,
                    format!("session {child} does not exist"),
                )
            })?;
        if session.parent.as_ref() != Some(caller) {
            return Err(ToolError::new(
                ErrorCode::NotYourChild,
                format!("session {child} is not one of your children"),
            ));
        }
        Ok(session)
    }
}

/// One of a primary's children.
enum Child {
    /// A session of this host.
    Here(Box<Session>),
    /// A session of another machine.
    Remote,
}

fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "read_only",
        PermissionMode::Ask => "ask",
        PermissionMode::AutoEdit => "auto_edit",
        PermissionMode::FullAccess => "full_access",
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{HostId, Item, ItemBody, ItemId, TurnId};

    use super::*;

    fn event(by: Option<&str>, body: EventBody) -> Event {
        Event {
            session_id: SessionId::new("fork"),
            seq: 1,
            at: "2026-10-28T14:33:56Z".parse().unwrap(),
            by: by.map(UserId::new),
            body,
        }
    }

    fn prompt(by: Option<&str>) -> Event {
        let item = Item {
            agent_message: None,
            follow_up: None,
            parent_call_id: None,
            id: ItemId::new("item"),
            turn_id: TurnId::new("turn"),
            body: ItemBody::UserMessage {
                text: "Go.".into(),
                attachments: Vec::new(),
            },
        };
        event(by, EventBody::ItemAdded { item })
    }

    fn forked(by: Option<&str>) -> Event {
        let body = EventBody::SessionForked {
            from_session: SessionId::new("original"),
            from_host: HostId::new("host-a"),
        };
        event(by, body)
    }

    #[test]
    fn a_fork_acts_for_who_forked_it_not_for_who_prompted_its_original() {
        // The original was prompted on host A by A's user; this host's user forked it.
        let mut events = vec![prompt(Some("a-user")), forked(Some("b-user"))];
        assert_eq!(prompter(&events), Some(UserId::new("b-user")));

        // An agent's message or a follow-up prompts for no one.
        events.push(prompt(None));
        assert_eq!(prompter(&events), Some(UserId::new("b-user")));

        // Someone prompts the fork here: it acts for them.
        events.push(prompt(Some("carol")));
        assert_eq!(prompter(&events), Some(UserId::new("carol")));

        // A fork nobody here asked for acts for no one, not for A's user.
        assert_eq!(prompter(&[prompt(Some("a-user")), forked(None)]), None);
        assert_eq!(
            prompter(&[prompt(Some("alice"))]),
            Some(UserId::new("alice"))
        );
    }
}
