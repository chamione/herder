//! Scheduled jobs on the hub (`docs/specs/scheduled-jobs.md`): the schedule commands, the
//! clock that fires each job, and the dispatch that hands each run to one of the owner's
//! hosts over its replication connection.
//!
//! The jobs and their runs live in the hub's store, so a restart loses none. The clock ticks
//! every [`TICK`] and on every change. Each tick:
//!
//! - fires every job that is due: once, at the latest fire time since its last run, so fires
//!   missed while the hub was down collapse into one catch-up run ([`due_fire`]). A fire while
//!   the job's previous run is pending or running is recorded `skipped`;
//! - records `missed` a pending run no host took before the job's deadline, and `failed` a
//!   running one whose host stopped renewing its lease;
//! - offers each pending run that has no open offer to one eligible host ([`place`]). A host
//!   that declines, or does not answer within [`OFFER_TIMEOUT`], is passed over for that run
//!   for [`DECLINED_FOR`].
//!
//! A host takes a run with `accept_run` and gets a lease of [`LEASE`], which it renews; it
//! reports the run's session started, done or failed with `run_update`. A run it releases goes
//! back to pending, for another host.
//!
//! Work goes only to a connected host one of the hub's owners owns, whose latest facts say
//! Run work from hub is on, that has the job's project, meets its needs and has a usable
//! account of its provider ([`eligible`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, HostFacts, HostId, HostMessage, HubMessage,
    Need, PermissionMode, PersonId, ProjectId, Provider, ReleaseReason, Role, RunId, RunOffer,
    RunState, RunUpdate, Schedule, ScheduleId, ScheduleRun, ScheduleSpec, ScheduleSummary,
    ScheduleTime, Timestamp, UserId,
};
use jiff::SignedDuration;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::{HubStore, blocking};
use crate::auth::Auth;
use crate::fanout::Fanout;

/// What the hub tells the time by: the system clock, or a test's.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// How often the clock looks for work besides when something changed.
const TICK: Duration = Duration::from_secs(1);

/// How long a host has to answer an offer before the run goes to another.
pub(crate) const OFFER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a host that declined a run, or let its offer time out, is passed over for it.
const DECLINED_FOR: Duration = Duration::from_secs(60);

/// How long a lease on a run lasts unless renewed. Hosts renew every
/// [`RENEW_EVERY`].
pub const LEASE: SignedDuration = SignedDuration::from_mins(5);

/// How often a host renews the lease on each run it holds.
pub const RENEW_EVERY: Duration = Duration::from_secs(60);

/// The hub's scheduled jobs, its clock, and the work it hands its hosts.
pub(crate) struct Schedules {
    store: Arc<Mutex<HubStore>>,
    auth: Arc<Auth>,
    fanout: Arc<Fanout>,
    /// The time; the system's unless a test set one.
    clock: OnceLock<Clock>,
    /// Woken on every change the clock acts on.
    wake: Notify,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The hosts connected now, by host.
    hosts: HashMap<HostId, Connected>,
    /// The last connection id handed out.
    connections: u64,
    /// Offers sent and not answered yet, by run.
    offers: HashMap<RunId, Offer>,
    /// The hosts passed over for a run, each until when.
    declined: HashMap<RunId, HashMap<HostId, tokio::time::Instant>>,
    /// Fires of a job before this time are not caught up: it was resumed, or its cron edited,
    /// then.
    since: HashMap<ScheduleId, Timestamp>,
}

/// A connected host.
struct Connected {
    id: u64,
    /// What it last reported; it gets no work before it reports any.
    facts: Option<HostFacts>,
    /// Its connection's queue of messages to send it.
    sender: mpsc::UnboundedSender<HubMessage>,
}

/// An offer sent to a host and not answered yet.
struct Offer {
    host: HostId,
    until: tokio::time::Instant,
}

/// What a piece of the hub's work needs of the host that runs it: a scheduled run, or, from
/// P36.5, a child on another machine.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Work<'a> {
    /// The project it works on; the host must have a clone of it.
    pub(crate) project_id: &'a ProjectId,
    /// The provider it runs on; absent takes any the host has a usable account of.
    pub(crate) provider: Option<&'a Provider>,
    /// What the host must be or have besides.
    pub(crate) needs: &'a [Need],
}

impl Schedules {
    pub(crate) fn new(store: Arc<Mutex<HubStore>>, auth: Arc<Auth>, fanout: Arc<Fanout>) -> Self {
        Self {
            store,
            auth,
            fanout,
            clock: OnceLock::new(),
            wake: Notify::new(),
            state: Mutex::default(),
        }
    }

    /// Tells the time by `clock` from now on; once, before the clock runs.
    pub(crate) fn use_clock(&self, clock: Clock) -> anyhow::Result<()> {
        self.clock
            .set(clock)
            .map_err(|_| anyhow::anyhow!("the hub's clock is set already"))
    }

