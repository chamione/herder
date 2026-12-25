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
//! - records `missed` a pending run no host took before the job's deadline;
//! - takes a running run from a host that stopped renewing its lease, as it slept or lost its
//!   connection, and puts it up for another host, which continues it from its last pushed
//!   checkpoint ([`checkpoint::run_ref`]): a takeover. The old host is told it lost the run,
//!   and stops its session; a run handed over is `failed` once its deadline passes;
//! - offers each pending run that has no open offer to one eligible host ([`place`]). A host
//!   that declines, or does not answer within [`OFFER_TIMEOUT`], is passed over for that run
//!   for [`DECLINED_FOR`].
//!
//! A host takes a run with `accept_run` and gets a lease of [`LEASE`], which it renews; it
//! reports the run's session started, done or failed with `run_update`. A run it releases,
//! having run out of accounts, goes to another host as a takeover; the host that released it
//! gets no work until it next reports its facts, so not before its accounts have room again.
//! Each handover is noted in the run's `message`.
//!
//! Scheduled jobs is an integration of the hub, off until an owner turns it on
//! (`set_scheduled_jobs`). While it is off the clock fires nothing, ends nothing and offers
//! nothing, every schedule command is refused, and no child is placed; turning it on catches
//! up no fire from before. Work goes only to a connected host one of the hub's owners owns,
//! that is marked 24/7, has the job's project, meets its needs and has a usable account of its
//! provider ([`eligible`], [`Machines::AlwaysOn`]).
//!
//! A Basecamp or Jira task's run (`docs/specs/trackers.md`) is a run like a job's, made by
//! [`super::tasks`]: placed, leased and taken over the same way, acting for the person it
//! names. It has no deadline, and it is offered while its tracker's integration is on,
//! whatever Scheduled jobs' switch says. Its start and end go to [`super::tasks`] to write
//! back on the task ([`TaskRunEvent`]).
//!
//! The same placement serves the hub's other work over another set of machines
//! ([`Machines`]): personal agents go to the same 24/7 machines, and a session a person asks
//! for on the best machine to a 24/7 machine they are on, or any they are on while none of
//! those is marked.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, HostFacts, HostId, HostMessage, HubMessage,
    Need, PermissionMode, PersonId, ProjectId, Provider, ReleaseReason, Role, RunFor, RunId,
    RunOffer, RunState, RunUpdate, Schedule, ScheduleId, ScheduleRun, ScheduleSpec,
    ScheduleSummary, ScheduleTime, ScheduledJobs, Timestamp, Tracker, UserId, WaitReason,
};
use jiff::SignedDuration;
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, TimeZone};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::store::TaskRunSpec;
use super::{HubStore, blocking};
use crate::auth::Auth;
use crate::fanout::Fanout;
use crate::worktree::checkpoint;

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

/// Why every schedule command, and every child with `needs`, is refused while the
/// integration is off.
pub(crate) const OFF: &str = "Scheduled jobs is off on this hub: an owner turns it on in the \
                              herder app, under Integrations, and marks the machines that run \
                              its jobs 24/7 on their pages";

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
    /// Told of each run a host reports ended, with its job.
    ended: OnceLock<mpsc::UnboundedSender<(Schedule, ScheduleRun)>>,
    /// Told of each tracker task's run a host reports started or ended.
    task_runs: OnceLock<mpsc::UnboundedSender<TaskRunEvent>>,
}

/// What a host reported of a tracker task's run (P42.5), for the hub's tasks to write back.
#[derive(Clone, Debug)]
pub(crate) enum TaskRunEvent {
    /// Its session started, which the run now names.
    Started(ScheduleRun),
    /// It ended, done or failed.
    Ended(ScheduleRun),
}

/// A pending run with what it runs: a job's, or a tracker task's.
enum Pending {
    Job(Schedule),
    Task(TaskRunSpec),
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
    /// Since when the Scheduled jobs integration is on, as kept in the store; `None` while
    /// off. Fires before it are not caught up.
    enabled_at: Option<Timestamp>,
}

/// The machines a piece of the hub's work may go to; the placement rules within them are the
/// same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Machines {
    /// The connected machines marked 24/7 that one of the hub's owners owns: scheduled runs,
    /// children with `needs` and personal agents.
    AlwaysOn,
    /// The connected machines the person the work runs as is an owner or member of: those
    /// marked 24/7 while any is connected, else every one ([`Machines::narrowed`]). Sessions
    /// on the best machine, and those a personal agent starts.
    Usable,
    /// The connected machines marked 24/7 that the person the work runs as is an owner or
    /// member of: what [`Machines::Usable`] narrows to while any of them is connected.
    UsableAlwaysOn,
}

impl Machines {
    /// `self`, with [`Machines::Usable`] narrowed to [`Machines::UsableAlwaysOn`] when any of
    /// `hosts`, each the latest facts of a connected host, is marked 24/7 and has the person
    /// `work` runs as on it.
    pub(crate) fn narrowed<'a>(
        self,
        hosts: impl IntoIterator<Item = &'a HostFacts>,
        work: Work<'_>,
    ) -> Self {
        let marked = || {
            hosts
                .into_iter()
                .any(|facts| facts.always_on && has_person(facts, work))
        };
        if self == Self::Usable && marked() {
            Self::UsableAlwaysOn
        } else {
            self
        }
    }
}

/// Why [`Schedules::place_now`] placed no work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unplaced {
    /// The Scheduled jobs integration is off.
    Off,
    /// A connected host fits, but has no account with room now.
    Busy,
    /// No connected host fits.
    NoHost,
}

/// A connected host.
struct Connected {
    id: u64,
    /// What it last reported; it gets no work before it reports any.
    facts: Option<HostFacts>,
    /// Whether it released a run as it ran out of accounts since it last reported its facts;
    /// it gets no work until it reports them again.
    exhausted: bool,
    /// Its connection's queue of messages to send it.
    sender: mpsc::UnboundedSender<HubMessage>,
}

/// An offer sent to a host and not answered yet.
struct Offer {
    host: HostId,
    until: tokio::time::Instant,
}

/// What a piece of the hub's work needs of the host that runs it: a scheduled run, a child on
/// another machine (P36.5), or a session a person asked for on the best machine (P39.1).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Work<'a> {
    /// The project it works on; the host must have a clone of it. Absent for a chat, such as a
    /// personal agent, which any host runs.
    pub(crate) project_id: Option<&'a ProjectId>,
    /// The provider it runs on; absent takes any the host has a usable account of.
    pub(crate) provider: Option<&'a Provider>,
    /// What the host must be or have besides.
    pub(crate) needs: &'a [Need],
    /// The person it runs as, who must be an owner or member of the host; absent for work
    /// that runs as the host's first owner.
    pub(crate) person: Option<&'a PersonId>,
    /// What its first prompt carries, which the host must take.
    pub(crate) carries: Carries,
}

/// What a placed session's first prompt carries besides its text.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Carries {
    pub(crate) images: bool,
    pub(crate) files: bool,
}

impl Schedules {
    /// The hub's scheduled jobs in `store`, with the integration as it keeps it; off when it
    /// cannot be read.
    pub(crate) fn new(store: Arc<Mutex<HubStore>>, auth: Arc<Auth>, fanout: Arc<Fanout>) -> Self {
        let kept = store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .scheduled_jobs();
        let enabled_at = kept.unwrap_or_else(|err| {
            warn!("cannot read the Scheduled jobs integration, so it is off: {err:#}");
            None
        });
        let state = State {
            enabled_at,
            ..State::default()
        };
        Self {
            store,
            auth,
            fanout,
            clock: OnceLock::new(),
            ended: OnceLock::new(),
            task_runs: OnceLock::new(),
            wake: Notify::new(),
            state: Mutex::new(state),
        }
    }

