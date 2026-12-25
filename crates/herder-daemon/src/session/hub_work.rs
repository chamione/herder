//! Work the hub hands this host: runs of the hub's scheduled jobs
//! (`docs/specs/scheduled-jobs.md`) and of tracker tasks (`docs/specs/trackers.md`). The host
//! tells the hub what it is and has (its facts), takes the runs it is offered, which the hub
//! sends only to machines marked 24/7, and runs each in a new session on a fresh worktree of
//! the project, as the person the run acts for, else as its first owner, in the
//! permission mode the hub asks capped by `[hub_work] max_permission`. It holds a lease on
//! each run it takes, which its hub connection renews, and reports the run's session started,
//! then done or failed.
//!
//! While a run's session works, its worktree is pushed to `origin` every [`CHECKPOINT_EVERY`]
//! as the run's checkpoint ([`checkpoint::push_run`]). A run the hub offers with a checkpoint
//! is a takeover: another host started it and lost it, and its session starts from that
//! checkpoint, told to carry on.
//!
//! A run is never worked on by two hosts at once. A host stops a run's session (archives it)
//! when the hub withdraws the run, and on its own once its lease is about to run out
//! unrenewed ([`FENCE_MARGIN`] before the hub's), as when it slept or lost its connection, so
//! by the time the hub hands the run to another host this one has stopped. When every account
//! of the run's provider here hit its limit, after reactive failover, the host pushes the
//! checkpoint, stops the session and releases the run (`no_account`) for another host.
//!
//! The runs are kept in memory only: a restart closes the turns it cut short, and the run, its
//! lease unrenewed, goes to another host.
//!
//! Owners mark the machine 24/7 and change the permission cap from a client (`set_hub_work`). The change is written to
//! the config file's `[hub_work]` table and applies at once: the host's facts change, and its
//! hub connection sends them straight away, so the hub offers work by them. A run the host
//! holds already carries on.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use herder_protocol::{
    Account, AccountHeadroom, CommandBody, CommandResult, ErrorClass, ErrorCode, ErrorInfo,
    EventBody, HostFacts, HostMessage, HubWorkSettings, ItemBody, Need, PermissionMode, PersonId,
    PlacedSessionOutcome, PlacedSessionResult, PlacedSessionStart, PlacementId, Provider,
    ReleaseReason, Role, RunId, RunOffer, RunUpdate, SessionId, SessionStatus, Timestamp, UserId,
};
use jiff::SignedDuration;
use tokio::sync::watch;
use tracing::{info, warn};

use super::SessionManager;
use crate::auth::Auth;
use crate::config::HubWorkConfig;
use crate::hub::schedules::{Clock, LEASE, cap_permission};
use crate::worktree::{self, checkpoint};

/// How often the work of each run's session is pushed to `origin` as its checkpoint, when it
/// changed.
pub const CHECKPOINT_EVERY: Duration = Duration::from_secs(60);

/// How long before the hub's lease runs out a host stops a run it could not renew.
pub const FENCE_MARGIN: SignedDuration = SignedDuration::from_secs(30);

/// How often a host looks for runs whose lease is about to run out.
const FENCE_EVERY: Duration = Duration::from_secs(1);

/// How often a session's journal is read for how its run ends.
const POLL: Duration = Duration::from_millis(100);

/// How long an interrupted run's turn may take to close before its session is left as it is.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// What a machine is, as work's `needs` ask it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Platform {
    /// Its OS, as [`std::env::consts::OS`] names it.
    pub os: String,
    /// Its architecture, as [`std::env::consts::ARCH`] names it.
    pub arch: String,
    /// Whether Xcode is installed.
    pub xcode: bool,
}

impl Platform {
    /// This machine, Xcode looked for now.
    pub fn this() -> Self {
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            xcode: has_xcode(),
        }
    }

    /// Whether this machine is or has `need`.
    pub fn meets(&self, need: Need) -> bool {
        match need {
            Need::Macos => self.os == "macos",
            Need::Linux => self.os == "linux",
            Need::Xcode => self.xcode,
        }
    }
}

/// The runs the hub handed this host.
pub struct HubWork {
    auth: Arc<Auth>,
    /// The config file whose `[hub_work]` table a change is written to.
    path: PathBuf,
    /// The settings in effect; locked across a change, so changes apply one at a time.
    config: tokio::sync::Mutex<HubWorkConfig>,
    /// A copy of `config`, read without waiting for a change to be written.
    current: Mutex<HubWorkConfig>,
    /// What this machine is, as found when the daemon started.
    platform: Platform,
    /// The wall clock leases are kept by; the system's unless a test set one.
    clock: OnceLock<Clock>,
    /// How often runs are checkpointed.
    checkpoint_every: Duration,
    runs: Mutex<HashMap<RunId, Held>>,
    /// The sessions the hub placed here.
    placed: Mutex<Placed>,
    /// Bumped whenever a run, or the settings, have news for the hub.
    changed: watch::Sender<u64>,
}