    fn now(&self) -> Timestamp {
        self.clock
            .get()
            .map_or_else(Timestamp::now, |clock| clock())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is a few map writes, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The hub's owners, by person: the only people whose hosts get work.
    fn owners(&self) -> Vec<PersonId> {
        self.auth
            .people()
            .into_iter()
            .filter(|person| person.role == Role::Owner)
            .map(|person| person.person_id)
            .collect()
    }

    /// Runs the clock until `shutdown`.
    pub(crate) async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            if let Err(err) = self.tick().await {
                warn!("the hub's clock failed: {err:#}");
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
        }
    }

    /// One turn of the clock: fires what is due, ends what ran out of time, offers what waits,
    /// and tells clients.
    async fn tick(&self) -> anyhow::Result<()> {
        let now = self.now();
        let since = self.lock().since.clone();
        let Advanced { ended, pending } =
            blocking(&self.store, move |store| advance(store, now, &since)).await?;
        for (run_id, host) in ended {
            self.withdraw(&run_id, host.as_ref());
        }
        self.dispatch(pending);
        self.publish().await;
        Ok(())
    }

    /// Takes back the offer of `run_id`, and tells the host that has it or was offered it.
    fn withdraw(&self, run_id: &RunId, holder: Option<&HostId>) {
        let mut state = self.lock();
        state.declined.remove(run_id);
        let offered = state.offers.remove(run_id).map(|offer| offer.host);
        for host in offered.iter().chain(holder) {
            if let Some(connected) = state.hosts.get(host) {
                let _ = connected.sender.send(HubMessage::RunWithdrawn {
                    run_id: run_id.clone(),
                });
            }
        }
    }

    /// Offers each of `pending`, with its job, that has no open offer to the host [`place`]
    /// picks, if any.
    fn dispatch(&self, pending: Vec<(Schedule, ScheduleRun)>) {
        let owners = self.owners();
        let mut state = self.lock();
        let now = tokio::time::Instant::now();
        let State {
            hosts,
            offers,
            declined,
            ..
        } = &mut *state;
        let pending_ids: HashSet<&RunId> = pending.iter().map(|(_, run)| &run.run_id).collect();
        offers.retain(|run_id, _| pending_ids.contains(run_id));
        declined.retain(|run_id, _| pending_ids.contains(run_id));
        for (job, run) in &pending {
            if let Some(offer) = offers.get(&run.run_id) {
                if offer.until > now {
                    continue;
                }
                debug!(run_id = %run.run_id, host_id = %offer.host, "an offer went unanswered");
                let host = offer.host.clone();
                offers.remove(&run.run_id);
                declined
                    .entry(run.run_id.clone())
                    .or_default()
                    .insert(host, now + DECLINED_FOR);
            }
            let passed = declined.entry(run.run_id.clone()).or_default();
            passed.retain(|_, until| *until > now);
            let candidates = hosts
                .iter()
                .filter(|(host, _)| !passed.contains_key(*host))
                .filter_map(|(host, connected)| Some((host, connected.facts.as_ref()?)));
            let Some(host) = place(candidates, &owners, work_of(&job.spec)) else {
                continue;
            };
            let Some(connected) = hosts.get(&host) else {
                continue;
            };
            let cap = connected
                .facts
                .as_ref()
                .map_or(PermissionMode::FullAccess, |facts| facts.max_permission);
            let offer = RunOffer {
                run_id: run.run_id.clone(),
                schedule_id: job.schedule_id.clone(),
                name: job.spec.name.clone(),
                prompt: job.spec.prompt.clone(),
                project_id: job.spec.project_id.clone(),
                provider: job.spec.provider.clone(),
                model: job.spec.model.clone(),
                permission: cap_permission(PermissionMode::FullAccess, cap),
                checkpoint: None,
            };
            if connected.sender.send(HubMessage::OfferRun(offer)).is_ok() {
                info!(run_id = %run.run_id, host_id = %host, "run offered");
                offers.insert(
                    run.run_id.clone(),
                    Offer {
                        host,
                        until: now + OFFER_TIMEOUT,
                    },
                );
            }
        }
    }

    /// Sends clients every job with its next fire and latest run, if that changed.
    async fn publish(&self) {
        let now = self.now();
        match blocking(&self.store, move |store| summaries(store, now)).await {
            Ok(schedules) => self.fanout.schedules(schedules),
            Err(err) => warn!("cannot list the scheduled jobs: {err:#}"),
        }
    }

    /// A host connected: work for it goes to the receiver until [`Self::disconnect`] with the
    /// id. It gets none before it reports its facts.
    pub(crate) fn connect(&self, host: &HostId) -> (u64, mpsc::UnboundedReceiver<HubMessage>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.lock();
        state.connections += 1;
        let id = state.connections;
        state.hosts.insert(
            host.clone(),
            Connected {
                id,
                facts: None,
                sender,
            },
        );
        (id, receiver)
    }

    /// The host's connection `id` closed; its open offers go to other hosts. The runs it holds
    /// stay its own until their leases run out.
    pub(crate) fn disconnect(&self, host: &HostId, id: u64) {
        let mut state = self.lock();
        if state.hosts.get(host).is_some_and(|c| c.id == id) {
            state.hosts.remove(host);
            state.offers.retain(|_, offer| offer.host != *host);
        }
        drop(state);
        self.wake.notify_one();
    }