    /// Tells the time by `clock` from now on; once, before the clock runs.
    pub(crate) fn use_clock(&self, clock: Clock) -> anyhow::Result<()> {
        self.clock
            .set(clock)
            .map_err(|_| anyhow::anyhow!("the hub's clock is set already"))
    }

    /// The time scheduled and tracker task runs are told by.
    pub(crate) fn now(&self) -> Timestamp {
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
        let (since, enabled_at) = self.since();
        // Off, the clock fires, ends and offers no job's run; a tracker task's runs go on while
        // its tracker's integration is on.
        let Advanced { ended, pending } = blocking(&self.store, move |store| {
            advance(store, now, enabled_at, &since)
        })
        .await?;
        for (run_id, host) in ended {
            self.withdraw(&run_id, host.as_ref());
        }
        self.dispatch(pending);
        self.publish().await;
        Ok(())
    }

    /// The time each resumed or edited job fires from again, and since when the integration is
    /// on, `None` while off.
    fn since(&self) -> (HashMap<ScheduleId, Timestamp>, Option<Timestamp>) {
        let state = self.lock();
        (state.since.clone(), state.enabled_at)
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

    /// Offers each of `pending`, with what it runs, that has no open offer to the host
    /// [`place`] picks, if any. [`advance`] left out the runs whose integration is off.
    fn dispatch(&self, pending: Vec<(Pending, ScheduleRun)>) {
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
        for (what, run) in &pending {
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
                .filter(|(host, connected)| !passed.contains_key(*host) && !connected.exhausted)
                .filter_map(|(host, connected)| Some((host, connected.facts.as_ref()?)));
            let work = match what {
                Pending::Job(job) => work_of(&job.spec),
                Pending::Task(spec) => Work {
                    project_id: Some(&spec.project_id),
                    provider: spec.provider.as_ref(),
                    needs: &[],
                    person: Some(&spec.person_id),
                    carries: Carries::default(),
                },
            };
            let Some(host) = place(candidates, &owners, Machines::AlwaysOn, work) else {
                continue;
            };
            let Some(connected) = hosts.get(&host) else {
                continue;
            };
            let cap = connected
                .facts
                .as_ref()
                .map_or(PermissionMode::FullAccess, |facts| facts.max_permission);
            // A run another host held is a takeover, from its last pushed checkpoint.
            let checkpoint = run
                .host_id
                .as_ref()
                .map(|_| checkpoint::run_ref(&run.run_id));
            let offer = match what {
                Pending::Job(job) => RunOffer {
                    run_id: run.run_id.clone(),
                    run_for: RunFor::Job(job.schedule_id.clone()),
                    name: job.spec.name.clone(),
                    prompt: job.spec.prompt.clone(),
                    project_id: job.spec.project_id.clone(),
                    provider: job.spec.provider.clone(),
                    model: job.spec.model.clone(),
                    account_id: None,
                    permission: cap_permission(PermissionMode::FullAccess, cap),
                    person: None,
                    checkpoint,
                },
                // A task's run acts for the person it is for: the owner who made the project
                // connection, or who started it by hand.
                Pending::Task(spec) => RunOffer {
                    run_id: run.run_id.clone(),
                    run_for: run.run_for.clone(),
                    name: spec.title.clone(),
                    prompt: spec.prompt.clone(),
                    project_id: spec.project_id.clone(),
                    provider: spec.provider.clone(),
                    model: spec.model.clone(),
                    account_id: spec.account_id.clone(),
                    permission: cap_permission(spec.permission, cap),
                    person: Some(spec.person_id.clone()),
                    checkpoint,
                },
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
        let (since, enabled_at) = self.since();
        let enabled_at = enabled_at.unwrap_or(now);
        let listed = blocking(&self.store, move |store| {
            summaries(store, now, &since, enabled_at)
        });
        match listed.await {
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
                exhausted: false,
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
                let always_on = facts.always_on;
                let mut state = self.lock();
                if let Some(connected) = state.hosts.get_mut(host) {
                    connected.facts = Some(facts);
                    connected.exhausted = false;
                }
                // Offers to a machine no longer marked 24/7 are taken back; runs taken carry on.
                let unmarked: Vec<RunId> = state
                    .offers
                    .iter()
                    .filter(|(_, offer)| !always_on && offer.host == *host)
                    .map(|(run_id, _)| run_id.clone())
                    .collect();
                drop(state);
                for run_id in &unmarked {
                    self.withdraw(run_id, None);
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
                checkpoint,
            } => {
                debug!(%run_id, ?checkpoint, "a host pushed a released run's checkpoint");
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

    /// Records what `host` reports of a run it holds, and tells [`Self::on_run_end`] of a
    /// job's run that ended, and [`Self::on_task_run`] of a task's run that started or ended.
    async fn update(&self, host: &HostId, run_id: RunId, update: RunUpdate) -> anyhow::Result<()> {
        let (holder, now) = (host.clone(), self.now());
        let reported = blocking(&self.store, move |store| {
            let Some(mut run) = store.run(&run_id)? else {
                return Ok((None, None));
            };
            if run.state != RunState::Running || run.host_id.as_ref() != Some(&holder) {
                return Ok((None, None));
            }
            let ends = !matches!(update, RunUpdate::Started { .. });
            match update {
                RunUpdate::Started { session_id } => run.session_id = Some(session_id),
                RunUpdate::Done => end(&mut run, RunState::Done, now, None),
                RunUpdate::Failed { message } => {
                    end(&mut run, RunState::Failed, now, Some(message));
                }
            }
            store.put_run(&run)?;
            match run.run_for.schedule_id() {
                // A tracker task's run is in no job.
                None if ends => Ok((None, Some(TaskRunEvent::Ended(run)))),
                None => Ok((None, Some(TaskRunEvent::Started(run)))),
                Some(schedule_id) if ends => {
                    Ok((store.schedule(schedule_id)?.map(|job| (job, run)), None))
                }
                Some(_) => Ok((None, None)),
            }
        })
        .await?;
        // A job's run that ended, or what a task's run did.
        let (job_ended, task_run) = reported;
        if let (Some(ended), Some(tell)) = (job_ended, self.ended.get()) {
            let _ = tell.send(ended);
        }
        if let (Some(event), Some(tell)) = (task_run, self.task_runs.get()) {
            let _ = tell.send(event);
        }
        Ok(())
    }

    /// Tells `events` of each tracker task's run a host reports started or ended; once.
    pub(crate) fn on_task_run(&self, events: mpsc::UnboundedSender<TaskRunEvent>) {
        let _ = self.task_runs.set(events);
    }

    /// Looks for work now, as after a change: a task run just queued, say.
    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Tells `ended` of each run a host reports done or failed, with its job; once.
    pub(crate) fn on_run_end(&self, ended: mpsc::UnboundedSender<(Schedule, ScheduleRun)>) {
        let _ = self.ended.set(ended);
    }

    /// Whether `host` is connected now.
    pub(crate) fn connected(&self, host: &HostId) -> bool {
        self.lock().hosts.contains_key(host)
    }

    /// Puts a run `host` gives back up for another host, to take over. A host out of accounts
    /// gets no work until it next reports its facts; one stopping is passed over for the run
    /// for [`DECLINED_FOR`].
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
            let why = match reason {
                ReleaseReason::NoAccount => "it ran out of accounts",
                ReleaseReason::Stopping => "it was stopping",
            };
            hand_over(&mut run, format!("released by {holder}: {why}"));
            store.put_run(&run)
        })
        .await?;
        if released {
            info!(%run_id, host_id = %host, ?reason, "a host released a run");
            let mut state = self.lock();
            match reason {
                ReleaseReason::NoAccount => {
                    if let Some(connected) = state.hosts.get_mut(host) {
                        connected.exhausted = true;
                    }
                }
                ReleaseReason::Stopping => {
                    let until = tokio::time::Instant::now() + DECLINED_FOR;
                    state
                        .declined
                        .entry(run_id)
                        .or_default()
                        .insert(host.clone(), until);
                }
            }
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
        match command {
            CommandBody::GetScheduledJobs => return self.integration().await,
            CommandBody::SetScheduledJobs { enabled } => {
                return self.set_integration(enabled, now).await;
            }
            _ => {}
        }
        let (since, Some(enabled_at)) = self.since() else {
            return Err(error(ErrorCode::Unsupported, OFF.into()));
        };
        let result = match command {
            CommandBody::AddSchedule { spec } => {
                validate(&spec, now)?;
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
                    detail(store, &id, now, enabled_at)
                })
                .await?
            }
            CommandBody::ListSchedules => {
                let schedules = self
                    .store_call(move |store| summaries(store, now, &since, enabled_at))
                    .await?;
                return Ok(CommandResult::Schedules { schedules });
            }
            CommandBody::GetSchedule { schedule_id } => {
                let since = since_for(&schedule_id, &since, enabled_at);
                return self
                    .store_call(move |store| detail(store, &schedule_id, now, since))
                    .await?
                    .ok_or_else(no_job);
            }
            CommandBody::EditSchedule { schedule_id, spec } => {
                validate(&spec, now)?;
                let cron = matches!(spec.when, ScheduleTime::Cron(_));
                let id = schedule_id.clone();
                let since = since_for(&id, &since, enabled_at);
                let edited = self
                    .store_call(move |store| {
                        if !store.edit_schedule(&id, &spec)? {
                            return Ok(None);
                        }
                        detail(store, &id, now, since)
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
                        // Resumed, it fires from now on; paused, not at all.
                        detail(store, &id, now, now)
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

    /// Whether the Scheduled jobs integration is on.
    async fn integration(&self) -> Result<CommandResult, ErrorInfo> {
        Ok(CommandResult::ScheduledJobs {
            integration: ScheduledJobs {
                enabled: self.lock().enabled_at.is_some(),
            },
        })
    }

    /// Turns the integration on or off, as `set_scheduled_jobs` asks.
    async fn set_integration(
        &self,
        enabled: bool,
        now: Timestamp,
    ) -> Result<CommandResult, ErrorInfo> {
        // Turned on again while on, it keeps the time it came on.
        let enabled_at = enabled.then(|| self.lock().enabled_at.unwrap_or(now));
        self.store_call(move |store| store.set_scheduled_jobs(enabled_at))
            .await?;
        let offered: Vec<RunId> = {
            let mut state = self.lock();
            state.enabled_at = enabled_at;
            if enabled {
                Vec::new()
            } else {
                state.offers.keys().cloned().collect()
            }
        };
        // Turned off, its offers are taken back; runs taken carry on.
        for run_id in &offered {
            self.withdraw(run_id, None);
        }
        info!(enabled, "an owner changed the Scheduled jobs integration");
        self.wake.notify_one();
        self.integration().await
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
/// The connected hosts, for children on other machines ([`super::children`]).
impl Schedules {
    /// Picks the connected 24/7 host but `except` to run `work` as [`place`] does; when none
    /// is eligible, why: the integration is off, one would be once an account of its has
    /// room, or none fits.
    pub(crate) fn place_now(&self, work: Work<'_>, except: &HostId) -> Result<HostId, Unplaced> {
        let owners = self.owners();
        let state = self.lock();
        if state.enabled_at.is_none() {
            return Err(Unplaced::Off);
        }
        let machines = Machines::AlwaysOn;
        let facts = || {
            state
                .hosts
                .iter()
                .filter(|(host, _)| *host != except)
                .filter_map(|(host, connected)| Some((host, connected.facts.as_ref()?)))
        };
        place(facts(), &owners, machines, work).ok_or_else(|| {
            if facts().any(|(_, f)| fits(f, &owners, machines, work)) {
                Unplaced::Busy
            } else {
                Unplaced::NoHost
            }
        })
    }

    /// Picks the connected host among `machines` but those in `passed` to run `work`, as
    /// [`place`] does, [`Machines::Usable`] narrowed as [`Machines::narrowed`] says; when none
    /// is eligible, why, by the first placement rule no host passes
    /// ([`waiting`]), or [`WaitReason::Refused`] when only hosts in `passed` are. Whether the
    /// work runs at all, as while an integration is off, is the caller's to check.
    pub(crate) fn place_for(
        &self,
        machines: Machines,
        work: Work<'_>,
        passed: &HashSet<HostId>,
    ) -> Result<HostId, (WaitReason, String)> {
        let owners = self.owners();
        let state = self.lock();
        let machines = machines.narrowed(
            state
                .hosts
                .values()
                .filter_map(|connected| connected.facts.as_ref()),
            work,
        );
        let connected = || {
            state
                .hosts
                .iter()
                .filter(|(_, connected)| !connected.exhausted)
                .filter_map(|(host, connected)| Some((host, connected.facts.as_ref()?)))
        };
        let open = connected().filter(|(host, _)| !passed.contains(*host));
        if let Some(host) = place(open, &owners, machines, work) {
            return Ok(host);
        }
        if place(connected(), &owners, machines, work).is_some() {
            return Err((
                WaitReason::Refused,
                "the machines that fit did not start it; trying them again in a minute".into(),
            ));
        }
        Err(waiting(
            connected().map(|(_, facts)| facts),
            &owners,
            machines,
            work,
        ))
    }

    /// Whether `host` is connected and one of the hub's owners owns it, as its latest facts
    /// say.
    pub(crate) fn owned_host(&self, host: &HostId) -> bool {
        let owners = self.owners();
        self.lock()
            .hosts
            .get(host)
            .and_then(|connected| connected.facts.as_ref())
            .is_some_and(|facts| owned(facts, &owners))
    }

    /// Sends `message` to `host` if it is connected; whether it went.
    pub(crate) fn send_to(&self, host: &HostId, message: HubMessage) -> bool {
        self.lock()
            .hosts
            .get(host)
            .is_some_and(|connected| connected.sender.send(message).is_ok())
    }
}

fn work_of(spec: &ScheduleSpec) -> Work<'_> {
    Work {
        project_id: Some(&spec.project_id),
        provider: spec.provider.as_ref(),
        needs: &spec.needs,
        person: None,
        carries: Carries::default(),
    }
}

/// What a turn of the clock left to do.
struct Advanced {
    /// The runs it ended or took from their host, each with the host that held it, to tell.
    ended: Vec<(RunId, Option<HostId>)>,
    /// Every run still pending that may be offered, with what it runs, oldest first.
    pending: Vec<(Pending, ScheduleRun)>,
}

/// Fires due jobs and ends the runs whose time ran out, as of `now`; fires of a job before
/// `enabled_at`, when the integration came on, or its time in `since` are not caught up.
/// While Scheduled jobs is off (`enabled_at` absent) no job fires and no job's run is ended or
/// offered. A tracker task's run has no deadline: it waits for a machine, and is offered
/// while its tracker's integration is on. Either is taken from a host that stopped renewing
/// its lease.
fn advance(
    store: &mut HubStore,
    now: Timestamp,
    enabled_at: Option<Timestamp>,
    since: &HashMap<ScheduleId, Timestamp>,
) -> super::store::Result<Advanced> {
    let jobs = match enabled_at {
        Some(_) => store.schedules()?,
        None => Vec::new(),
    };
    let enabled_at = enabled_at.unwrap_or(now);
    for job in jobs.iter().filter(|job| !job.paused) {
        let last = store
            .runs(&job.schedule_id)?
            .first()
            .map(|run| run.fired_at);
        let after = fires_after(job, last, since_for(&job.schedule_id, since, enabled_at));
        match due_fire(&job.spec.when, &job.spec.timezone, Some(after), now) {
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
    let mut trackers_on = HashSet::new();
    for tracker in [Tracker::Basecamp, Tracker::Jira] {
        if store.tracker_integration(tracker)?.is_some() {
            trackers_on.insert(tracker);
        }
    }
    for mut run in store.active_runs()? {
        let job = match &run.run_for {
            RunFor::Job(id) => match jobs.get(id) {
                Some(job) => Some(job),
                // Its job is gone, or Scheduled jobs is off.
                None => continue,
            },
            RunFor::Task(_) => None,
        };
        if run.state == RunState::Running && run.lease_until.is_some_and(|until| until <= now) {
            let host = run.host_id.clone();
            info!(run_id = %run.run_id, host_id = ?host, "the run's host stopped renewing its lease");
            let from = host.as_ref().map_or("-", HostId::as_str);
            hand_over(
                &mut run,
                format!("taken over from {from}: it stopped renewing its lease"),
            );
            store.put_run(&run)?;
            ended.push((run.run_id.clone(), host));
        }
        let Some(job) = job else {
            if let (RunState::Pending, RunFor::Task(task)) = (run.state, &run.run_for)
                && trackers_on.contains(&task.tracker)
                && let Some(spec) = store.task_run(&run.run_id)?
            {
                pending.push((Pending::Task(spec), run));
            }
            continue;
        };
        let deadline =
            SignedDuration::from_secs(i64::try_from(job.spec.deadline_secs).unwrap_or(i64::MAX));
        let overdue = run
            .fired_at
            .saturating_add(deadline)
            .is_ok_and(|end| end <= now);
        match run.state {
            RunState::Pending if overdue => {
                // A run a host started, then lost, failed; one none took was missed.
                let state = if run.host_id.is_some() {
                    info!(run_id = %run.run_id, "no host took the run over before its deadline");
                    RunState::Failed
                } else {
                    info!(run_id = %run.run_id, "no host took the run before its deadline");
                    RunState::Missed
                };
                let message = (state == RunState::Failed)
                    .then(|| "no machine took it over before the job's deadline".to_owned());
                end(&mut run, state, now, message);
                store.put_run(&run)?;
                ended.push((run.run_id, None));
            }
            RunState::Pending => pending.push((Pending::Job(job.clone()), run)),
            _ => {}
        }
    }
    Ok(Advanced { ended, pending })
}

/// Since when fires of the job `id` are caught up: its time in `since`, when it was resumed or
/// its cron edited, or `enabled_at`, when the integration came on, if later.
fn since_for(
    id: &ScheduleId,
    since: &HashMap<ScheduleId, Timestamp>,
    enabled_at: Timestamp,
) -> Timestamp {
    since
        .get(id)
        .map_or(enabled_at, |since| (*since).max(enabled_at))
}

/// The time only fires of `job` after which count, with `last` its last fire and `since` as
/// [`since_for`] tells. A one-shot job fires once, however late, unless resumed, or the
/// integration turned on, past its time.
fn fires_after(job: &Schedule, last: Option<Timestamp>, since: Timestamp) -> Timestamp {
    let after = last.map_or(since, |last| last.max(since));
    match job.spec.when {
        ScheduleTime::At(_) => after,
        ScheduleTime::Cron(_) => after.max(job.created_at),
    }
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
        run_for: RunFor::Job(job.schedule_id.clone()),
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

/// Ends `run` in `state` at `now`, adding `message` to what its message noted.
fn end(run: &mut ScheduleRun, state: RunState, now: Timestamp, message: Option<String>) {
    run.state = state;
    run.ended_at = Some(now);
    run.lease_until = None;
    if let Some(message) = message {
        note(run, message);
    }
}

/// Puts the running `run` up for another host to take over, noting `why` in its message. It
/// keeps the host that held it, which makes its next offer a takeover.
fn hand_over(run: &mut ScheduleRun, why: String) {
    run.state = RunState::Pending;
    run.session_id = None;
    run.lease_until = None;
    note(run, why);
}

/// Adds `note` to `run`'s message, after what it noted before: its handovers, then why it
/// failed.
fn note(run: &mut ScheduleRun, note: String) {
    run.message = Some(match run.message.take() {
        Some(earlier) => format!("{earlier}; {note}"),
        None => note,
    });
}

/// Every job with its next fire and latest run, ordered by name, then id; `since` and
/// `enabled_at` as in [`since_for`].
fn summaries(
    store: &mut HubStore,
    now: Timestamp,
    since: &HashMap<ScheduleId, Timestamp>,
    enabled_at: Timestamp,
) -> super::store::Result<Vec<ScheduleSummary>> {
    store
        .schedules()?
        .into_iter()
        .map(|job| {
            let runs = store.runs(&job.schedule_id)?;
            let since = since_for(&job.schedule_id, since, enabled_at);
            Ok(summary(job, runs.into_iter().next(), now, since))
        })
        .collect()
}

/// A job's `schedule` answer: it with its runs, newest first; `None` without the job. `since`
/// is the job's, as [`since_for`] tells.
fn detail(
    store: &mut HubStore,
    id: &ScheduleId,
    now: Timestamp,
    since: Timestamp,
) -> super::store::Result<Option<CommandResult>> {
    let Some(job) = store.schedule(id)? else {
        return Ok(None);
    };
    let runs = store.runs(id)?;
    Ok(Some(CommandResult::Schedule {
        schedule: Box::new(summary(job, runs.first().cloned(), now, since)),
        runs,
    }))
}

fn summary(
    job: Schedule,
    last_run: Option<ScheduleRun>,
    now: Timestamp,
    since: Timestamp,
) -> ScheduleSummary {
    let next_fire = match (&job.spec.when, job.paused) {
        (_, true) => None,
        (ScheduleTime::At(at), false) => {
            let last = last_run.as_ref().map(|run| run.fired_at);
            (fires_after(&job, last, since) < *at).then_some(*at)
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
        ScheduleTime::Cron(cron) => Ok(Some(CronTimes::new(cron, timezone)?.next_after(after)?)),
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
            let times = CronTimes::new(cron, timezone)?;
            let first = times.next_after(after)?;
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
            let latest = match times.latest(recent, now)? {
                Some(latest) => latest,
                None => times.latest(first, now)?.unwrap_or(first),
            };
            Ok(Some(latest))
        }
    }
}

/// The times a cron expression fires at in a timezone, each once a day also on the days the
/// clocks change. A job that fires in every hour follows real time. Any other fires once, right
/// after the change, for its times in the hour the clocks skip, and only the first time round
/// in the hour they repeat.
struct CronTimes {
    crontab: cronexpr::Crontab,
    /// The zone of a job that does not fire in every hour, whose `crontab` is read in UTC to
    /// give the times on that zone's clock, skipped ones included.
    clock: Option<TimeZone>,
}

impl CronTimes {
    /// `cron`, a 5-field expression, read in `timezone`.
    fn new(cron: &str, timezone: &str) -> Result<Self, String> {
        let fields: Vec<&str> = cron.split_whitespace().collect();
        let [_, hour, _, _, _] = fields[..] else {
            return Err(format!(
                "`{cron}` is not a cron expression of 5 fields: minute, hour, day of month, \
                 month, day of week"
            ));
        };
        let parse = |fields: &str, zone: &str| {
            cronexpr::parse_crontab(&format!("{fields} {zone}"))
                .map_err(|err| format!("`{cron}` is not a cron expression herder reads: {err}"))
        };
        let hours = parse(&format!("0 {hour} * * *"), "UTC")?;
        let every_hour = (0..24).all(|hour| {
            let hour = Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hour);
            hours
                .matches(cronexpr::MakeTimestamp(hour))
                .unwrap_or(false)
        });
        let (clock, zone) = if every_hour {
            (None, timezone)
        } else {
            let clock = TimeZone::get(timezone).map_err(|err| err.to_string())?;
            (Some(clock), "UTC")
        };
        let crontab = parse(&fields.join(" "), zone)?;
        Ok(Self { crontab, clock })
    }

    /// The first fire after `after`.
    fn next_after(&self, after: Timestamp) -> Result<Timestamp, String> {
        let find = |after| {
            self.crontab
                .find_next(cronexpr::MakeTimestamp(after))
                .map_err(|err| err.to_string())
        };
        let Some(clock) = &self.clock else {
            return Ok(find(after)?.timestamp());
        };
        let mut shown = TimeZone::UTC
            .to_timestamp(clock.to_datetime(after))
            .map_err(|err| err.to_string())?;
        loop {
            let next = find(shown)?;
            let fire = first_shown(clock, next.datetime()).map_err(|err| err.to_string())?;
            // Within a repeated hour, the clock's next times were already shown once.
            if fire > after {
                return Ok(fire);
            }
            shown = next.timestamp();
        }
    }

    /// The latest fire after `after`, up to `now`.
    fn latest(&self, after: Timestamp, now: Timestamp) -> Result<Option<Timestamp>, String> {
        let mut latest = None;
        let mut fire = self.next_after(after)?;
        while fire <= now {
            latest = Some(fire);
            fire = self.next_after(fire)?;
        }
        Ok(latest)
    }
}

/// When a clock in `zone` first shows `time`, or skips past it.
fn first_shown(zone: &TimeZone, time: DateTime) -> Result<Timestamp, jiff::Error> {
    let shown = zone.to_ambiguous_timestamp(time);
    let skipped = matches!(shown.offset(), AmbiguousOffset::Gap { .. });
    // For a skipped time, `earlier` is before the change that skips it.
    let earlier = shown.earlier()?;
    let change = skipped.then(|| zone.following(earlier).next()).flatten();
    Ok(change.map_or(earlier, |change| change.timestamp()))
}

/// Refuses a job herder cannot run: an empty name or prompt, a name of several lines, an
/// unknown timezone, a cron expression that is not 5 fields or does not fire in the four years
/// after `now`, as on 30 February, or no deadline.
pub(crate) fn validate(spec: &ScheduleSpec, now: Timestamp) -> Result<(), ErrorInfo> {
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
        let times = CronTimes::new(cron, &spec.timezone)
            .map_err(|message| error(ErrorCode::BadRequest, message))?;
        // It looks four years ahead, so it finds a 29 February.
        if times.next_after(now).is_err() {
            return bad(format!(
                "`{cron}` does not fire on any date in the next four years"
            ));
        }
    }
    if spec.deadline_secs == 0 {
        return bad("a job's deadline is at least a second".into());
    }
    Ok(())
}

/// Whether the host whose latest facts are `facts` may run `work`: it is among `machines`
/// (`owners` are the hub's owners), and it has the person, the project, what the work needs
/// and a usable account of its provider.
pub(crate) fn eligible(
    facts: &HostFacts,
    owners: &[PersonId],
    machines: Machines,
    work: Work<'_>,
) -> bool {
    fits(facts, owners, machines, work) && headroom(facts, work.provider).is_some()
}

/// Whether the host whose latest facts are `facts` could run `work` were an account of its
/// free: it is [`eligible`] but for the account.
pub(crate) fn fits(
    facts: &HostFacts,
    owners: &[PersonId],
    machines: Machines,
    work: Work<'_>,
) -> bool {
    among(facts, owners, machines)
        && has_person(facts, work)
        && meets(facts, work.needs)
        && takes(facts, work)
        && work
            .project_id
            .is_none_or(|project| facts.projects.contains(project))
}

/// Whether the host sends all `work` carries with its first prompt.
fn takes(facts: &HostFacts, work: Work<'_>) -> bool {
    let Carries { images, files } = work.carries;
    (facts.placed_attachments || !(images || files))
        && (!images
            || work
                .provider
                .is_none_or(|provider| facts.image_providers.contains(provider)))
}

/// Whether the person `work` runs as, if any, is an owner or member of the host.
fn has_person(facts: &HostFacts, work: Work<'_>) -> bool {
    work.person
        .is_none_or(|person| facts.owners.contains(person) || facts.members.contains(person))
}

/// Whether the host is and has everything in `needs`.
fn meets(facts: &HostFacts, needs: &[Need]) -> bool {
    needs.iter().all(|need| match need {
        Need::Macos => facts.os == "macos",
        Need::Linux => facts.os == "linux",
        Need::Xcode => facts.xcode,
    })
}

/// Why no host among `hosts`, the connected ones, each with its latest facts, is
/// [`eligible`] for `work` among `machines`: the first placement rule none passes, in the
/// order the hub applies them, and a message the person can be shown.
/// [`WaitReason::Refused`] is the caller's to tell.
pub(crate) fn waiting<'a>(
    hosts: impl IntoIterator<Item = &'a HostFacts>,
    owners: &[PersonId],
    machines: Machines,
    work: Work<'_>,
) -> (WaitReason, String) {
    let project = work.project_id.map(project_name);
    let provider = work.provider.map_or("provider", provider_name);
    let mut left: Vec<&HostFacts> = hosts
        .into_iter()
        .filter(|facts| among(facts, owners, machines) && has_person(facts, work))
        .collect();
    if left.is_empty() {
        let message = match (machines, work.person.is_some()) {
            (Machines::AlwaysOn, true) => {
                "no machine marked 24/7 that has you on it is online: an owner marks one 24/7 \
                 on its page in the herder app"
            }
            (Machines::AlwaysOn, false) => {
                "no machine marked 24/7 is online: an owner marks one 24/7 on its page in the \
                 herder app"
            }
            (Machines::UsableAlwaysOn, _) => "no machine marked 24/7 that has you on it is online",
            (Machines::Usable, _) => "no machine that has you on it is online",
        };
        return (WaitReason::NoMachine, message.into());
    }
    left.retain(|facts| meets(facts, work.needs));
    if left.is_empty() {
        let needs: Vec<&str> = work.needs.iter().map(|need| need_name(*need)).collect();
        return (
            WaitReason::Needs,
            format!("no online machine is {}", needs.join(" and ")),
        );
    }
    if let (Some(project_id), Some(project)) = (work.project_id, project) {
        left.retain(|facts| facts.projects.contains(project_id));
        if left.is_empty() {
            return (
                WaitReason::NotCloned,
                format!("no online machine has {project} cloned"),
            );
        }
    }
    let with = project.map_or_else(String::new, |project| format!(" with {project} cloned"));
    let of_provider = |facts: &&HostFacts| {
        facts.accounts.iter().any(|account| {
            work.provider.is_none_or(|p| *p == account.provider)
                && facts.providers.contains(&account.provider)
        })
    };
    left.retain(of_provider);
    if left.is_empty() {
        return (
            WaitReason::NoAccount,
            format!("no online machine{with} has a {provider} account"),
        );
    }
    let current = left.iter().any(|facts| facts.placed_attachments);
    left.retain(|facts| takes(facts, work));
    if left.is_empty() {
        let message = if current {
            format!("{provider} takes no images on the online machines{with}")
        } else {
            format!("update herder on the online machines{with}: theirs takes no images or files")
        };
        return (WaitReason::Needs, message);
    }
    (
        WaitReason::NoRoom,
        format!("every {provider} account on the online machines{with} has hit its limit"),
    )
}

/// A project's name for people: the last part of its id, as `herder` for
/// `github.com/herder-sh/herder`.
fn project_name(project_id: &ProjectId) -> &str {
    let id = project_id.as_str();
    id.rsplit(['/', ':'])
        .find(|part| !part.is_empty())
        .unwrap_or(id)
}

/// A provider's name for people.
fn provider_name(provider: &Provider) -> &str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Cursor => "Cursor",
        Provider::Grok => "Grok",
        Provider::Opencode => "OpenCode",
        Provider::Gemini => "Gemini",
        Provider::Other(name) => name,
    }
}

/// What a machine that meets `need` is, for people.
fn need_name(need: Need) -> &'static str {
    match need {
        Need::Macos => "a Mac",
        Need::Linux => "a Linux machine",
        Need::Xcode => "set up with Xcode",
    }
}

/// Whether one of `owners`, the hub's owners, owns the host whose latest facts are `facts`.
pub(crate) fn owned(facts: &HostFacts, owners: &[PersonId]) -> bool {
    facts.owners.iter().any(|owner| owners.contains(owner))
}

/// Whether the host whose latest facts are `facts` is among `machines`; `owners` are the hub's
/// owners.
fn among(facts: &HostFacts, owners: &[PersonId], machines: Machines) -> bool {
    match machines {
        Machines::AlwaysOn => facts.always_on && owned(facts, owners),
        Machines::Usable => true,
        Machines::UsableAlwaysOn => facts.always_on,
    }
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
/// one among `machines`, with the most account headroom, then the fewest running sessions;
/// `None` when none is eligible.
pub(crate) fn place<'a>(
    hosts: impl IntoIterator<Item = (&'a HostId, &'a HostFacts)>,
    owners: &[PersonId],
    machines: Machines,
    work: Work<'_>,
) -> Option<HostId> {
    hosts
        .into_iter()
        .filter(|(_, facts)| eligible(facts, owners, machines, work))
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

    const ON: Machines = Machines::AlwaysOn;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    /// The hub image is built `FROM scratch`, with no `/usr/share/zoneinfo`:
    /// jiff falls back to the copy bundled into the binary, which must hold
    /// every named zone a job can carry.
    #[test]
    fn named_zones_resolve_without_a_system_database() {
        let bundled = jiff::tz::TimeZoneDatabase::bundled();
        for zone in ["Europe/Vilnius", "America/New_York", "Asia/Tokyo"] {
            assert!(bundled.get(zone).is_ok(), "{zone} is not bundled");
        }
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
            members: Vec::new(),
            max_permission: PermissionMode::FullAccess,
            always_on: true,
            placed_attachments: true,
            image_providers: vec![Provider::Claude],
        }
    }

    /// A session with images or files goes to no host that would leave them out, and says why
    /// it waits; one of text alone still does.
    #[test]
    fn work_goes_only_to_hosts_that_take_what_it_carries() {
        let project = project();
        let carrying = |provider, images, files| Work {
            carries: Carries { images, files },
            ..work(Some(provider), &[], &project)
        };
        let current = facts(Some(50), 0);
        let old = HostFacts {
            placed_attachments: false,
            image_providers: Vec::new(),
            ..facts(Some(90), 0)
        };
        let blind = HostFacts {
            image_providers: Vec::new(),
            ..facts(Some(90), 0)
        };
        let owners = [alice()];
        let on = |facts: &HostFacts, work| fits(facts, &owners, Machines::AlwaysOn, work);
        let why = |facts: &HostFacts, work| waiting([facts], &owners, Machines::AlwaysOn, work);
        let claude = Provider::Claude;
        for (images, files) in [(true, false), (false, true), (true, true)] {
            assert!(on(&current, carrying(&claude, images, files)));
            assert!(!on(&old, carrying(&claude, images, files)));
            let (reason, message) = why(&old, carrying(&claude, images, files));
            assert_eq!(reason, WaitReason::Needs);
            assert!(message.contains("update herder"), "{message}");
        }
        assert!(on(&old, carrying(&claude, false, false)));
        assert!(on(&blind, carrying(&claude, false, true)));
        assert!(!on(&blind, carrying(&claude, true, false)));
        let (reason, message) = why(&blind, carrying(&claude, true, false));
        assert_eq!(reason, WaitReason::Needs);
        assert!(message.contains("takes no images"), "{message}");
    }

    fn work<'a>(
        provider: Option<&'a Provider>,
        needs: &'a [Need],
        project: &'a ProjectId,
    ) -> Work<'a> {
        Work {
            project_id: Some(project),
            provider,
            needs,
            person: None,
            carries: Carries::default(),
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

    /// The fires of `expr` in Vilnius from `from` up to `to`, as the hub's clock finds them.
    fn fires(expr: &str, from: &str, to: &str) -> Vec<String> {
        let (mut last, mut now, to) = (at(from), at(from), at(to));
        let mut fires = Vec::new();
        while now <= to {
            if let Some(fire) = due_fire(&cron(expr), "Europe/Vilnius", Some(last), now).unwrap() {
                assert_eq!(
                    next_fire(&cron(expr), "Europe/Vilnius", last).unwrap(),
                    Some(fire),
                    "the next fire shown is the one that comes"
                );
                fires.push(fire.strftime("%d %H:%M").to_string());
                last = fire;
            }
            now += SignedDuration::from_mins(10);
        }
        fires
    }

    /// On 2027-03-28 Vilnius goes from 03:00 to 04:00, at 01:00 UTC.
    #[test]
    fn a_job_in_the_hour_the_clocks_skip_fires_once_right_after() {
        let fires = |expr| fires(expr, "2027-03-26T22:00:00Z", "2027-03-29T03:00:00Z");
        assert_eq!(fires("0 3 * * *"), ["27 01:00", "28 01:00", "29 00:00"]);
        assert_eq!(fires("30 3 * * *"), ["27 01:30", "28 01:00", "29 00:30"]);
        assert_eq!(fires("0,30 3 28 * *"), ["28 01:00"], "once for the hour");
        assert_eq!(fires("0 3,4 28 * *"), ["28 01:00"], "with the job's next");
        assert_eq!(fires("30 2,4 28 * *"), ["28 00:30", "28 01:30"]);
    }

    /// On 2027-10-31 Vilnius goes from 04:00 back to 03:00, at 01:00 UTC.
    #[test]
    fn a_job_in_the_hour_the_clocks_repeat_fires_the_first_time_only() {
        let fires = |expr| fires(expr, "2027-10-29T22:00:00Z", "2027-11-01T03:00:00Z");
        assert_eq!(fires("0 3 * * *"), ["30 00:00", "31 00:00", "01 01:00"]);
        assert_eq!(fires("0,30 3 31 * *"), ["31 00:00", "31 00:30"]);
        assert_eq!(fires("30 2,4 31 * *"), ["30 23:30", "31 02:30"]);
        assert_eq!(
            next_fire(
                &cron("30 3 * * *"),
                "Europe/Vilnius",
                at("2027-10-31T01:10:00Z")
            )
            .unwrap(),
            Some(at("2027-11-01T01:30:00Z")),
            "a job made in the repeated hour waits for the next day"
        );
    }

    #[test]
    fn a_hub_down_as_the_clocks_change_catches_up_the_latest_fire() {
        let due = |last, now| {
            due_fire(
                &cron("0,30 3 * * *"),
                "Europe/Vilnius",
                Some(at(last)),
                at(now),
            )
            .unwrap()
        };
        assert_eq!(
            due("2027-03-27T01:30:00Z", "2027-03-28T09:00:00Z"),
            Some(at("2027-03-28T01:00:00Z"))
        );
        assert_eq!(
            due("2027-10-30T00:30:00Z", "2027-10-31T09:00:00Z"),
            Some(at("2027-10-31T00:30:00Z"))
        );
    }

    /// On 2027-10-03 Lord Howe goes from 02:00 to 02:30, at 15:30 UTC the day before.
    #[test]
    fn a_half_hour_change_skips_no_job() {
        assert_eq!(
            next_fire(
                &cron("15 2 * * *"),
                "Australia/Lord_Howe",
                at("2027-10-02T00:00:00Z")
            )
            .unwrap(),
            Some(at("2027-10-02T15:30:00Z"))
        );
    }

    #[test]
    fn an_hourly_job_follows_real_time_as_the_clocks_change() {
        for expr in ["0 * * * *", "0 0-23/1 * * *", "0 0-11,12-23 * * *"] {
            assert_eq!(
                fires(expr, "2027-03-27T23:30:00Z", "2027-03-28T02:30:00Z"),
                ["28 00:00", "28 01:00", "28 02:00"]
            );
            assert_eq!(
                fires(expr, "2027-10-30T23:30:00Z", "2027-10-31T02:30:00Z"),
                ["31 00:00", "31 01:00", "31 02:00"]
            );
        }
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
        let now = at("2027-01-15T00:00:00Z");
        assert!(validate(&good, now).is_ok());
        let leap_day = ScheduleSpec {
            when: cron("0 0 29 2 *"),
            ..good.clone()
        };
        for now in ["2027-01-15T00:00:00Z", "2028-02-29T00:00:00Z"] {
            assert!(validate(&leap_day, at(now)).is_ok(), "rare, but it fires");
        }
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
                when: cron("0 0 30 2 *"),
                ..good.clone()
            },
            ScheduleSpec {
                deadline_secs: 0,
                ..good.clone()
            },
        ];
        for spec in refusals {
            assert_eq!(
                validate(&spec, now).unwrap_err().code,
                ErrorCode::BadRequest,
                "{spec:?}"
            );
        }
    }

    #[test]
    fn only_an_owners_24_7_host_with_what_the_work_needs_is_eligible() {
        let project = project();
        let any = work(None, &[], &project);
        assert!(eligible(&facts(None, 0), &[alice()], ON, any));
        let refused = [
            HostFacts {
                owners: vec![PersonId::new("bob")],
                ..facts(None, 0)
            },
            HostFacts {
                always_on: false,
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
            assert!(!eligible(host, &[alice()], ON, any), "{host:?}");
        }
        assert!(!eligible(&facts(None, 0), &[PersonId::new("bob")], ON, any));
        let codex = Provider::Codex;
        assert!(!eligible(
            &facts(None, 0),
            &[alice()],
            ON,
            work(Some(&codex), &[], &project)
        ));
        assert!(!eligible(
            &facts(None, 0),
            &[alice()],
            ON,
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
            ON,
            work(None, &[Need::Macos, Need::Xcode], &project)
        ));
        assert!(!eligible(
            &mac,
            &[alice()],
            ON,
            work(None, &[Need::Linux], &project)
        ));
    }

    #[test]
    fn a_session_waits_for_the_first_placement_rule_no_host_passes() {
        let project = project();
        let claude = Provider::Claude;
        let bob = PersonId::new("bob");
        let mut placed = work(Some(&claude), &[], &project);
        let reason = |hosts: &[HostFacts], work| waiting(hosts, &[alice()], ON, work).0;
        assert_eq!(reason(&[], placed), WaitReason::NoMachine);
        placed.person = Some(&bob);
        assert_eq!(reason(&[facts(None, 0)], placed), WaitReason::NoMachine);
        let with_bob = HostFacts {
            members: vec![bob.clone()],
            ..facts(None, 0)
        };
        assert!(eligible(&with_bob, &[alice()], ON, placed));
        let mac = [Need::Macos];
        assert_eq!(
            waiting(
                [&with_bob],
                &[alice()],
                ON,
                Work {
                    needs: &mac,
                    ..placed
                }
            ),
            (WaitReason::Needs, "no online machine is a Mac".into())
        );
        let other = ProjectId::new("github.com/org/herder");
        assert_eq!(
            waiting(
                [&with_bob],
                &[alice()],
                ON,
                Work {
                    project_id: Some(&other),
                    ..placed
                }
            ),
            (
                WaitReason::NotCloned,
                "no online machine has herder cloned".into()
            )
        );
        let codex = Provider::Codex;
        let by_codex = Work {
            provider: Some(&codex),
            ..placed
        };
        assert_eq!(
            reason(std::slice::from_ref(&with_bob), by_codex),
            WaitReason::NoAccount
        );
        let full = HostFacts {
            members: vec![bob.clone()],
            ..facts(Some(0), 0)
        };
        assert_eq!(reason(&[full], placed), WaitReason::NoRoom);
    }

    #[test]
    fn a_chat_needs_no_clone_and_waits_without_naming_a_project() {
        let project = project();
        let chat = Work {
            project_id: None,
            ..work(None, &[], &project)
        };
        let bare = HostFacts {
            projects: Vec::new(),
            ..facts(None, 0)
        };
        assert!(eligible(&bare, &[alice()], ON, chat));
        let codex = Provider::Codex;
        assert_eq!(
            waiting(
                [&bare],
                &[alice()],
                ON,
                Work {
                    provider: Some(&codex),
                    ..chat
                }
            ),
            (
                WaitReason::NoAccount,
                "no online machine has a Codex account".into()
            )
        );
    }

    #[test]
    fn a_person_may_use_any_machine_they_are_on_but_hub_work_needs_the_24_7_mark() {
        let project = project();
        let bob = PersonId::new("bob");
        let as_bob = Work {
            person: Some(&bob),
            ..work(None, &[], &project)
        };
        // Bob's own laptop: no owner of the hub owns it, nor is it marked 24/7.
        let laptop = HostFacts {
            owners: vec![bob.clone()],
            always_on: false,
            ..facts(Some(50), 0)
        };
        assert!(eligible(&laptop, &[alice()], Machines::Usable, as_bob));
        assert!(!eligible(&laptop, &[alice()], ON, as_bob));
        let unmarked = HostFacts {
            members: vec![bob.clone()],
            always_on: false,
            ..facts(Some(50), 0)
        };
        assert!(eligible(&unmarked, &[alice()], Machines::Usable, as_bob));
        assert!(!eligible(&unmarked, &[alice()], ON, as_bob));
        assert_eq!(
            waiting([&unmarked], &[alice()], ON, as_bob),
            (
                WaitReason::NoMachine,
                "no machine marked 24/7 that has you on it is online: an owner marks one 24/7 \
                 on its page in the herder app"
                    .into()
            )
        );
        // A machine Bob is not on is never his, marked or not.
        let alices = facts(Some(50), 0);
        assert!(!eligible(&alices, &[alice()], Machines::Usable, as_bob));
        assert_eq!(
            waiting([&alices], &[alice()], Machines::Usable, as_bob),
            (
                WaitReason::NoMachine,
                "no machine that has you on it is online".into()
            )
        );
    }

    #[test]
    fn best_machine_takes_a_24_7_machine_over_a_roomier_one_and_else_any() {
        let project = project();
        let bob = PersonId::new("bob");
        let as_bob = Work {
            person: Some(&bob),
            ..work(None, &[], &project)
        };
        let (marked, roomy, alices) = (
            HostId::new("marked"),
            HostId::new("roomy"),
            HostId::new("alices"),
        );
        let hosts = [
            (
                marked.clone(),
                HostFacts {
                    members: vec![bob.clone()],
                    ..facts(Some(10), 3)
                },
            ),
            (
                roomy.clone(),
                HostFacts {
                    owners: vec![bob.clone()],
                    always_on: false,
                    ..facts(Some(100), 0)
                },
            ),
            // Marked 24/7, but bob is not on it: it narrows nothing for him.
            (alices.clone(), facts(Some(100), 0)),
        ];
        let pick = |hosts: &[(HostId, HostFacts)]| {
            let machines = Machines::Usable.narrowed(hosts.iter().map(|(_, facts)| facts), as_bob);
            place(
                hosts.iter().map(|(h, f)| (h, f)),
                &[alice()],
                machines,
                as_bob,
            )
        };
        assert_eq!(
            pick(&hosts),
            Some(marked.clone()),
            "his 24/7 machine, though the other has more room"
        );
        assert_eq!(
            pick(&hosts[1..]),
            Some(roomy.clone()),
            "with none of his marked, any he is on"
        );
        // A marked machine that cannot take it still narrows: the work waits for it.
        let unfit = [
            (
                marked,
                HostFacts {
                    members: vec![bob.clone()],
                    projects: Vec::new(),
                    ..facts(Some(10), 0)
                },
            ),
            hosts[1].clone(),
        ];
        assert_eq!(pick(&unfit), None);
        assert_eq!(Machines::AlwaysOn.narrowed([&hosts[0].1], as_bob), ON);
    }

    #[test]
    fn placement_prefers_headroom_then_fewer_running_sessions() {
        let project = project();
        let any = work(None, &[], &project);
        let (a, b, c) = (HostId::new("a"), HostId::new("b"), HostId::new("c"));
        let hosts = [
            (a.clone(), facts(Some(30), 0)),
            (b.clone(), facts(Some(80), 5)),
            // The most room, but not marked 24/7.
            (
                c.clone(),
                HostFacts {
                    always_on: false,
                    ..facts(Some(100), 0)
                },
            ),
        ];
        let pick = |hosts: &[(HostId, HostFacts)]| {
            place(hosts.iter().map(|(h, f)| (h, f)), &[alice()], ON, any)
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
    fn a_run_whose_lease_runs_out_is_handed_over_until_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let job = Schedule {
            schedule_id: ScheduleId::new("nightly"),
            spec: ScheduleSpec {
                name: "Nightly".into(),
                prompt: "Fix things.".into(),
                when: ScheduleTime::At(at("2027-01-20T00:00:00Z")),
                timezone: "UTC".into(),
                project_id: project(),
                provider: None,
                model: None,
                needs: Vec::new(),
                deadline_secs: 3600,
            },
            paused: false,
            created_by: UserId::new("alice"),
            created_at: at("2027-01-15T00:00:00Z"),
        };
        store.add_schedule(&job).unwrap();
        let run = |id: &str, fired_at: &str| ScheduleRun {
            run_id: RunId::new(id),
            run_for: RunFor::Job(job.schedule_id.clone()),
            fired_at: at(fired_at),
            state: RunState::Running,
            host_id: Some(HostId::new("laptop")),
            session_id: Some(herder_protocol::SessionId::new("s")),
            lease_until: Some(at("2027-01-15T03:05:00Z")),
            ended_at: None,
            message: None,
        };
        store
            .put_run(&run("in-time", "2027-01-15T02:30:00Z"))
            .unwrap();
        let since = HashMap::new();
        let on = at("2027-01-01T00:00:00Z");
        let advanced = advance(&mut store, at("2027-01-15T03:04:59Z"), Some(on), &since).unwrap();
        assert!(advanced.ended.is_empty(), "not while the lease lasts");

        let advanced = advance(&mut store, at("2027-01-15T03:05:00Z"), Some(on), &since).unwrap();
        assert_eq!(
            advanced.ended,
            [(RunId::new("in-time"), Some(HostId::new("laptop")))],
            "the old host is told"
        );
        let handed = store.run(&RunId::new("in-time")).unwrap().unwrap();
        assert_eq!(handed.state, RunState::Pending);
        assert_eq!(handed.host_id, Some(HostId::new("laptop")));
        assert_eq!(handed.session_id, None);
        assert_eq!(
            handed.message.as_deref(),
            Some("taken over from laptop: it stopped renewing its lease")
        );
        assert_eq!(advanced.pending.len(), 1, "it is offered again");

        // No host took it over before its deadline, 03:30.
        advance(&mut store, at("2027-01-15T03:30:00Z"), Some(on), &since).unwrap();
        let failed = store.run(&RunId::new("in-time")).unwrap().unwrap();
        assert_eq!(failed.state, RunState::Failed);
        assert_eq!(
            failed.message.as_deref(),
            Some(
                "taken over from laptop: it stopped renewing its lease; no machine took it over \
                 before the job's deadline"
            )
        );
    }

    #[test]
    fn turning_the_integration_on_catches_up_no_fire_from_while_it_was_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let mut job = |id: &str, when: ScheduleTime| {
            let job = Schedule {
                schedule_id: ScheduleId::new(id),
                spec: ScheduleSpec {
                    name: id.into(),
                    prompt: "Fix things.".into(),
                    when,
                    timezone: "UTC".into(),
                    project_id: project(),
                    provider: None,
                    model: None,
                    needs: Vec::new(),
                    deadline_secs: 3600,
                },
                paused: false,
                created_by: UserId::new("alice"),
                created_at: at("2027-01-15T00:00:00Z"),
            };
            store.add_schedule(&job).unwrap();
            job.schedule_id
        };
        let hourly = job("hourly", cron("0 * * * *"));
        let once = job("once", ScheduleTime::At(at("2027-01-15T02:00:00Z")));
        let since = HashMap::new();
        // Off from midnight until 05:30: the fires at 01:00 to 05:00, and the one-shot job's
        // at 02:00, are not caught up.
        let on = at("2027-01-15T05:30:00Z");
        advance(&mut store, at("2027-01-15T05:31:00Z"), Some(on), &since).unwrap();
        assert!(store.runs(&hourly).unwrap().is_empty());
        assert!(store.runs(&once).unwrap().is_empty());

        advance(&mut store, at("2027-01-15T06:00:00Z"), Some(on), &since).unwrap();
        let runs = store.runs(&hourly).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].fired_at, at("2027-01-15T06:00:00Z"));
        assert!(store.runs(&once).unwrap().is_empty());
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