/// What the hub placed on this host: a session, or a person's personal agent.
pub(crate) enum PlacedStart {
    /// A session asked for with `place_session`.
    Session(PlacedSessionStart),
    /// A person's personal agent.
    Agent(herder_protocol::PersonalAgentStart),
}

impl PlacedStart {
    /// What the hub placed with `message`, if it placed anything.
    pub(crate) fn of(message: herder_protocol::HubMessage) -> Option<Self> {
        match message {
            herder_protocol::HubMessage::StartPlacedSession(start) => Some(Self::Session(start)),
            herder_protocol::HubMessage::StartPersonalAgent(start) => Some(Self::Agent(start)),
            _ => None,
        }
    }

    /// The placement, which the host answers under.
    pub(crate) fn placement_id(&self) -> &PlacementId {
        match self {
            PlacedStart::Session(start) => &start.placement_id,
            PlacedStart::Agent(start) => &start.placement_id,
        }
    }
}

/// How many placed sessions a host remembers its answer for, so a placement the hub sends
/// again gets the same answer.
const KEPT_PLACED: usize = 256;

/// The sessions the hub placed on this host, in memory only.
#[derive(Default)]
struct Placed {
    /// Those being created now.
    starting: HashSet<PlacementId>,
    /// The latest answered, oldest first, with their answer.
    done: VecDeque<(PlacementId, PlacedSessionOutcome)>,
    /// Answers the hub has not been sent yet.
    unsent: Vec<HostMessage>,
}

/// The work a run's last checkpoint pushed.
type Pushed = Arc<tokio::sync::Mutex<Option<String>>>;

/// A run this host took.
struct Held {
    offer: RunOffer,
    /// Whether the hub leased it to this host; its session starts on the first lease.
    leased: bool,
    /// When this host stops it unless the hub renews its lease first.
    fence: Option<Timestamp>,
    /// Its session, once started.
    session: Option<SessionId>,
    /// What the hub has not been told yet, oldest first.
    unsent: VecDeque<HostMessage>,
    /// Whether its session ended, or the run was released, so it needs no lease.
    ended: bool,
    /// The work its last checkpoint pushed, which its pushes take turns on
    /// ([`checkpoint::push_run`]).
    pushed: Pushed,
}

/// How a run's session ended.
enum RunEnd {
    /// Its first turn ended idle.
    Done,
    /// It stopped in error; why.
    Failed(String),
    /// Every account of its provider here hit its limit.
    NoAccount,
}

impl HubWork {
    /// The hub work of a host whose owners are `auth`'s, as `config`, the `[hub_work]` table
    /// of its config file at `path`, allows it.
    pub fn new(auth: Arc<Auth>, path: PathBuf, config: HubWorkConfig) -> Self {
        Self::on(auth, path, config, Platform::this())
    }