    /// Takes one of a host's messages about work; the answer to send it, if any.
    pub(crate) async fn host_message(
        &self,
        host: &HostId,
        message: HostMessage,
    ) -> anyhow::Result<Option<HubMessage>> {
        let answer = match message {
            HostMessage::HostFacts(facts) => {
                if let Some(connected) = self.lock().hosts.get_mut(host) {
                    connected.facts = Some(facts);
                }
                None
            }
            HostMessage::AcceptRun { run_id } => {
                let offered = {
                    let mut state = self.lock();
                    let offered = state.offers.get(&run_id).is_some_and(|o| o.host == *host);
                    if offered {
                        state.offers.remove(&run_id);
                    }
                    offered
                };
                Some(self.lease(host, run_id, offered).await?)
            }
            HostMessage::RenewRunLease { run_id } => Some(self.lease(host, run_id, false).await?),
            HostMessage::DeclineRun { run_id } => {
                let mut state = self.lock();
                if state.offers.get(&run_id).is_some_and(|o| o.host == *host) {
                    state.offers.remove(&run_id);
                    let until = tokio::time::Instant::now() + DECLINED_FOR;
                    state
                        .declined
                        .entry(run_id)
                        .or_default()
                        .insert(host.clone(), until);
                }
                None
            }
            HostMessage::RunUpdate { run_id, update } => {
                self.update(host, run_id, update).await?;
                None
            }
            HostMessage::ReleaseRun {
                run_id,
                reason,
                checkpoint: _,
            } => {
                self.release(host, run_id, reason).await?;
                None
            }
            _ => None,
        };
        self.wake.notify_one();
        Ok(answer)
    }

    /// Leases `run_id` to `host`: one it holds, or, when `offered`, one pending it was
    /// offered. Anything else is withdrawn.
    async fn lease(
        &self,
        host: &HostId,
        run_id: RunId,
        offered: bool,
    ) -> anyhow::Result<HubMessage> {
        let until = self.now() + LEASE;
        let holder = host.clone();
        let id = run_id.clone();
        let leased = blocking(&self.store, move |store| {
            let Some(mut run) = store.run(&id)? else {
                return Ok(false);
            };
            let holds = run.state == RunState::Running && run.host_id.as_ref() == Some(&holder);
            let takes = offered && run.state == RunState::Pending;
            if !holds && !takes {
                return Ok(false);
            }
            if takes {
                run.state = RunState::Running;
                run.host_id = Some(holder);
                run.session_id = None;
            }
            run.lease_until = Some(until);
            store.put_run(&run)
        })
        .await?;
        Ok(if leased {
            HubMessage::RunLease { run_id, until }
        } else {
            HubMessage::RunWithdrawn { run_id }
        })
    }

    /// Records what `host` reports of a run it holds.
    async fn update(&self, host: &HostId, run_id: RunId, update: RunUpdate) -> anyhow::Result<()> {
        let (holder, now) = (host.clone(), self.now());
        blocking(&self.store, move |store| {
            let Some(mut run) = store.run(&run_id)? else {
                return Ok(());
            };
            if run.state != RunState::Running || run.host_id.as_ref() != Some(&holder) {
                return Ok(());
            }
            match update {
                RunUpdate::Started { session_id } => run.session_id = Some(session_id),
                RunUpdate::Done => end(&mut run, RunState::Done, now, None),
                RunUpdate::Failed { message } => {
                    end(&mut run, RunState::Failed, now, Some(message));
                }
            }
            store.put_run(&run)?;
            Ok(())
        })
        .await
    }

    /// Puts a run `host` gives back up for another host.
    async fn release(
        &self,
        host: &HostId,
        run_id: RunId,
        reason: ReleaseReason,
    ) -> anyhow::Result<()> {
        let holder = host.clone();
        let id = run_id.clone();
        let released = blocking(&self.store, move |store| {
            let Some(mut run) = store.run(&id)? else {
                return Ok(false);
            };
            if run.state != RunState::Running || run.host_id.as_ref() != Some(&holder) {
                return Ok(false);
            }
            run.state = RunState::Pending;
            run.session_id = None;
            run.lease_until = None;
            store.put_run(&run)
        })
        .await?;
        if released {
            info!(%run_id, host_id = %host, ?reason, "a host released a run");
            let until = tokio::time::Instant::now() + DECLINED_FOR;
            self.lock()
                .declined
                .entry(run_id)
                .or_default()
                .insert(host.clone(), until);
        }
        Ok(())
    }

    /// Answers a schedule command from `by`, whom [`crate::auth::authorize`] let through.
    pub(crate) async fn command(
        &self,
        by: &UserId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let now = self.now();
        let result = match command {
            CommandBody::AddSchedule { spec } => {
                validate(&spec)?;
                let schedule = Schedule {
                    schedule_id: ScheduleId::new(ulid::Ulid::generate().to_string()),
                    spec,
                    paused: false,
                    created_by: by.clone(),
                    created_at: now,
                };
                let id = schedule.schedule_id.clone();
                info!(schedule_id = %id, name = %schedule.spec.name, "job scheduled");
                self.store_call(move |store| {
                    store.add_schedule(&schedule)?;
                    detail(store, &id, now)
                })
                .await?
            }
            CommandBody::ListSchedules => {
                let schedules = self.store_call(move |store| summaries(store, now)).await?;
                return Ok(CommandResult::Schedules { schedules });
            }
            CommandBody::GetSchedule { schedule_id } => {
                return self
                    .store_call(move |store| detail(store, &schedule_id, now))
                    .await?
                    .ok_or_else(no_job);
            }
            CommandBody::EditSchedule { schedule_id, spec } => {
                validate(&spec)?;
                let cron = matches!(spec.when, ScheduleTime::Cron(_));
                let id = schedule_id.clone();
                let edited = self
                    .store_call(move |store| {
                        if !store.edit_schedule(&id, &spec)? {
                            return Ok(None);
                        }
                        detail(store, &id, now)
                    })
                    .await?;
                if edited.is_some() && cron {
                    self.lock().since.insert(schedule_id, now);
                }
                edited
            }
            CommandBody::PauseSchedule {
                schedule_id,
                paused,
            } => {
                let id = schedule_id.clone();
                let changed = self
                    .store_call(move |store| {
                        if !store.pause_schedule(&id, paused)? {
                            return Ok(None);
                        }
                        detail(store, &id, now)
                    })
                    .await?;
                if changed.is_some() && !paused {
                    self.lock().since.insert(schedule_id, now);
                }
                changed
            }
            CommandBody::RunSchedule { schedule_id } => {
                let run = self
                    .store_call(move |store| {
                        let Some(job) = store.schedule(&schedule_id)? else {
                            return Ok(None);
                        };
                        fire(store, &job, now, now).map(Some)
                    })
                    .await?
                    .ok_or_else(no_job)?;
                self.wake.notify_one();
                return Ok(CommandResult::ScheduleRun { run });
            }
            CommandBody::DeleteSchedule { schedule_id } => {
                let id = schedule_id.clone();
                let runs = self
                    .store_call(move |store| {
                        let runs = store.runs(&id)?;
                        Ok(store.delete_schedule(&id)?.then_some(runs))
                    })
                    .await?
                    .ok_or_else(no_job)?;
                info!(%schedule_id, "job deleted");
                // An offer of its run is taken back; a run already started carries on as a
                // session of its own.
                for run in runs.iter().filter(|run| run.state == RunState::Pending) {
                    self.withdraw(&run.run_id, None);
                }
                self.lock().since.remove(&schedule_id);
                self.wake.notify_one();
                return Ok(CommandResult::Applied);
            }
            _ => {
                return Err(error(
                    ErrorCode::BadRequest,
                    "not a schedule command".into(),
                ));
            }
        };
        self.wake.notify_one();
        result.ok_or_else(no_job)
    }

    /// Runs `call` on the store, failing as an internal error.
    async fn store_call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&mut HubStore) -> super::store::Result<T> + Send + 'static,
    ) -> Result<T, ErrorInfo> {
        blocking(&self.store, call).await.map_err(|err| {
            warn!("the scheduled jobs failed: {err:#}");
            error(ErrorCode::Internal, "cannot read the hub database".into())
        })
    }
}

/// What a job's runs need of their host.
fn work_of(spec: &ScheduleSpec) -> Work<'_> {
    Work {
        project_id: &spec.project_id,
        provider: spec.provider.as_ref(),
        needs: &spec.needs,
    }
}

/// What a turn of the clock left to do.
struct Advanced {
    /// The runs it ended, each with the host that held it.
    ended: Vec<(RunId, Option<HostId>)>,
    /// Every run still pending, with its job, oldest first.
    pending: Vec<(Schedule, ScheduleRun)>,
}