    /// The hub work of a host on `platform`, as [`Self::new`]; tests run machines of other
    /// kinds on one.
    pub fn on(auth: Arc<Auth>, path: PathBuf, config: HubWorkConfig, platform: Platform) -> Self {
        Self {
            auth,
            path,
            config: tokio::sync::Mutex::new(config),
            current: Mutex::new(config),
            platform,
            clock: OnceLock::new(),
            checkpoint_every: CHECKPOINT_EVERY,
            runs: Mutex::default(),
            placed: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }

    /// Checkpoints runs every `every` instead of [`CHECKPOINT_EVERY`], for tests.
    #[must_use]
    pub fn checkpoint_every(self, every: Duration) -> Self {
        Self {
            checkpoint_every: every,
            ..self
        }
    }

    /// Keeps leases by `clock` from now on, for tests; once.
    pub fn use_clock(&self, clock: Clock) -> anyhow::Result<()> {
        self.clock
            .set(clock)
            .map_err(|_| anyhow::anyhow!("the hub work's clock is set already"))
    }

    fn now(&self) -> Timestamp {
        self.clock
            .get()
            .map_or_else(Timestamp::now, |clock| clock())
    }

    /// What this machine is.
    pub(crate) fn platform(&self) -> &Platform {
        &self.platform
    }

    /// The settings in effect.
    fn current(&self) -> HubWorkConfig {
        // A copy written whole, so a poisoned lock still holds a consistent one.
        *self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The most a session the hub hands this host may do.
    pub(crate) fn max_permission(&self) -> PermissionMode {
        self.current().max_permission
    }

    /// The 24/7 mark and the permission cap, as in effect.
    pub fn settings(&self) -> HubWorkSettings {
        self.current().into()
    }

    /// Writes `settings` to the config file and applies them at once: the hub connection sends
    /// the new facts as soon as they are read. Returns them as applied.
    pub async fn set(&self, settings: HubWorkSettings) -> Result<HubWorkSettings, ErrorInfo> {
        let mut config = self.config.lock().await;
        let new = HubWorkConfig::from(settings);
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || crate::config::set_hub_work(&path, new))
            .await
            .map_err(|err| internal(format!("{err}")))?
            .map_err(|err| internal(format!("{err:#}")))?;
        *config = new;
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = new;
        info!(
            max_permission = ?new.max_permission,
            always_on = new.always_on,
            "an owner changed the host's hub work"
        );
        self.notify();
        Ok(settings)
    }

    /// Who uses this host: its people and their roles.
    pub(crate) fn auth(&self) -> &Arc<Auth> {
        &self.auth
    }

    /// Who the hub's work runs as here: the host's first owner.
    pub(crate) fn runs_as(&self) -> Option<UserId> {
        self.auth.owner()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RunId, Held>> {
        // Every change is one insert or field write, so a poisoned map is consistent.
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes whenever a run has news for the hub.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn notify(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// What this host is and has now, for the hub to place work by. An account that hit its
    /// limit has no headroom until it may be used again.
    pub(crate) async fn facts(&self, sessions: &SessionManager) -> HostFacts {
        let runs = sessions.providers();
        let accounts = sessions.accounts();
        let mut providers: Vec<Provider> = Vec::new();
        for account in &accounts {
            if runs.contains(&account.provider) && !providers.contains(&account.provider) {
                providers.push(account.provider.clone());
            }
        }
        let now = Timestamp::now();
        let running = match sessions.sessions().await {
            Ok(heads) => heads
                .iter()
                .filter(|head| {
                    matches!(
                        head.status,
                        SessionStatus::Running | SessionStatus::WaitingForCapacity
                    )
                })
                .count(),
            Err(err) => {
                warn!("cannot count the running sessions for the hub: {err:#}");
                0
            }
        };
        HostFacts {
            os: self.platform.os.clone(),
            arch: self.platform.arch.clone(),
            xcode: self.platform.xcode,
            providers,
            accounts: accounts
                .iter()
                .map(|account| AccountHeadroom {
                    account_id: account.account_id.clone(),
                    provider: account.provider.clone(),
                    headroom: if sessions.inner.limited(&account.account_id) {
                        Some(0)
                    } else {
                        headroom(account, now)
                    },
                })
                .collect(),
            projects: sessions
                .project_list()
                .into_iter()
                .map(|project| project.project_id)
                .collect(),
            running_sessions: u32::try_from(running).unwrap_or(u32::MAX),
            owners: self.owners(),
            members: self.people(Role::Member),
            max_permission: self.max_permission(),
            always_on: self.current().always_on,
            placed_attachments: true,
            image_providers: runs
                .into_iter()
                .filter(|provider| sessions.takes_images(provider))
                .collect(),
        }
    }

    /// This host's owners, the people whose hub may hand it work.
    fn owners(&self) -> Vec<PersonId> {
        self.people(Role::Owner)
    }

    /// This host's people of `role`.
    fn people(&self, role: Role) -> Vec<PersonId> {
        self.auth
            .people()
            .into_iter()
            .filter(|person| person.role == role)
            .map(|person| person.person_id)
            .collect()
    }

    /// Creates the session the hub placed here, as [`SessionManager::start_placed`] does, and
    /// queues the answer for the hub. A placement this host started or is starting gets its
    /// answer again, or none until it is done, never a second session.
    pub(crate) fn start_placed(self: &Arc<Self>, sessions: &SessionManager, start: PlacedStart) {
        let placement_id = start.placement_id().clone();
        {
            let mut placed = self.placed.lock().unwrap_or_else(PoisonError::into_inner);
            let done = placed
                .done
                .iter()
                .find(|(id, _)| *id == placement_id)
                .map(|(_, outcome)| outcome.clone());
            if let Some(outcome) = done {
                let answer = HostMessage::PlacedSessionStarted(PlacedSessionResult {
                    placement_id,
                    outcome,
                });
                placed.unsent.push(answer);
                drop(placed);
                self.notify();
                return;
            }
            if !placed.starting.insert(placement_id.clone()) {
                return;
            }
        }
        let (work, sessions) = (Arc::clone(self), sessions.clone());
        tokio::spawn(async move {
            let outcome = sessions.start_placed(&work, start).await;
            let mut placed = work.placed.lock().unwrap_or_else(PoisonError::into_inner);
            placed.starting.remove(&placement_id);
            if placed.done.len() >= KEPT_PLACED {
                placed.done.pop_front();
            }
            placed
                .done
                .push_back((placement_id.clone(), outcome.clone()));
            placed
                .unsent
                .push(HostMessage::PlacedSessionStarted(PlacedSessionResult {
                    placement_id,
                    outcome,
                }));
            drop(placed);
            work.notify();
        });
    }

    /// Answers the hub's offer of a run: takes it, unless this host cannot run it. The hub offers only a run this host does not hold, so a session
    /// this host still has of it is stale, and stops.
    /// `heard_always_on` is whether the facts the hub last heard marked this host 24/7.
    pub(crate) fn offered(
        &self,
        sessions: &SessionManager,
        offer: RunOffer,
        heard_always_on: bool,
    ) -> HostMessage {
        let run_id = offer.run_id.clone();
        let refusal = if self.auth.owner().is_none() {
            Some("this host has no owner to run it as")
        } else if heard_always_on && !self.current().always_on {
            // The offer may cross the news on its way. A host the hub knows is unmarked gets an
            // offer only from a hub older than the mark, which picks its machines itself.
            Some("this host is no longer marked 24/7")
        } else if offer
            .person
            .as_ref()
            .is_some_and(|person| self.auth.role(&UserId::new(person.as_str())).is_none())
        {
            Some("this host does not have the person the run acts for")
        } else if !sessions
            .project_list()
            .iter()
            .any(|project| project.project_id == offer.project_id)
        {
            Some("this host has no clone of the project")
        } else if offer.provider.as_ref().is_some_and(|provider| {
            !sessions
                .accounts()
                .iter()
                .any(|account| account.provider == *provider)
        }) {
            Some("this host has no account of the provider")
        } else {
            None
        };
        let stale = self.lock().remove(&run_id);
        if let Some(stale) = stale {
            self.stop(sessions, &run_id, stale, "the hub offers it afresh");
        }
        if let Some(refusal) = refusal {
            info!(%run_id, "declined a run from the hub: {refusal}");
            return HostMessage::DeclineRun { run_id };
        }
        self.lock().insert(
            run_id.clone(),
            Held {
                offer,
                leased: false,
                fence: None,
                session: None,
                unsent: VecDeque::new(),
                ended: false,
                pushed: Pushed::default(),
            },
        );
        HostMessage::AcceptRun { run_id }
    }

    /// The hub leased `run_id` to this host: its session starts on the first lease, and the
    /// host stops it unless the lease is renewed in time.
    pub(crate) fn leased(self: &Arc<Self>, sessions: &SessionManager, run_id: &RunId) {
        let fence = self.now() + LEASE - FENCE_MARGIN;
        let offer = {
            let mut runs = self.lock();
            let Some(held) = runs.get_mut(run_id) else {
                return;
            };
            held.fence = Some(fence);
            if std::mem::replace(&mut held.leased, true) {
                return;
            }
            held.offer.clone()
        };
        let (work, sessions) = (Arc::clone(self), sessions.clone());
        tokio::spawn(async move { sessions.run_offer(&work, offer).await });
    }

    /// The run is not this host's any more: it is forgotten, and a session it started stops.
    /// One not started yet never starts.
    pub(crate) fn withdrawn(&self, sessions: &SessionManager, run_id: &RunId) {
        let held = self.lock().remove(run_id);
        if let Some(held) = held {
            self.stop(sessions, run_id, held, "the hub took it back");
        }
    }

    /// Forgets every run whose lease runs out before the hub could renew it, stopping its
    /// session: the hub is about to hand it to another host.
    pub(crate) fn fence(&self, sessions: &SessionManager) {
        let now = self.now();
        let lapsed: Vec<(RunId, Held)> = {
            let mut runs = self.lock();
            let ids: Vec<RunId> = runs
                .iter()
                .filter(|(_, held)| !held.ended && held.fence.is_some_and(|fence| fence <= now))
                .map(|(run_id, _)| run_id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|run_id| runs.remove(&run_id).map(|held| (run_id, held)))
                .collect()
        };
        for (run_id, held) in lapsed {
            self.stop(sessions, &run_id, held, "its lease ran out unrenewed");
        }
    }

    /// Stops the session of `held`, a run this host gave up, if it started one.
    fn stop(&self, sessions: &SessionManager, run_id: &RunId, held: Held, why: &str) {
        info!(%run_id, "this host no longer has a run from the hub: {why}");
        let (Some(session_id), Some(by)) = (held.session, self.auth.owner()) else {
            return;
        };
        if held.ended {
            return;
        }
        let sessions = sessions.clone();
        tokio::spawn(async move { sessions.stop_run_session(by, &session_id).await });
    }

    /// The runs whose leases need renewing: taken and not ended.
    pub(crate) fn held(&self) -> Vec<RunId> {
        self.lock()
            .iter()
            .filter(|(_, held)| !held.ended)
            .map(|(run_id, _)| run_id.clone())
            .collect()
    }

    /// Every message for the hub not sent yet, in order; a run that ended is forgotten once
    /// they are taken.
    pub(crate) fn outbox(&self) -> Vec<HostMessage> {
        let mut runs = self.lock();
        let mut messages = Vec::new();
        for held in runs.values_mut() {
            messages.extend(held.unsent.drain(..));
        }
        runs.retain(|_, held| !held.ended);
        drop(runs);
        let mut placed = self.placed.lock().unwrap_or_else(PoisonError::into_inner);
        messages.append(&mut placed.unsent);
        messages
    }

    /// Queues `update` of `run_id` for the hub, if the run is still this host's; whether it
    /// is.
    fn report(&self, run_id: &RunId, update: RunUpdate) -> bool {
        let mut runs = self.lock();
        let Some(held) = runs.get_mut(run_id) else {
            return false;
        };
        held.ended = matches!(update, RunUpdate::Done | RunUpdate::Failed { .. });
        if let RunUpdate::Started { session_id } = &update {
            held.session = Some(session_id.clone());
        }
        held.unsent.push_back(HostMessage::RunUpdate {
            run_id: run_id.clone(),
            update,
        });
        drop(runs);
        self.notify();
        true
    }

    /// Queues the release of `run_id`, if it is still this host's.
    fn release(&self, run_id: &RunId, reason: ReleaseReason, checkpoint: Option<String>) {
        let mut runs = self.lock();
        let Some(held) = runs.get_mut(run_id) else {
            return;
        };
        held.ended = true;
        held.unsent.push_back(HostMessage::ReleaseRun {
            run_id: run_id.clone(),
            reason,
            checkpoint,
        });
        drop(runs);
        self.notify();
    }

    /// The runs whose sessions work now, each with what its last checkpoint pushed.
    fn working(&self) -> Vec<(RunId, SessionId, Pushed)> {
        self.lock()
            .iter()
            .filter(|(_, held)| !held.ended)
            .filter_map(|(run_id, held)| {
                Some((
                    run_id.clone(),
                    held.session.clone()?,
                    Arc::clone(&held.pushed),
                ))
            })
            .collect()
    }

    /// What `run_id`'s last checkpoint pushed; `None` when it is not this host's any more.
    fn pushed(&self, run_id: &RunId) -> Option<Pushed> {
        self.lock().get(run_id).map(|held| Arc::clone(&held.pushed))
    }
}

impl SessionManager {
    /// Takes the hub's work as `work` says; once. From now until the manager's shutdown, runs
    /// whose leases run out unrenewed stop, and the work of each run is checkpointed.
    pub fn run_hub_work(&self, work: Arc<HubWork>) -> anyhow::Result<()> {
        self.inner
            .hub_work
            .set(Arc::clone(&work))
            .map_err(|_| anyhow::anyhow!("hub work is taken already"))?;
        let shutdown = self.inner.shutdown.clone();
        let (sessions, fenced) = (self.clone(), Arc::clone(&work));
        let stop = shutdown.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(FENCE_EVERY);
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    _ = every.tick() => fenced.fence(&sessions),
                }
            }
        });
        let sessions = self.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(work.checkpoint_every);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    _ = every.tick() => {
                        for (run_id, session_id, pushed) in work.working() {
                            sessions.push_run(&run_id, &session_id, &pushed).await;
                        }
                    }
                }
            }
        });
        Ok(())
    }

    /// This host's hub work; `None` when it takes none.
    pub(crate) fn hub_work(&self) -> Option<&Arc<HubWork>> {
        self.inner.hub_work.get()
    }

    /// Creates the session the hub placed here as the person who asked, an owner or member of
    /// this host, in the permission mode they asked for, else the project's default, capped
    /// by `[hub_work] max_permission`, and sends its first prompt.
    async fn start_placed(&self, work: &HubWork, start: PlacedStart) -> PlacedSessionOutcome {
        let placement_id = start.placement_id().clone();
        let created = match start {
            PlacedStart::Session(start) => self.create_placed(work, start).await,
            PlacedStart::Agent(start) => self.start_agent(work, start).await,
        };
        match created {
            Ok(session_id) => {
                info!(%placement_id, %session_id, "started a session the hub placed here");
                PlacedSessionOutcome::Started { session_id }
            }
            Err(message) => {
                info!(%placement_id, %message, "refused a session the hub placed here");
                PlacedSessionOutcome::Refused { message }
            }
        }
    }

    /// Whether `provider`'s CLI takes images with a prompt.
    fn takes_images(&self, provider: &Provider) -> bool {
        self.inner
            .adapters
            .get(provider)
            .is_some_and(|adapter| adapter.accepts_images())
    }

    async fn create_placed(
        &self,
        work: &HubWork,
        start: PlacedSessionStart,
    ) -> Result<SessionId, String> {
        let PlacedSessionStart {
            person_id, spec, ..
        } = start;
        // A person is their own user here.
        let by = UserId::new(person_id.as_str());
        let role = work
            .auth
            .role(&by)
            .ok_or("this machine does not have you on it")?;
        let default = self
            .project_list()
            .into_iter()
            .find(|project| project.project_id == spec.project_id)
            .ok_or("this machine has no clone of the project")?
            .default_permission_mode
            .unwrap_or(PermissionMode::Ask);
        // Before the session exists: refused after, it would be left here without its prompt
        // while the hub starts another elsewhere.
        if !spec.images.is_empty() && !self.takes_images(&spec.provider) {
            return Err(format!(
                "{} cannot take images with a prompt",
                spec.provider.as_str()
            ));
        }
        let mode = spec.permission_mode.unwrap_or(default);
        let create = CommandBody::CreateSession {
            repo: None,
            project_id: Some(spec.project_id),
            chat: false,
            branch: None,
            account_id: None,
            provider: Some(spec.provider),
            model: spec.model,
            permission_mode: Some(cap_permission(mode, work.max_permission())),
            failover_pin: None,
        };
        crate::auth::authorize(role, &create).map_err(|err| err.message)?;
        let created = self
            .handle(by.clone(), create)
            .await
            .map_err(|err| err.message)?;
        let CommandResult::SessionCreated { session_id } = created else {
            return Err("the machine created no session".into());
        };
        if spec.prompt.is_some() || !spec.images.is_empty() || !spec.files.is_empty() {
            self.handle(
                by,
                CommandBody::SendPrompt {
                    session_id: session_id.clone(),
                    text: spec.prompt.unwrap_or_default(),
                    images: spec.images,
                    files: spec.files,
                },
            )
            .await
            .map_err(|err| format!("the session started, but not its prompt: {}", err.message))?;
        }
        Ok(session_id)
    }

    /// Runs `offer` to the end of its session's first turn, reporting it to the hub; or, when
    /// every account of its provider here hit its limit, checkpoints and stops it, and
    /// releases it.
    async fn run_offer(&self, work: &HubWork, offer: RunOffer) {
        let run_id = offer.run_id.clone();
        let session_id = match self.start_offer(work, &offer).await {
            Ok(Some(session_id)) => session_id,
            // Taken back before its session started.
            Ok(None) => return,
            Err(message) => {
                info!(%run_id, %message, "a run from the hub could not start");
                work.report(&run_id, RunUpdate::Failed { message });
                return;
            }
        };
        let update = match self.run_end(&session_id).await {
            Ok(RunEnd::Done) => RunUpdate::Done,
            Ok(RunEnd::Failed(message)) | Err(message) => RunUpdate::Failed { message },
            Ok(RunEnd::NoAccount) => {
                info!(%run_id, %session_id, "every account of the run's provider hit its limit: releasing it");
                let pushed = match work.pushed(&run_id) {
                    Some(pushed) => self.push_run(&run_id, &session_id, &pushed).await,
                    // Another host may have it, and push its own work there.
                    None => false,
                };
                if let Some(by) = work.auth.owner() {
                    self.stop_run_session(by, &session_id).await;
                }
                let checkpoint = pushed.then(|| checkpoint::run_ref(&run_id));
                work.release(&run_id, ReleaseReason::NoAccount, checkpoint);
                return;
            }
        };
        info!(%run_id, ?update, "a run from the hub ended");
        work.report(&run_id, update);
    }

    /// Starts the run's session, from its checkpoint for a takeover, and sends its prompt; the
    /// session, or `None` when the hub took the run back meanwhile.
    async fn start_offer(
        &self,
        work: &HubWork,
        offer: &RunOffer,
    ) -> Result<Option<SessionId>, String> {
        // A run that names a person acts for them, a person being their own user here; any
        // other runs as the host's first owner.
        let by = match &offer.person {
            Some(person) => UserId::new(person.as_str()),
            None => work
                .auth
                .owner()
                .ok_or("this host has no owner to run it as")?,
        };
        let role = work
            .auth
            .role(&by)
            .ok_or("this host does not have the person the run acts for")?;
        // A tracker task's run is no job's: its session is listed as any other.
        let run = offer
            .run_for
            .schedule_id()
            .map(|schedule_id| herder_protocol::RunRef {
                schedule_id: schedule_id.clone(),
                run_id: offer.run_id.clone(),
            });
        let create = CommandBody::CreateSession {
            repo: None,
            project_id: Some(offer.project_id.clone()),
            chat: false,
            branch: None,
            account_id: offer.account_id.clone(),
            provider: offer.provider.clone(),
            model: offer.model.clone(),
            permission_mode: Some(cap_permission(offer.permission, work.max_permission())),
            failover_pin: None,
        };
        crate::auth::authorize(role, &create).map_err(|err| err.message)?;
        let created = self
            .handle_from(by.clone(), create, None, run)
            .await
            .map_err(|err| err.message)?;
        let CommandResult::SessionCreated { session_id } = created else {
            return Err("the host created no session".into());
        };
        let started = RunUpdate::Started {
            session_id: session_id.clone(),
        };
        if !work.report(&offer.run_id, started) {
            self.stop_run_session(by, &session_id).await;
            return Ok(None);
        }
        let renamed = self
            .handle(
                by.clone(),
                CommandBody::RenameSession {
                    session_id: session_id.clone(),
                    title: offer.name.clone(),
                },
            )
            .await;
        if let Err(err) = renamed {
            warn!(%session_id, "cannot title a run's session after its job: {}", err.message);
        }
        let text = match &offer.checkpoint {
            None => offer.prompt.clone(),
            Some(_) => {
                let resumed = self.resume_run(&offer.run_id, &session_id).await;
                takeover_prompt(&offer.prompt, resumed)
            }
        };
        self.handle(
            by,
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text,
                images: Vec::new(),
                files: Vec::new(),
            },
        )
        .await
        .map_err(|err| err.message)?;
        Ok(Some(session_id))
    }

    /// The worktree of `session_id`; `None` when it cannot be read.
    async fn run_worktree(&self, session_id: &SessionId) -> Option<PathBuf> {
        match self.inner.journal.session(session_id.clone()).await {
            Ok(Some(session)) => Some(PathBuf::from(session.worktree)),
            Ok(None) => None,
            Err(err) => {
                warn!(%session_id, "cannot read a run's session: {err:#}");
                None
            }
        }
    }

    /// Puts the fresh worktree of `session_id` where `run_id`'s last pushed checkpoint left
    /// it; whether it could.
    async fn resume_run(&self, run_id: &RunId, session_id: &SessionId) -> bool {
        let Some(path) = self.run_worktree(session_id).await else {
            return false;
        };
        match resume(&path, run_id).await {
            Ok(resumed) => resumed,
            Err(err) => {
                warn!(%run_id, "cannot continue a run from its checkpoint: {err}");
                false
            }
        }
    }

    /// Pushes the worktree of `run_id`'s session as its checkpoint unless `pushed` says it
    /// went already; whether `origin` has it.
    async fn push_run(&self, run_id: &RunId, session_id: &SessionId, pushed: &Pushed) -> bool {
        let Some(path) = self.run_worktree(session_id).await else {
            return false;
        };
        if worktree::in_place(&path).await {
            return false;
        }
        checkpoint::push_run(&path, run_id, pushed, checkpoint::PUSH_TIMEOUT)
            .await
            .unwrap_or_else(|err| {
                warn!(%run_id, "cannot push the run's checkpoint: {err}");
                false
            })
    }

    /// Stops the session of a run this host no longer has, as `by`: its turn interrupted,
    /// then archived, so it runs no more turns.
    async fn stop_run_session(&self, by: UserId, session_id: &SessionId) {
        let interrupt = CommandBody::Interrupt {
            session_id: session_id.clone(),
        };
        // A session with no turn running has nothing to interrupt.
        let _ = self.handle(by.clone(), interrupt).await;
        let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
        loop {
            let archive = CommandBody::ArchiveSession {
                session_id: session_id.clone(),
            };
            match self.handle(by.clone(), archive).await {
                Ok(_) => {
                    info!(%session_id, "stopped the session of a run this host gave up");
                    return;
                }
                // Its turn is still closing.
                Err(err)
                    if err.code == ErrorCode::Conflict
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(POLL).await;
                }
                Err(err) => {
                    warn!(%session_id, "cannot stop a run's session: {}", err.message);
                    return;
                }
            }
        }
    }

    /// Waits for how the run's session ends: its first turn idle, an error, or every account
    /// of its provider here at its limit once failover found none left.
    async fn run_end(&self, session_id: &SessionId) -> Result<RunEnd, String> {
        let (mut after, mut started, mut limited) = (0, false, false);
        let (mut provider, mut reply) = (None, None);
        loop {
            let events = self
                .read_since(session_id, after, 512)
                .await
                .map_err(|err| format!("{err:#}"))?;
            let mut status = None;
            for event in &events {
                after = event.seq;
                match &event.body {
                    EventBody::SessionCreated { provider: on, .. } => provider = Some(on.clone()),
                    EventBody::ProviderSwitched { provider: to, .. } => provider = Some(to.clone()),
                    EventBody::TurnStarted { .. } => (started, limited) = (true, false),
                    EventBody::TurnFailed { error, .. } => {
                        limited = error.class == ErrorClass::LimitReached;
                    }
                    EventBody::SessionStatusChanged {
                        status: now,
                        retry_at,
                    } => status = Some((*now, retry_at.is_some())),
                    EventBody::ItemAdded { item } => {
                        if let ItemBody::AssistantMessage { text } = &item.body {
                            reply = Some(text.clone());
                        }
                    }
                    _ => {}
                }
            }
            match status {
                Some((SessionStatus::Idle, _)) if started => return Ok(RunEnd::Done),
                Some((
                    SessionStatus::Error
                    | SessionStatus::NeedsLogin
                    | SessionStatus::Archived
                    | SessionStatus::Moved,
                    _,
                )) => {
                    return Ok(RunEnd::Failed(reply.clone().unwrap_or_else(|| {
                        "the agent stopped before it finished; see the session on the host"
                            .to_owned()
                    })));
                }
                // Failover found no account left: it waits for a reset, or for its owner.
                Some((SessionStatus::NeedsYou, _) | (SessionStatus::WaitingForCapacity, true))
                    if limited
                        && provider
                            .as_ref()
                            .is_some_and(|p| self.inner.available_account(p, None).is_none()) =>
                {
                    return Ok(RunEnd::NoAccount);
                }
                _ => {}
            }
            if events.is_empty() {
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

/// Fetches `run_id`'s checkpoint into the worktree at `path`'s repository and restores the
/// worktree from it; whether `origin` had one.
async fn resume(path: &Path, run_id: &RunId) -> Result<bool, worktree::Error> {
    let Some(name) = checkpoint::fetch_run(path, run_id, checkpoint::PUSH_TIMEOUT).await? else {
        return Ok(false);
    };
    worktree::resume(path, &name).await?;
    Ok(true)
}

/// The prompt of a run taken over from another host: the job's `prompt`, and where its work so
/// far is; `resumed` when the worktree holds it.
fn takeover_prompt(prompt: &str, resumed: bool) -> String {
    let work = if resumed {
        "This worktree holds its work so far, from its last checkpoint: carry on from there."
    } else {
        "Its work so far could not be fetched, so this worktree starts afresh."
    };
    format!(
        "{prompt}\n\nThis run of the job started on another machine, which could not finish it. {work}"
    )
}

/// Percent of `account`'s tightest usage window left at `now`: 0 while it needs logging in,
/// `None` before it reports any usage.
fn headroom(account: &Account, now: Timestamp) -> Option<u8> {
    if account.needs_login.is_some() {
        return Some(0);
    }
    let used = account
        .usage
        .iter()
        .filter(|window| window.resets_at.is_none_or(|at| at > now))
        .map(|window| window.used_percent)
        .reduce(f64::max)?;
    // Clamped to 0..=100 first, so the cast cannot truncate.
    Some((100.0 - used.clamp(0.0, 100.0)).floor() as u8)
}

fn internal(message: String) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Internal,
        message,
    }
}

/// Whether Xcode is installed: on macOS, the developer directory is inside an app, not only
/// the command line tools.
fn has_xcode() -> bool {
    cfg!(target_os = "macos")
        && std::process::Command::new("xcode-select")
            .arg("-p")
            .output()
            .is_ok_and(|output| {
                output.status.success() && String::from_utf8_lossy(&output.stdout).contains(".app/")
            })
}

#[cfg(test)]
mod tests {
    use herder_protocol::{AccountId, ProjectId, RunFor, ScheduleId, UsageWindow};

    use super::*;

    fn account(usage: &[(f64, Option<&str>)]) -> Account {
        Account {
            account_id: AccountId::new("main"),
            provider: Provider::Claude,
            label: "Main".into(),
            config_dir: None,
            endpoint: None,
            key_secret: None,
            email: None,
            usage: usage
                .iter()
                .map(|(used, resets)| UsageWindow {
                    window: "five_hour".into(),
                    used_percent: *used,
                    resets_at: resets.map(|at| at.parse().unwrap()),
                })
                .collect(),
            fallback: false,
            hub_login: None,
            hub_proxy: false,
            needs_login: None,
            provided_by_hub: None,
        }
    }

    #[tokio::test]
    async fn a_host_no_longer_marked_24_7_declines_a_late_offer() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let auth = Arc::new(Auth::open(dir).unwrap());
        crate::auth::authenticator::enroll_known(&auth, "alice", Role::Owner, "fp-alice");
        let setup = crate::session::Setup {
            store: herder_store::Store::open(dir.join("herder.db")).unwrap(),
            adapters: crate::session::Adapters::new(),
            accounts: crate::session::Accounts::new(),
            sink: Arc::new(crate::Fanout::default()),
            turn_ids: crate::session::ulid_turn_ids(),
            worktrees: crate::worktree::Worktrees::new(dir.join("worktrees")),
            attachments: dir.join("attachments"),
            chats: dir.join("chats"),
        };
        let shutdown = tokio_util::sync::CancellationToken::new();
        let sessions = SessionManager::open(setup, shutdown).await.unwrap();
        let project_id = ProjectId::new("github.com/acme/app");
        sessions
            .set_projects(&[herder_protocol::Project {
                project_id: project_id.clone(),
                name: "app".into(),
                paths: vec!["/home/dev/app".into()],
                remote: None,
                default_permission_mode: None,
                default_account: None,
                setup_command: None,
                icon: None,
                icon_uploaded: false,
                icon_background: None,
                private_artifacts: false,
            }])
            .await;
        let offer = RunOffer {
            run_id: RunId::new("run-1"),
            run_for: RunFor::Job(ScheduleId::new("job-1")),
            name: "Nightly".into(),
            prompt: "Look around.".into(),
            project_id,
            provider: None,
            model: None,
            account_id: None,
            permission: PermissionMode::Ask,
            person: None,
            checkpoint: None,
        };
        let answer = |heard_always_on, always_on| {
            let config = HubWorkConfig {
                always_on,
                ..HubWorkConfig::default()
            };
            let work = HubWork::new(Arc::clone(&auth), dir.join("daemon.toml"), config);
            work.offered(&sessions, offer.clone(), heard_always_on)
        };
        assert!(matches!(answer(true, true), HostMessage::AcceptRun { .. }));
        assert!(matches!(
            answer(true, false),
            HostMessage::DeclineRun { .. }
        ));
        assert!(
            matches!(answer(false, false), HostMessage::AcceptRun { .. }),
            "a hub from before the mark offers to unmarked hosts"
        );
    }

    #[test]
    fn headroom_is_what_the_tightest_window_has_left() {
        let now: Timestamp = "2027-01-15T12:00:00Z".parse().unwrap();
        assert_eq!(headroom(&account(&[]), now), None);
        assert_eq!(
            headroom(&account(&[(20.0, None), (75.5, None)]), now),
            Some(24)
        );
        assert_eq!(
            headroom(
                &account(&[(20.0, None), (90.0, Some("2027-01-15T11:00:00Z"))]),
                now
            ),
            Some(80),
            "a window that reset is not counted"
        );
        assert_eq!(headroom(&account(&[(120.0, None)]), now), Some(0));
        let limited = Account {
            needs_login: Some(now),
            ..account(&[])
        };
        assert_eq!(headroom(&limited, now), Some(0));
    }
}