/// Fires due jobs and ends the runs whose time ran out, as of `now`; fires of a job before
/// its time in `since` are not caught up.
fn advance(
    store: &mut HubStore,
    now: Timestamp,
    since: &HashMap<ScheduleId, Timestamp>,
) -> super::store::Result<Advanced> {
    let jobs = store.schedules()?;
    for job in jobs.iter().filter(|job| !job.paused) {
        let last = store
            .runs(&job.schedule_id)?
            .first()
            .map(|run| run.fired_at);
        let base = [
            Some(job.created_at),
            last,
            since.get(&job.schedule_id).copied(),
        ]
        .into_iter()
        .flatten()
        .max();
        let after = match job.spec.when {
            // A one-shot job fires once, however late, unless resumed past its time.
            ScheduleTime::At(_) => [last, since.get(&job.schedule_id).copied()]
                .into_iter()
                .flatten()
                .max(),
            ScheduleTime::Cron(_) => base,
        };
        match due_fire(&job.spec.when, &job.spec.timezone, after, now) {
            Ok(Some(fired_at)) => {
                let run = fire(store, job, fired_at, now)?;
                info!(schedule_id = %job.schedule_id, run_id = %run.run_id, state = ?run.state, "job fired");
            }
            Ok(None) => {}
            Err(err) => {
                warn!(schedule_id = %job.schedule_id, "cannot tell when the job fires: {err}")
            }
        }
    }
    let jobs: HashMap<ScheduleId, Schedule> = jobs
        .into_iter()
        .map(|job| (job.schedule_id.clone(), job))
        .collect();
    let mut ended = Vec::new();
    let mut pending = Vec::new();
    for mut run in store.active_runs()? {
        let Some(job) = jobs.get(&run.schedule_id) else {
            continue;
        };
        let deadline =
            SignedDuration::from_secs(i64::try_from(job.spec.deadline_secs).unwrap_or(i64::MAX));
        match run.state {
            RunState::Pending
                if run
                    .fired_at
                    .saturating_add(deadline)
                    .is_ok_and(|end| end <= now) =>
            {
                info!(run_id = %run.run_id, "no host took the run before its deadline");
                end(&mut run, RunState::Missed, now, None);
                store.put_run(&run)?;
                ended.push((run.run_id, None));
            }
            RunState::Pending => pending.push((job.clone(), run)),
            RunState::Running if run.lease_until.is_some_and(|until| until <= now) => {
                info!(run_id = %run.run_id, "the run's host stopped renewing its lease");
                let host = run.host_id.clone();
                end(
                    &mut run,
                    RunState::Failed,
                    now,
                    Some("its machine stopped renewing its lease".into()),
                );
                store.put_run(&run)?;
                ended.push((run.run_id, host));
            }
            _ => {}
        }
    }
    Ok(Advanced { ended, pending })
}

/// Records a run of `job` fired at `fired_at`: pending, or skipped while the job's previous
/// run is pending or running.
fn fire(
    store: &mut HubStore,
    job: &Schedule,
    fired_at: Timestamp,
    now: Timestamp,
) -> super::store::Result<ScheduleRun> {
    let active = store
        .runs(&job.schedule_id)?
        .iter()
        .any(|run| !run.state.is_final());
    let mut run = ScheduleRun {
        run_id: RunId::new(ulid::Ulid::generate().to_string()),
        schedule_id: job.schedule_id.clone(),
        fired_at,
        state: RunState::Pending,
        host_id: None,
        session_id: None,
        lease_until: None,
        ended_at: None,
        message: None,
    };
    if active {
        end(
            &mut run,
            RunState::Skipped,
            now,
            Some("the job's previous run was still active".into()),
        );
    }
    store.put_run(&run)?;
    Ok(run)
}

/// Ends `run` in `state` at `now`.
fn end(run: &mut ScheduleRun, state: RunState, now: Timestamp, message: Option<String>) {
    run.state = state;
    run.ended_at = Some(now);
    run.lease_until = None;
    run.message = message;
}

/// Every job with its next fire and latest run, ordered by name, then id.
fn summaries(store: &mut HubStore, now: Timestamp) -> super::store::Result<Vec<ScheduleSummary>> {
    store
        .schedules()?
        .into_iter()
        .map(|job| {
            let runs = store.runs(&job.schedule_id)?;
            Ok(summary(job, runs.into_iter().next(), now))
        })
        .collect()
}

/// A job's `schedule` answer: it with its runs, newest first; `None` without the job.
fn detail(
    store: &mut HubStore,
    id: &ScheduleId,
    now: Timestamp,
) -> super::store::Result<Option<CommandResult>> {
    let Some(job) = store.schedule(id)? else {
        return Ok(None);
    };
    let runs = store.runs(id)?;
    Ok(Some(CommandResult::Schedule {
        schedule: Box::new(summary(job, runs.first().cloned(), now)),
        runs,
    }))
}

fn summary(job: Schedule, last_run: Option<ScheduleRun>, now: Timestamp) -> ScheduleSummary {
    let next_fire = match (&job.spec.when, job.paused) {
        (_, true) => None,
        (ScheduleTime::At(at), false) => {
            let fired = last_run.as_ref().is_some_and(|run| run.fired_at >= *at);
            (!fired).then_some(*at)
        }
        (ScheduleTime::Cron(_), false) => {
            next_fire(&job.spec.when, &job.spec.timezone, now).unwrap_or_default()
        }
    };
    ScheduleSummary {
        schedule: job,
        next_fire,
        last_run,
    }
}

/// When a job on `when`, in `timezone`, fires next after `after`; `None` for a one-shot job
/// whose time is past.
pub(crate) fn next_fire(
    when: &ScheduleTime,
    timezone: &str,
    after: Timestamp,
) -> Result<Option<Timestamp>, String> {
    match when {
        ScheduleTime::At(at) => Ok((*at > after).then_some(*at)),
        ScheduleTime::Cron(cron) => {
            let next = crontab(cron, timezone)?
                .find_next(cronexpr::MakeTimestamp(after))
                .map_err(|err| err.to_string())?;
            Ok(Some(next.timestamp()))
        }
    }
}

/// The fire a job on `when`, in `timezone`, is due for at `now`, if any: the latest of its
/// fire times after `after`, its last fire, up to `now`, so many missed fires are one. A
/// one-shot job is due once its time came, unless it fired at or after it; `after` absent,
/// it never fired.
pub(crate) fn due_fire(
    when: &ScheduleTime,
    timezone: &str,
    after: Option<Timestamp>,
    now: Timestamp,
) -> Result<Option<Timestamp>, String> {
    match when {
        ScheduleTime::At(at) => {
            Ok((*at <= now && after.is_none_or(|after| after < *at)).then_some(*at))
        }
        ScheduleTime::Cron(cron) => {
            let Some(after) = after else {
                return Ok(None);
            };
            let crontab = crontab(cron, timezone)?;
            let first = crontab
                .find_next(cronexpr::MakeTimestamp(after))
                .map_err(|err| err.to_string())?
                .timestamp();
            if first > now {
                return Ok(None);
            }
            // The latest fire up to now; looked for in the last two days first, as a hub is
            // rarely down longer, so a frequent job's long downtime is not walked minute by
            // minute. A job that fires more rarely is walked from its first fire.
            let recent = now
                .checked_sub(SignedDuration::from_hours(48))
                .unwrap_or(after)
                .max(first);
            let latest = match latest_fire(&crontab, recent, now)? {
                Some(latest) => latest,
                None => latest_fire(&crontab, first, now)?.unwrap_or(first),
            };
            Ok(Some(latest))
        }
    }
}

/// The latest fire of `crontab` after `after`, up to `now`.
fn latest_fire(
    crontab: &cronexpr::Crontab,
    after: Timestamp,
    now: Timestamp,
) -> Result<Option<Timestamp>, String> {
    let mut latest = None;
    for fire in crontab
        .iter_after(cronexpr::MakeTimestamp(after))
        .map_err(|err| err.to_string())?
    {
        let fire = fire.map_err(|err| err.to_string())?.timestamp();
        if fire > now {
            break;
        }
        latest = Some(fire);
    }
    Ok(latest)
}

/// `cron`, a 5-field expression, read in `timezone`.
fn crontab(cron: &str, timezone: &str) -> Result<cronexpr::Crontab, String> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "`{cron}` is not a cron expression of 5 fields: minute, hour, day of month, month, \
             day of week"
        ));
    }
    cronexpr::parse_crontab(&format!("{} {timezone}", fields.join(" ")))
        .map_err(|err| format!("`{cron}` is not a cron expression herder reads: {err}"))
}

/// Refuses a job herder cannot run: an empty name or prompt, a name of several lines, an
/// unknown timezone, a cron expression that is not 5 fields, or no deadline.
pub(crate) fn validate(spec: &ScheduleSpec) -> Result<(), ErrorInfo> {
    let bad = |message: String| Err(error(ErrorCode::BadRequest, message));
    if spec.name.trim().is_empty() || spec.name.contains('\n') {
        return bad("a job needs a name, on one line".into());
    }
    if spec.prompt.trim().is_empty() {
        return bad("a job needs a prompt".into());
    }
    if jiff::tz::TimeZone::get(&spec.timezone).is_err() {
        return bad(format!(
            "{} is not an IANA timezone, such as Europe/Vilnius",
            spec.timezone
        ));
    }
    if let ScheduleTime::Cron(cron) = &spec.when {
        crontab(cron, &spec.timezone).map_err(|message| error(ErrorCode::BadRequest, message))?;
    }
    if spec.deadline_secs == 0 {
        return bad("a job's deadline is at least a second".into());
    }
    Ok(())
}

/// Whether the host whose latest facts are `facts` may run `work`: one of `owners`, the hub's
/// owners, owns it, Run work from hub is on, and it has the project, what the work needs and
/// a usable account of its provider.
pub(crate) fn eligible(facts: &HostFacts, owners: &[PersonId], work: Work<'_>) -> bool {
    facts.run_hub_work
        && facts.owners.iter().any(|owner| owners.contains(owner))
        && facts.projects.contains(work.project_id)
        && work.needs.iter().all(|need| match need {
            Need::Macos => facts.os == "macos",
            Need::Linux => facts.os == "linux",
            Need::Xcode => facts.xcode,
        })
        && headroom(facts, work.provider).is_some()
}

/// The headroom of the host's best usable account of `provider`, or of any provider when
/// absent; `None` when it has none. An account whose headroom is unknown counts as 0, so a
/// host that knows it has room comes first.
fn headroom(facts: &HostFacts, provider: Option<&Provider>) -> Option<u8> {
    facts
        .accounts
        .iter()
        .filter(|account| provider.is_none_or(|p| *p == account.provider))
        .filter(|account| facts.providers.contains(&account.provider))
        .filter(|account| account.headroom != Some(0))
        .map(|account| account.headroom.unwrap_or(0))
        .max()
}

/// Picks the host to run `work` among `hosts`, each with its latest facts: an [`eligible`]
/// one, with the most account headroom, then the fewest running sessions; `None` when none
/// is eligible.
pub(crate) fn place<'a>(
    hosts: impl IntoIterator<Item = (&'a HostId, &'a HostFacts)>,
    owners: &[PersonId],
    work: Work<'_>,
) -> Option<HostId> {
    hosts
        .into_iter()
        .filter(|(_, facts)| eligible(facts, owners, work))
        .max_by(|(a_id, a), (b_id, b)| {
            headroom(a, work.provider)
                .cmp(&headroom(b, work.provider))
                .then(b.running_sessions.cmp(&a.running_sessions))
                // The same choice every time among equals.
                .then(b_id.as_str().cmp(a_id.as_str()))
        })
        .map(|(host, _)| host.clone())
}

/// `requested`, but no more than `max`.
pub(crate) fn cap_permission(requested: PermissionMode, max: PermissionMode) -> PermissionMode {
    let rank = |mode: PermissionMode| match mode {
        PermissionMode::ReadOnly => 0,
        PermissionMode::Ask => 1,
        PermissionMode::AutoEdit => 2,
        PermissionMode::FullAccess => 3,
    };
    if rank(requested) <= rank(max) {
        requested
    } else {
        max
    }
}

fn no_job() -> ErrorInfo {
    error(ErrorCode::NotFound, "no such scheduled job".into())
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{AccountHeadroom, AccountId, DEFAULT_SCHEDULE_DEADLINE_SECS};

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn cron(expr: &str) -> ScheduleTime {
        ScheduleTime::Cron(expr.into())
    }

    fn alice() -> PersonId {
        PersonId::new("alice")
    }

    fn project() -> ProjectId {
        ProjectId::new("github.com/org/app")
    }

    fn facts(headroom: Option<u8>, running: u32) -> HostFacts {
        HostFacts {
            os: "linux".into(),
            arch: "x86_64".into(),
            xcode: false,
            providers: vec![Provider::Claude],
            accounts: vec![AccountHeadroom {
                account_id: AccountId::new("main"),
                provider: Provider::Claude,
                headroom,
            }],
            projects: vec![project()],
            running_sessions: running,
            owners: vec![alice()],
            run_hub_work: true,
            max_permission: PermissionMode::FullAccess,
        }
    }

    fn work<'a>(
        provider: Option<&'a Provider>,
        needs: &'a [Need],
        project: &'a ProjectId,
    ) -> Work<'a> {
        Work {
            project_id: project,
            provider,
            needs,
        }
    }

    #[test]
    fn a_cron_job_fires_in_its_timezone() {
        let nightly = cron("0 3 * * *");
        assert_eq!(
            next_fire(&nightly, "Europe/Vilnius", at("2027-01-14T12:00:00Z")).unwrap(),
            Some(at("2027-01-15T01:00:00Z")),
        );
        assert_eq!(
            next_fire(&nightly, "UTC", at("2027-01-14T12:00:00Z")).unwrap(),
            Some(at("2027-01-15T03:00:00Z")),
        );
        let once = ScheduleTime::At(at("2027-01-15T09:30:00Z"));
        assert_eq!(
            next_fire(&once, "UTC", at("2027-01-14T12:00:00Z")).unwrap(),
            Some(at("2027-01-15T09:30:00Z"))
        );
        assert_eq!(
            next_fire(&once, "UTC", at("2027-01-16T00:00:00Z")).unwrap(),
            None
        );
    }

    #[test]
    fn fires_missed_while_down_collapse_into_the_latest() {
        let every_five = cron("*/5 * * * *");
        let last = Some(at("2027-01-15T01:00:00Z"));
        assert_eq!(
            due_fire(&every_five, "UTC", last, at("2027-01-15T01:04:59Z")).unwrap(),
            None,
            "not due before its next fire"
        );
        assert_eq!(
            due_fire(&every_five, "UTC", last, at("2027-01-15T01:05:00Z")).unwrap(),
            Some(at("2027-01-15T01:05:00Z"))
        );
        assert_eq!(
            due_fire(&every_five, "UTC", last, at("2027-01-15T04:07:00Z")).unwrap(),
            Some(at("2027-01-15T04:05:00Z")),
            "three hours of fires are one, at the latest"
        );
        assert_eq!(
            due_fire(&every_five, "UTC", last, at("2027-01-25T04:07:00Z")).unwrap(),
            Some(at("2027-01-25T04:05:00Z")),
            "so are ten days of them"
        );
        let yearly = cron("0 0 1 1 *");
        assert_eq!(
            due_fire(
                &yearly,
                "UTC",
                Some(at("2025-06-01T00:00:00Z")),
                at("2027-01-15T00:00:00Z")
            )
            .unwrap(),
            Some(at("2027-01-01T00:00:00Z")),
            "a rare fire older than two days is found too"
        );
    }

    #[test]
    fn a_one_shot_job_fires_once() {
        let once = ScheduleTime::At(at("2027-01-15T09:30:00Z"));
        assert_eq!(
            due_fire(&once, "UTC", None, at("2027-01-15T09:29:00Z")).unwrap(),
            None
        );
        assert_eq!(
            due_fire(&once, "UTC", None, at("2027-01-15T12:00:00Z")).unwrap(),
            Some(at("2027-01-15T09:30:00Z")),
            "however late"
        );
        assert_eq!(
            due_fire(
                &once,
                "UTC",
                Some(at("2027-01-15T09:30:00Z")),
                at("2027-01-15T12:00:00Z")
            )
            .unwrap(),
            None,
            "not again"
        );
        assert_eq!(
            due_fire(
                &once,
                "UTC",
                Some(at("2027-01-15T10:00:00Z")),
                at("2027-01-15T12:00:00Z")
            )
            .unwrap(),
            None,
            "nor once resumed past its time"
        );
    }

    #[test]
    fn a_job_herder_cannot_run_is_refused() {
        let good = ScheduleSpec {
            name: "Nightly".into(),
            prompt: "Fix things.".into(),
            when: cron("0 3 * * *"),
            timezone: "Europe/Vilnius".into(),
            project_id: project(),
            provider: None,
            model: None,
            needs: Vec::new(),
            deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
        };
        assert!(validate(&good).is_ok());
        let refusals = [
            ScheduleSpec {
                name: " ".into(),
                ..good.clone()
            },
            ScheduleSpec {
                name: "a\nb".into(),
                ..good.clone()
            },
            ScheduleSpec {
                prompt: String::new(),
                ..good.clone()
            },
            ScheduleSpec {
                timezone: "Mars/Olympus".into(),
                ..good.clone()
            },
            ScheduleSpec {
                when: cron("0 3 * *"),
                ..good.clone()
            },
            ScheduleSpec {
                when: cron("0 0 3 * * *"),
                ..good.clone()
            },
            ScheduleSpec {
                when: cron("61 3 * * *"),
                ..good.clone()
            },
            ScheduleSpec {
                deadline_secs: 0,
                ..good.clone()
            },
        ];
        for spec in refusals {
            assert_eq!(
                validate(&spec).unwrap_err().code,
                ErrorCode::BadRequest,
                "{spec:?}"
            );
        }
    }

    #[test]
    fn only_an_owners_host_with_the_switch_on_and_what_the_work_needs_is_eligible() {
        let project = project();
        let any = work(None, &[], &project);
        assert!(eligible(&facts(None, 0), &[alice()], any));
        let refused = [
            HostFacts {
                run_hub_work: false,
                ..facts(None, 0)
            },
            HostFacts {
                owners: vec![PersonId::new("bob")],
                ..facts(None, 0)
            },
            HostFacts {
                projects: Vec::new(),
                ..facts(None, 0)
            },
            HostFacts {
                providers: Vec::new(),
                ..facts(None, 0)
            },
            facts(Some(0), 0),
        ];
        for host in &refused {
            assert!(!eligible(host, &[alice()], any), "{host:?}");
        }
        assert!(!eligible(&facts(None, 0), &[PersonId::new("bob")], any));
        let codex = Provider::Codex;
        assert!(!eligible(
            &facts(None, 0),
            &[alice()],
            work(Some(&codex), &[], &project)
        ));
        assert!(!eligible(
            &facts(None, 0),
            &[alice()],
            work(None, &[Need::Macos], &project)
        ));
        let mac = HostFacts {
            os: "macos".into(),
            xcode: true,
            ..facts(None, 0)
        };
        assert!(eligible(
            &mac,
            &[alice()],
            work(None, &[Need::Macos, Need::Xcode], &project)
        ));
        assert!(!eligible(
            &mac,
            &[alice()],
            work(None, &[Need::Linux], &project)
        ));
    }

    #[test]
    fn placement_prefers_headroom_then_fewer_running_sessions() {
        let project = project();
        let any = work(None, &[], &project);
        let (a, b, c) = (HostId::new("a"), HostId::new("b"), HostId::new("c"));
        let hosts = [
            (a.clone(), facts(Some(30), 0)),
            (b.clone(), facts(Some(80), 5)),
            (
                c.clone(),
                HostFacts {
                    run_hub_work: false,
                    ..facts(Some(100), 0)
                },
            ),
        ];
        let pick = |hosts: &[(HostId, HostFacts)]| {
            place(hosts.iter().map(|(h, f)| (h, f)), &[alice()], any)
        };
        assert_eq!(pick(&hosts), Some(b.clone()));
        let even = [
            (a.clone(), facts(Some(80), 1)),
            (b.clone(), facts(Some(80), 5)),
        ];
        assert_eq!(pick(&even), Some(a.clone()));
        let unknown = [(a.clone(), facts(None, 0)), (b.clone(), facts(Some(10), 3))];
        assert_eq!(pick(&unknown), Some(b), "known room comes before unknown");
        assert_eq!(pick(&hosts[2..]), None);
    }

    #[test]
    fn a_host_caps_the_permission_of_its_work() {
        assert_eq!(
            cap_permission(PermissionMode::FullAccess, PermissionMode::AutoEdit),
            PermissionMode::AutoEdit
        );
        assert_eq!(
            cap_permission(PermissionMode::Ask, PermissionMode::FullAccess),
            PermissionMode::Ask
        );
    }
}
