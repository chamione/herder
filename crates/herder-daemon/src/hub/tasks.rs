//! Basecamp and Jira tasks on the hub (`docs/specs/trackers.md`): the poll that picks up the
//! agent's tasks, the queue each project's **At once** lets into runs, and what the hub writes
//! back on each task.
//!
//! Every [`POLL_EVERY`], for each tracker whose integration is on and has a project
//! connection, the hub lists the agent's open tasks in each source through that connection
//! ([`tracker::Conn::agent_tasks`]) and records each new one as picked up, which no later poll
//! takes again. A failed poll sets the integration's `error` until one succeeds.
//!
//! A picked-up task with no run is queued. While its project runs fewer of its agent tasks
//! than its **At once**, the oldest queued task becomes a hub work run: its prompt filled in
//! from the project's template ([`fill`]), acting for the owner who made the project
//! connection, with the project's provider, model, account and permission. The clock
//! ([`super::schedules`]) places, leases and takes it over as it does a job's run.
//!
//! When a run's session starts, the hub comments its link on the task. When the run ends, the
//! hub reads the session's pull request and final message from what the host replicated
//! ([`outcome`]). A run with a pull request gets a comment with it and the final message as
//! the summary, and the task is handed back to whoever created it. A run that failed or
//! opened none is tried once more as a new run; when that one fails too, the hub comments why
//! and hands the task back. A task that leaves the agent's tasks while its run goes on, as it
//! is completed, deleted or reassigned, is closed in tracker: its run carries on, and the hub
//! posts nothing more on it.
//!
//! A person also lists the tasks assigned to them through their own connections, and starts
//! any task by hand ([`Tasks::command`]): a run acting for them, in the herder project its
//! tracker project feeds or the one they name, that counts toward no **At once**. The hub
//! writes back on it through the project connection on a linked tracker project, and through
//! the person's own connection on one no source links.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, ConnectionScope, DEFAULT_TASK_TEMPLATE, ErrorCode, ErrorInfo,
    EventBody, HostId, ItemBody, PersonId, ProjectId, ProjectTaskSettings, RunFor, RunId, RunState,
    ScheduleRun, SessionId, SessionStatus, TaskRef, TaskSection, TaskState, Tracker, TrackerTask,
};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::schedules::{Schedules, TaskRunEvent};
use super::store::{PickedTask, TaskRunSpec, TrackerLink};
use super::{HubStore, blocking};
use crate::trackers::auth::Trackers;

pub(crate) mod tracker;

use tracker::{Apis, Conn, Details, Found};

/// How often the hub polls each tracker for the agent's tasks.
pub(crate) const POLL_EVERY: Duration = Duration::from_secs(60);

/// How long the hub waits, once a run ended, for its host to replicate the session's end and
/// for herder to find the pull request it opened.
pub(crate) const OUTCOME_GRACE: Duration = Duration::from_secs(60);

/// What a run's `message` ends with once its task was closed in tracker, so Tasks still shows
/// it so after the hub restarts.
const CLOSED: &str = "closed in tracker";

/// Both trackers.
const TRACKERS: [Tracker; 2] = [Tracker::Basecamp, Tracker::Jira];

/// The hub's tracker tasks.
pub(crate) struct Tasks {
    store: Arc<Mutex<HubStore>>,
    schedules: Arc<Schedules>,
    /// The hub's connections to the trackers, which give each call its credential.
    trackers: Arc<Trackers>,
    timing: Mutex<Timing>,
    /// Woken when there may be new work: settings changed, an integration came on.
    wake: Notify,
    state: Mutex<State>,
}

/// How often the hub polls and how long it waits for a run's outcome, and where the trackers
/// are: as [`POLL_EVERY`], [`OUTCOME_GRACE`] and [`Apis::default`] but in tests.
#[derive(Clone, Debug)]
struct Timing {
    poll_every: Duration,
    grace: Duration,
    apis: Apis,
}

#[derive(Default)]
struct State {
    /// Why each tracker's latest poll failed; absent while polls succeed.
    errors: HashMap<Tracker, String>,
    /// The tasks that left the agent's tasks while picked up: closed in tracker.
    closed: HashSet<(Tracker, String)>,
    /// The runs whose start was commented on the task already.
    started: HashSet<RunId>,
}

/// A run that ended, with what its session left: its pull request and final message.
struct Finished {
    run: ScheduleRun,
    pr_url: Option<String>,
    reply: Option<String>,
}

impl Tasks {
    pub(crate) fn new(
        store: Arc<Mutex<HubStore>>,
        schedules: Arc<Schedules>,
        trackers: Arc<Trackers>,
    ) -> Self {
        Self {
            store,
            schedules,
            trackers,
            timing: Mutex::new(Timing {
                poll_every: POLL_EVERY,
                grace: OUTCOME_GRACE,
                apis: Apis::default(),
            }),
            wake: Notify::new(),
            state: Mutex::default(),
        }
    }

    /// Polls every `poll_every` and waits up to `grace` for a run's outcome.
    pub(crate) fn set_timing(&self, poll_every: Duration, grace: Duration) {
        let mut timing = lock(&self.timing);
        timing.poll_every = poll_every;
        timing.grace = grace;
    }

    /// Calls Basecamp's API at `url`.
    pub(crate) fn use_basecamp_api(&self, url: &str) {
        lock(&self.timing).apis.basecamp = url.to_owned();
    }

    /// Polls and moves the queue now, as after an integration or a project's settings
    /// changed.
    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    /// `result`, an answer to a tracker command, with the integration's `error` set to why
    /// its latest poll failed, while it is on and the answer gives no other.
    pub(crate) fn with_poll_error(&self, result: CommandResult) -> CommandResult {
        match result {
            CommandResult::TrackerIntegration { mut integration } => {
                if integration.enabled && integration.error.is_none() {
                    integration.error = self.lock().errors.get(&integration.tracker).cloned();
                }
                CommandResult::TrackerIntegration { integration }
            }
            result => result,
        }
    }

    fn timing(&self) -> Timing {
        lock(&self.timing).clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Polls the trackers and acts on what hosts report of task runs, until `shutdown`.
    pub(crate) async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let (events, mut reported) = mpsc::unbounded_channel();
        self.schedules.on_task_run(events);
        let (done, mut finished) = mpsc::unbounded_channel();
        let mut next_poll = tokio::time::Instant::now();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep_until(next_poll) => {
                    self.poll().await;
                    self.start_queued().await;
                    next_poll = tokio::time::Instant::now() + self.timing().poll_every;
                }
                () = self.wake.notified() => {
                    self.poll().await;
                    self.start_queued().await;
                }
                Some(event) = reported.recv() => match event {
                    TaskRunEvent::Started(run) => self.started(&run).await,
                    // Its outcome is waited for apart, as it may take a while to replicate.
                    TaskRunEvent::Ended(run) => {
                        let (store, grace, done) =
                            (Arc::clone(&self.store), self.timing().grace, done.clone());
                        tokio::spawn(async move {
                            let finished = outcome(&store, run, grace).await;
                            let _ = done.send(finished);
                        });
                    }
                },
                Some(finished) = finished.recv() => {
                    if let Err(err) = self.finished(finished).await {
                        warn!("cannot write back a task run's end: {err:#}");
                    }
                    self.start_queued().await;
                }
            }
        }
    }

    /// The project connection of `tracker`'s integration and the tracker through it; `None`
    /// while the integration is off or has no project connection.
    async fn connect(&self, tracker: Tracker) -> anyhow::Result<Option<(TrackerLink, Conn)>> {
        // The project connection is found whoever made it.
        self.connect_as(tracker, ConnectionScope::Project, PersonId::new(""))
            .await
    }

    /// `person`'s own connection to `tracker` and the tracker through it; `None` while the
    /// integration is off or they have not connected.
    async fn connect_yours(
        &self,
        tracker: Tracker,
        person: &PersonId,
    ) -> anyhow::Result<Option<(TrackerLink, Conn)>> {
        self.connect_as(tracker, ConnectionScope::Yours, person.clone())
            .await
    }

    async fn connect_as(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: PersonId,
    ) -> anyhow::Result<Option<(TrackerLink, Conn)>> {
        let link = blocking(&self.store, move |store| {
            if store.tracker_integration(tracker)?.is_none() {
                return Ok(None);
            }
            store.tracker_link(tracker, scope, &person)
        })
        .await?;
        let Some(link) = link else {
            return Ok(None);
        };
        let (trackers, apis, opened) =
            (Arc::clone(&self.trackers), self.timing().apis, link.clone());
        let conn = tokio::task::spawn_blocking(move || {
            let credential = trackers
                .credential(tracker, scope, &opened.person_id)
                .map_err(|err| err.to_string())?;
            Conn::open(credential, &apis, &opened)
        })
        .await?
        .map_err(|why| anyhow::anyhow!(why))?;
        Ok(Some((link, conn)))
    }

    /// Lists the agent's tasks in every source of each tracker that is on, and picks up the
    /// new ones. A task picked up that is no longer listed is closed in tracker.
    async fn poll(&self) {
        for tracker in TRACKERS {
            if let Err(err) = self.poll_tracker(tracker).await {
                let why = format!("{err:#}");
                warn!(tracker = tracker.as_str(), "cannot poll the tracker: {why}");
                self.lock().errors.insert(tracker, why);
            }
        }
    }

    async fn poll_tracker(&self, tracker: Tracker) -> anyhow::Result<()> {
        let Some((_, conn)) = self.connect(tracker).await? else {
            self.lock().errors.remove(&tracker);
            return Ok(());
        };
        let settings = blocking(&self.store, |store| store.all_task_settings()).await?;
        let sources: Vec<(ProjectId, herder_protocol::TaskSource)> = settings
            .into_iter()
            .flat_map(|settings| {
                let project = settings.project_id;
                settings
                    .sources
                    .into_iter()
                    .filter(|source| source.tracker == tracker)
                    .map(move |source| (project.clone(), source))
            })
            .collect();
        let listed = tokio::task::spawn_blocking(move || {
            sources
                .into_iter()
                .map(|(project, source)| {
                    let found = conn.agent_tasks(&source);
                    (project, source, found)
                })
                .collect::<Vec<_>>()
        })
        .await?;
        let mut failed = None;
        let mut seen: HashMap<String, Vec<Found>> = HashMap::new();
        let mut picked = Vec::new();
        let now = self.schedules.now();
        for (project, source, found) in listed {
            match found {
                Ok(found) => {
                    for task in &found {
                        picked.push(PickedTask {
                            tracker,
                            task_id: task.task_id.clone(),
                            tracker_project: source.tracker_project.clone(),
                            project_id: project.clone(),
                            url: task.url.clone(),
                            title: task.title.clone(),
                            picked_up_at: now,
                        });
                    }
                    seen.insert(source.tracker_project, found);
                }
                Err(why) => {
                    failed.get_or_insert(format!("{}: {why}", source.name));
                }
            }
        }
        let gone = blocking(&self.store, move |store| {
            for task in &picked {
                if store.pick_task(task)? {
                    info!(tracker = task.tracker.as_str(), task_id = %task.task_id, project_id = %task.project_id, "picked up a task for the agent");
                }
            }
            // A task picked up and not ended that its source, listed now, no longer has.
            let mut gone = Vec::new();
            for task in store.picked_tasks()? {
                let Some(found) = seen.get(&task.tracker_project) else {
                    continue;
                };
                if task.tracker != tracker || found.iter().any(|f| f.task_id == task.task_id) {
                    continue;
                }
                let runs = store.task_runs(tracker, &task.task_id)?;
                let going = match runs.first() {
                    None => true,
                    // A run started by hand is not the agent's: leaving its tasks closes nothing.
                    Some(run) => {
                        !run.state.is_final()
                            && !store.task_run(&run.run_id)?.is_some_and(|spec| spec.by_hand)
                    }
                };
                if going {
                    gone.push(task.task_id);
                }
            }
            Ok(gone)
        })
        .await?;
        let mut state = self.lock();
        for task_id in gone {
            if state.closed.insert((tracker, task_id.clone())) {
                info!(tracker = tracker.as_str(), %task_id, "a task left the agent's tasks: closed in tracker");
            }
        }
        match failed {
            Some(why) => {
                state.errors.insert(tracker, why);
            }
            None => {
                state.errors.remove(&tracker);
            }
        }
        Ok(())
    }

    /// Turns queued tasks into runs while their projects run fewer of their agent tasks than
    /// their **At once**, the earliest picked up first.
    async fn start_queued(&self) {
        for tracker in TRACKERS {
            if let Err(err) = self.start_queued_of(tracker).await {
                warn!(
                    tracker = tracker.as_str(),
                    "cannot start the queued tasks: {err:#}"
                );
            }
        }
    }

    async fn start_queued_of(&self, tracker: Tracker) -> anyhow::Result<()> {
        let (queued, mut running, settings) = blocking(&self.store, move |store| {
            if store.tracker_integration(tracker)?.is_none() {
                return Ok((Vec::new(), HashMap::new(), HashMap::new()));
            }
            let mut queued = Vec::new();
            let mut running: HashMap<ProjectId, u32> = HashMap::new();
            for task in store.picked_tasks()? {
                if task.tracker != tracker {
                    continue;
                }
                let runs = store.task_runs(tracker, &task.task_id)?;
                match runs.first() {
                    None => queued.push(task),
                    Some(run) if !run.state.is_final() => {
                        let by_hand = store.task_run(&run.run_id)?.is_some_and(|s| s.by_hand);
                        if !by_hand {
                            *running.entry(task.project_id).or_default() += 1;
                        }
                    }
                    Some(_) => {}
                }
            }
            let settings: HashMap<ProjectId, ProjectTaskSettings> = store
                .all_task_settings()?
                .into_iter()
                .map(|settings| (settings.project_id.clone(), settings))
                .collect();
            Ok((queued, running, settings))
        })
        .await?;
        let queued: Vec<PickedTask> = queued
            .into_iter()
            .filter(|task| {
                settings.get(&task.project_id).is_some_and(|settings| {
                    running.get(&task.project_id).copied().unwrap_or(0) < settings.at_once
                })
            })
            .collect();
        if queued.is_empty() {
            return Ok(());
        }
        let Some((link, conn)) = self.connect(tracker).await? else {
            return Ok(());
        };
        let conn = Arc::new(conn);
        let mut started = false;
        for task in queued {
            let Some(settings) = settings.get(&task.project_id) else {
                continue;
            };
            let count = running.entry(task.project_id.clone()).or_default();
            if *count >= settings.at_once {
                continue;
            }
            let task_ref = TaskRef {
                tracker,
                task_id: task.task_id.clone(),
                url: task.url.clone(),
            };
            let closed = self
                .lock()
                .closed
                .contains(&(tracker, task.task_id.clone()));
            let details = if closed {
                None
            } else {
                let (conn, read, project) = (
                    Arc::clone(&conn),
                    task_ref.clone(),
                    task.tracker_project.clone(),
                );
                match tokio::task::spawn_blocking(move || conn.details(&read, &project)).await? {
                    Ok(details) => details,
                    Err(why) => {
                        warn!(tracker = tracker.as_str(), task_id = %task.task_id, "cannot read a queued task: {why}");
                        continue;
                    }
                }
            };
            let now = self.schedules.now();
            let mut run = ScheduleRun {
                run_id: RunId::new(ulid::Ulid::generate().to_string()),
                run_for: RunFor::Task(task_ref),
                fired_at: now,
                state: RunState::Pending,
                host_id: None,
                session_id: None,
                lease_until: None,
                ended_at: None,
                message: None,
            };
            let Some(details) = details else {
                // It left the agent's tasks before its turn came: it never runs.
                run.state = RunState::Skipped;
                run.ended_at = Some(now);
                run.message = Some(format!("it was {CLOSED} before it started"));
                info!(tracker = tracker.as_str(), task_id = %task.task_id, "a queued task was closed in tracker");
                blocking(&self.store, move |store| store.put_run(&run)).await?;
                continue;
            };
            let spec = TaskRunSpec {
                run_id: run.run_id.clone(),
                project_id: task.project_id.clone(),
                title: details.title.clone(),
                prompt: prompt(settings.template.as_deref(), tracker, &details),
                provider: settings.provider.clone(),
                model: settings.model.clone(),
                account_id: settings.account_id.clone(),
                permission: settings.permission,
                person_id: link.person_id.clone(),
                by_hand: false,
                retry_of: None,
                pr_url: None,
            };
            info!(tracker = tracker.as_str(), task_id = %task.task_id, run_id = %run.run_id, "a task's run is queued for a machine");
            blocking(&self.store, move |store| {
                store.put_task_run(&spec)?;
                store.put_run(&run)?;
                Ok(())
            })
            .await?;
            *count += 1;
            started = true;
        }
        if started {
            self.schedules.wake();
        }
        Ok(())
    }

    /// Comments the session's link on the task of `run`, which just started; once a run.
    async fn started(&self, run: &ScheduleRun) {
        let (RunFor::Task(task), Some(host), Some(session)) =
            (&run.run_for, &run.host_id, &run.session_id)
        else {
            return;
        };
        let run_id = run.run_id.clone();
        let Some(spec) = blocking(&self.store, move |store| store.task_run(&run_id))
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        {
            let mut state = self.lock();
            let closed =
                !spec.by_hand && state.closed.contains(&(task.tracker, task.task_id.clone()));
            if closed || !state.started.insert(run.run_id.clone()) {
                return;
            }
        }
        let link = session_link(host, session);
        let text = if spec.retry_of.is_some() {
            format!("herder is trying this task again: {link}")
        } else {
            format!("herder started working on this task: {link}")
        };
        if let Err(err) = self.post(task, &spec, text).await {
            warn!(tracker = task.tracker.as_str(), task_id = %task.task_id, "cannot comment on a task: {err:#}");
        }
    }

    /// Writes back the end of a task's run: the pull request and summary, then hands the task
    /// back; or tries it once more; or, after the retry failed too, says why and hands it back.
    /// A task closed in tracker gets none of these.
    async fn finished(&self, finished: Finished) -> anyhow::Result<()> {
        let Finished {
            mut run,
            pr_url,
            reply,
        } = finished;
        let RunFor::Task(task) = run.run_for.clone() else {
            return Ok(());
        };
        let run_id = run.run_id.clone();
        let Some(mut spec) = blocking(&self.store, move |store| store.task_run(&run_id)).await?
        else {
            return Ok(());
        };
        if pr_url.is_some() {
            spec.pr_url.clone_from(&pr_url);
            let kept = spec.clone();
            blocking(&self.store, move |store| store.put_task_run(&kept)).await?;
        }
        let key = (task.tracker, task.task_id.clone());
        // A run started by hand is not the agent's, so leaving the agent's tasks closes nothing.
        let closed =
            !spec.by_hand && (self.lock().closed.contains(&key) || !self.still_agents(&task).await);
        if closed {
            info!(tracker = task.tracker.as_str(), task_id = %task.task_id, "a run ended on a task closed in tracker");
            self.lock().closed.insert(key);
            let note = CLOSED.to_owned();
            run.message = Some(match run.message.take() {
                Some(earlier) => format!("{earlier}; {note}"),
                None => note,
            });
            blocking(&self.store, move |store| store.put_run(&run)).await?;
            return Ok(());
        }
        if let (RunState::Done, Some(pr_url)) = (run.state, &pr_url) {
            let mut text = format!("herder opened a pull request for this task: {pr_url}");
            if let Some(reply) = reply.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                text.push_str(&format!("\n\nSummary:\n{reply}"));
            }
            self.post(&task, &spec, text).await?;
            self.hand_back(&task, &spec).await?;
            info!(tracker = task.tracker.as_str(), task_id = %task.task_id, "a task's run opened a pull request; handed it back");
            return Ok(());
        }
        let why = match run.state {
            RunState::Failed => run
                .message
                .clone()
                .unwrap_or_else(|| "its run failed".to_owned()),
            _ => "its run ended without a pull request".to_owned(),
        };
        if spec.retry_of.is_none() {
            let now = self.schedules.now();
            let retry = ScheduleRun {
                run_id: RunId::new(ulid::Ulid::generate().to_string()),
                run_for: RunFor::Task(task.clone()),
                fired_at: now,
                state: RunState::Pending,
                host_id: None,
                session_id: None,
                lease_until: None,
                ended_at: None,
                message: None,
            };
            let spec = TaskRunSpec {
                run_id: retry.run_id.clone(),
                retry_of: Some(run.run_id.clone()),
                pr_url: None,
                ..spec
            };
            info!(tracker = task.tracker.as_str(), task_id = %task.task_id, run_id = %retry.run_id, "trying a task again: {why}");
            blocking(&self.store, move |store| {
                store.put_task_run(&spec)?;
                store.put_run(&retry)?;
                Ok(())
            })
            .await?;
            self.schedules.wake();
            return Ok(());
        }
        let mut text = format!("herder could not finish this task: {why}.");
        if let (Some(host), Some(session)) = (&run.host_id, &run.session_id) {
            text.push_str(&format!(" The session: {}", session_link(host, session)));
        }
        if let Some(reply) = reply.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            text.push_str(&format!("\n\nThe agent's last message:\n{reply}"));
        }
        self.post(&task, &spec, text).await?;
        self.hand_back(&task, &spec).await?;
        info!(tracker = task.tracker.as_str(), task_id = %task.task_id, "a task failed twice; reported and handed back");
        Ok(())
    }

    /// The tracker project of `task` as it was picked up, and the source it came from; an
    /// empty project for a task no source picked up.
    async fn source_of(
        &self,
        task: &TaskRef,
    ) -> anyhow::Result<(String, Option<herder_protocol::TaskSource>)> {
        let (tracker, task_id) = (task.tracker, task.task_id.clone());
        blocking(&self.store, move |store| {
            let Some(picked) = store.picked_task(tracker, &task_id)? else {
                return Ok((String::new(), None));
            };
            let source = store
                .task_settings(&picked.project_id)?
                .sources
                .into_iter()
                .find(|source| {
                    source.tracker == tracker && source.tracker_project == picked.tracker_project
                });
            Ok((picked.tracker_project, source))
        })
        .await
    }

    /// Whether `task` is still among the agent's tasks of its source; true when that cannot be
    /// told, so a tracker that cannot be reached closes nothing.
    async fn still_agents(&self, task: &TaskRef) -> bool {
        let Ok((_, Some(source))) = self.source_of(task).await else {
            return true;
        };
        let Ok(Some((_, conn))) = self.connect(task.tracker).await else {
            return true;
        };
        let task_id = task.task_id.clone();
        match tokio::task::spawn_blocking(move || conn.agent_tasks(&source)).await {
            Ok(Ok(found)) => found.iter().any(|found| found.task_id == task_id),
            _ => true,
        }
    }

    /// The tracker project of `task`, and whether a source links it to a herder project:
    /// as it was picked up, else as its page or key names it.
    async fn tracker_project_of(&self, task: &TaskRef) -> anyhow::Result<(String, bool)> {
        let (tracker, task_id) = (task.tracker, task.task_id.clone());
        let named = tracker::tracker_project(task);
        blocking(&self.store, move |store| {
            if let Some(picked) = store.picked_task(tracker, &task_id)? {
                return Ok((picked.tracker_project, true));
            }
            let linked = links(store)?.contains_key(&(tracker, named.clone()));
            Ok((named, linked))
        })
        .await
    }

    /// The connection that writes back on `task`, with the task's tracker project: the
    /// project connection on a linked tracker project; else, for a run started by hand by
    /// `by_hand`, that person's own. `None` when there is neither.
    async fn writer(
        &self,
        task: &TaskRef,
        by_hand: Option<&PersonId>,
    ) -> anyhow::Result<Option<(String, Conn)>> {
        let (project, linked) = self.tracker_project_of(task).await?;
        if linked && let Some((_, conn)) = self.connect(task.tracker).await? {
            return Ok(Some((project, conn)));
        }
        let Some(person) = by_hand else {
            return Ok(None);
        };
        let yours = self.connect_yours(task.tracker, person).await?;
        Ok(yours.map(|(_, conn)| (project, conn)))
    }

    /// Posts `text` on `task` for its run `spec`, through [`Self::writer`].
    async fn post(&self, task: &TaskRef, spec: &TaskRunSpec, text: String) -> anyhow::Result<()> {
        let Some((project, conn)) = self
            .writer(task, spec.by_hand.then_some(&spec.person_id))
            .await?
        else {
            return Ok(());
        };
        let task = task.clone();
        tokio::task::spawn_blocking(move || conn.comment(&task, &project, &text))
            .await?
            .map_err(|why| anyhow::anyhow!(why))
    }

    /// Hands `task` back to whoever created it for its run `spec`, through [`Self::writer`].
    async fn hand_back(&self, task: &TaskRef, spec: &TaskRunSpec) -> anyhow::Result<()> {
        let Some((project, conn)) = self
            .writer(task, spec.by_hand.then_some(&spec.person_id))
            .await?
        else {
            return Ok(());
        };
        let task = task.clone();
        tokio::task::spawn_blocking(move || conn.hand_back(&task, &project))
            .await?
            .map_err(|why| anyhow::anyhow!(why))
    }

    /// Answers a task settings, task list, tracker project list or start command from
    /// `person`, which [`crate::auth::authorize`] let through; `None` for a device that signs
    /// in as nobody.
    pub(crate) async fn command(
        &self,
        person: Option<PersonId>,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        match command {
            CommandBody::GetTaskSettings { project_id } => {
                let settings = self
                    .store_call(move |store| store.task_settings(&project_id))
                    .await?;
                Ok(CommandResult::TaskSettings { settings })
            }
            CommandBody::SetTaskSettings { settings } => {
                validate(&settings)?;
                let project = settings.project_id.clone();
                let (other, settings) = self
                    .store_call(move |store| {
                        let other = store.set_task_settings(&settings)?;
                        Ok((other, store.task_settings(&project)?))
                    })
                    .await?;
                if let Some(other) = other {
                    return Err(error(
                        ErrorCode::Conflict,
                        format!("a tracker project of these sources already feeds {other}"),
                    ));
                }
                self.wake.notify_one();
                Ok(CommandResult::TaskSettings { settings })
            }
            CommandBody::ListTrackerProjects { tracker } => {
                let connected = self
                    .connect(tracker)
                    .await
                    .map_err(|err| error(ErrorCode::Unavailable, format!("{err:#}")))?;
                let Some((_, conn)) = connected else {
                    return Err(error(
                        ErrorCode::Unsupported,
                        format!(
                            "{} is off on this hub, or has no project connection: an owner \
                             turns it on and connects herder's account in Integrations",
                            tracker_name(tracker)
                        ),
                    ));
                };
                let projects = tokio::task::spawn_blocking(move || conn.projects())
                    .await
                    .map_err(|_| error(ErrorCode::Internal, "the listing panicked".into()))?
                    .map_err(|why| error(ErrorCode::Unavailable, why))?;
                Ok(CommandResult::TrackerProjects { projects })
            }
            CommandBody::ListTasks => {
                let closed = self.lock().closed.clone();
                let mut tasks = self
                    .store_call(move |store| agent_tasks(store, &closed))
                    .await?;
                if let Some(person) = person {
                    // A task both the agent's and the person's shows once, as the agent's.
                    let agents: HashSet<(Tracker, String)> = tasks
                        .iter()
                        .map(|task| (task.task.tracker, task.task.task_id.clone()))
                        .collect();
                    let mine = self.assigned_tasks(&person).await?;
                    tasks.extend(mine.into_iter().filter(|task| {
                        !agents.contains(&(task.task.tracker, task.task.task_id.clone()))
                    }));
                }
                // Assigned to me first; each section by herder project, unlinked ones last.
                tasks.sort_by(|a, b| {
                    let key = |task: &TrackerTask| {
                        (
                            task.section == TaskSection::ForTheAgent,
                            task.project_id.is_none(),
                            task.project_id.clone(),
                        )
                    };
                    key(a).cmp(&key(b))
                });
                Ok(CommandResult::Tasks { tasks })
            }
            CommandBody::StartTask {
                tracker,
                task_id,
                project_id,
            } => {
                let Some(person) = person else {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "a task starts acting for a person; this device signs in as nobody".into(),
                    ));
                };
                self.start(person, tracker, task_id, project_id).await
            }
            _ => Err(error(ErrorCode::BadRequest, "not a task command".into())),
        }
    }

    /// The open tasks assigned to `person` through their own connection to each tracker that
    /// is on, linked to a herder project or not, with where each stands. A tracker their
    /// connection cannot list is left out.
    async fn assigned_tasks(&self, person: &PersonId) -> Result<Vec<TrackerTask>, ErrorInfo> {
        let mut tasks = Vec::new();
        for tracker in TRACKERS {
            let listed = match self.connect_yours(tracker, person).await {
                Ok(Some((_, conn))) => tokio::task::spawn_blocking(move || conn.assigned())
                    .await
                    .map_err(|err| err.to_string())
                    .and_then(|listed| listed),
                Ok(None) => continue,
                Err(err) => Err(format!("{err:#}")),
            };
            let listed = match listed {
                Ok(listed) => listed,
                Err(why) => {
                    warn!(tracker = tracker.as_str(), %person, "cannot list a person's tasks: {why}");
                    continue;
                }
            };
            let found = self
                .store_call(move |store| {
                    let links = links(store)?;
                    let mut found = Vec::new();
                    for task in listed {
                        let linked = links.get(&(tracker, task.tracker_project.clone()));
                        let standing =
                            standing(store, tracker, &task.found.task_id, false, TaskState::New)?;
                        found.push(TrackerTask {
                            task: TaskRef {
                                tracker,
                                task_id: task.found.task_id,
                                url: task.found.url,
                            },
                            title: task.found.title,
                            tracker_project: task.tracker_project,
                            tracker_project_name: linked
                                .map_or(task.tracker_project_name, |(_, name)| name.clone()),
                            section: TaskSection::AssignedToMe,
                            project_id: linked.map(|(project, _)| project.clone()),
                            state: standing.state,
                            host_id: standing.host_id,
                            session_id: standing.session_id,
                            pr_url: standing.pr_url,
                            message: standing.message,
                        });
                    }
                    Ok(found)
                })
                .await?;
            tasks.extend(found);
        }
        Ok(tasks)
    }

    /// Starts `task_id` by hand, acting for `person`, in `project_id` or the herder project
    /// its tracker project feeds: a new run, even of a task herder ran before, that counts
    /// toward no project's **At once**.
    async fn start(
        &self,
        person: PersonId,
        tracker: Tracker,
        task_id: String,
        project_id: Option<ProjectId>,
    ) -> Result<CommandResult, ErrorInfo> {
        let name = tracker_name(tracker);
        let unavailable = |why: String| error(ErrorCode::Unavailable, format!("{name}: {why}"));
        let (on, picked, links) = {
            let task_id = task_id.clone();
            self.store_call(move |store| {
                Ok((
                    store.tracker_integration(tracker)?.is_some(),
                    store.picked_task(tracker, &task_id)?,
                    links(store)?,
                ))
            })
            .await?
        };
        if !on {
            return Err(error(
                ErrorCode::Unsupported,
                format!("the {name} integration is off"),
            ));
        }
        // Where the task is: as the agent picked it up, else as the person's own connection
        // finds it.
        let (found, section, linked) = match picked {
            Some(picked) => (
                tracker::Assigned {
                    found: Found {
                        task_id: picked.task_id,
                        url: picked.url,
                        title: picked.title,
                    },
                    tracker_project_name: links
                        .get(&(tracker, picked.tracker_project.clone()))
                        .map_or_else(|| picked.tracker_project.clone(), |(_, n)| n.clone()),
                    tracker_project: picked.tracker_project,
                },
                TaskSection::ForTheAgent,
                Some(picked.project_id),
            ),
            None => {
                let Some((_, conn)) = self
                    .connect_yours(tracker, &person)
                    .await
                    .map_err(|err| unavailable(format!("{err:#}")))?
                else {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("connect your own {name} account to start its tasks"),
                    ));
                };
                let find = task_id.clone();
                let found = tokio::task::spawn_blocking(move || conn.find(&find))
                    .await
                    .map_err(|err| unavailable(err.to_string()))?
                    .map_err(unavailable)?
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NotFound,
                            format!("your {name} account has no task {task_id}"),
                        )
                    })?;
                let linked = links.get(&(tracker, found.tracker_project.clone()));
                let found = tracker::Assigned {
                    tracker_project_name: linked
                        .map_or(found.tracker_project_name.clone(), |(_, n)| n.clone()),
                    ..found
                };
                (
                    found,
                    TaskSection::AssignedToMe,
                    linked.map(|(project, _)| project.clone()),
                )
            }
        };
        let Some(project_id) = project_id.or_else(|| linked.clone()) else {
            return Err(error(
                ErrorCode::BadRequest,
                format!(
                    "{} feeds no herder project; name the herder project to run it in",
                    found.tracker_project_name
                ),
            ));
        };
        let task = TaskRef {
            tracker,
            task_id: found.found.task_id.clone(),
            url: found.found.url.clone(),
        };
        // Read through the connection that will write back on it.
        let (project, conn) = self
            .writer(&task, Some(&person))
            .await
            .map_err(|err| unavailable(format!("{err:#}")))?
            .ok_or_else(|| {
                error(
                    ErrorCode::NotFound,
                    format!("connect your own {name} account to start its tasks"),
                )
            })?;
        let read = task.clone();
        let details = tokio::task::spawn_blocking(move || conn.details(&read, &project))
            .await
            .map_err(|err| unavailable(err.to_string()))?
            .map_err(unavailable)?
            .ok_or_else(|| {
                error(
                    ErrorCode::NotFound,
                    format!("{name} has no task {}", task.task_id),
                )
            })?;
        let now = self.schedules.now();
        let run = ScheduleRun {
            run_id: RunId::new(ulid::Ulid::generate().to_string()),
            run_for: RunFor::Task(task.clone()),
            fired_at: now,
            state: RunState::Pending,
            host_id: None,
            session_id: None,
            lease_until: None,
            ended_at: None,
            message: None,
        };
        let run_project = project_id.clone();
        let (key, linked_project) = ((tracker, task.task_id.clone()), linked);
        let started_id = task.task_id.clone();
        let started = self
            .store_call(move |store| {
                let runs = store.task_runs(tracker, &started_id)?;
                if runs.first().is_some_and(|run| !run.state.is_final()) {
                    return Ok(None);
                }
                let settings = store.task_settings(&run_project)?;
                let spec = TaskRunSpec {
                    run_id: run.run_id.clone(),
                    project_id: run_project,
                    title: details.title.clone(),
                    prompt: prompt(settings.template.as_deref(), tracker, &details),
                    provider: settings.provider,
                    model: settings.model,
                    account_id: settings.account_id,
                    permission: settings.permission,
                    person_id: person,
                    by_hand: true,
                    retry_of: None,
                    pr_url: None,
                };
                store.put_task_run(&spec)?;
                store.put_run(&run)?;
                Ok(Some(standing(
                    store,
                    tracker,
                    &started_id,
                    false,
                    TaskState::New,
                )?))
            })
            .await?;
        let Some(standing) = started else {
            return Err(error(
                ErrorCode::Conflict,
                format!("{name} task {} is already running", task.task_id),
            ));
        };
        // A run started by hand is the person's, whatever the agent's tasks say now.
        self.lock().closed.remove(&key);
        info!(tracker = tracker.as_str(), task_id = %task.task_id, %project_id, "a task was started by hand");
        self.schedules.wake();
        Ok(CommandResult::Task {
            task: TrackerTask {
                task,
                title: found.found.title,
                tracker_project: found.tracker_project,
                tracker_project_name: found.tracker_project_name,
                section,
                project_id: linked_project,
                state: standing.state,
                host_id: standing.host_id,
                session_id: standing.session_id,
                pr_url: standing.pr_url,
                message: standing.message,
            },
        })
    }

    /// Runs `call` on the store, failing as an internal error.
    async fn store_call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&mut HubStore) -> super::store::Result<T> + Send + 'static,
    ) -> Result<T, ErrorInfo> {
        blocking(&self.store, call).await.map_err(|err| {
            warn!("the tracker tasks failed: {err:#}");
            error(ErrorCode::Internal, "cannot read the hub database".into())
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every change is a few field writes, so a poisoned lock is consistent.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

/// Refuses settings herder cannot run: none at once, or a Basecamp source whose project or
/// to-do list is not an id.
fn validate(settings: &ProjectTaskSettings) -> Result<(), ErrorInfo> {
    let bad = |message: String| Err(error(ErrorCode::BadRequest, message));
    if settings.at_once == 0 {
        return bad("a project runs at least one of its tasks at once".into());
    }
    for source in &settings.sources {
        let ids = std::iter::once(&source.tracker_project).chain(source.filter.as_ref());
        if source.tracker == Tracker::Basecamp {
            for id in ids {
                if id.parse::<u64>().is_err() {
                    return bad(format!("`{id}` is not a Basecamp project's or list's id"));
                }
            }
        }
    }
    Ok(())
}

/// Every task picked up for the agent, as picked up, with where it stands. A task of a
/// tracker whose integration is off is left out.
fn agent_tasks(
    store: &mut HubStore,
    closed: &HashSet<(Tracker, String)>,
) -> super::store::Result<Vec<TrackerTask>> {
    let mut on = HashSet::new();
    for tracker in TRACKERS {
        if store.tracker_integration(tracker)?.is_some() {
            on.insert(tracker);
        }
    }
    let links = links(store)?;
    let mut tasks = Vec::new();
    for picked in store.picked_tasks()? {
        if !on.contains(&picked.tracker) {
            continue;
        }
        let closed = closed.contains(&(picked.tracker, picked.task_id.clone()));
        let standing = standing(
            store,
            picked.tracker,
            &picked.task_id,
            closed,
            TaskState::Queued,
        )?;
        let key = (picked.tracker, picked.tracker_project.clone());
        tasks.push(TrackerTask {
            task: TaskRef {
                tracker: picked.tracker,
                task_id: picked.task_id,
                url: picked.url,
            },
            title: picked.title,
            tracker_project_name: links
                .get(&key)
                .map_or_else(|| picked.tracker_project.clone(), |(_, name)| name.clone()),
            tracker_project: picked.tracker_project,
            section: TaskSection::ForTheAgent,
            project_id: Some(picked.project_id),
            state: standing.state,
            host_id: standing.host_id,
            session_id: standing.session_id,
            pr_url: standing.pr_url,
            message: standing.message,
        });
    }
    Ok(tasks)
}

/// Each tracker project a source links, with the herder project it feeds and its name.
fn links(
    store: &mut HubStore,
) -> super::store::Result<HashMap<(Tracker, String), (ProjectId, String)>> {
    Ok(store
        .all_task_settings()?
        .into_iter()
        .flat_map(|settings| {
            let project = settings.project_id;
            settings.sources.into_iter().map(move |source| {
                (
                    (source.tracker, source.tracker_project),
                    (project.clone(), source.name),
                )
            })
        })
        .collect())
}

/// Where a task stands, from its latest run.
struct Standing {
    state: TaskState,
    host_id: Option<HostId>,
    session_id: Option<SessionId>,
    pr_url: Option<String>,
    message: Option<String>,
}

/// Where the task `task_id` stands from its latest run: `unrun` before it has one, and closed
/// in tracker when `closed` or its run ended so.
fn standing(
    store: &mut HubStore,
    tracker: Tracker,
    task_id: &str,
    closed: bool,
    unrun: TaskState,
) -> super::store::Result<Standing> {
    let latest = store.task_runs(tracker, task_id)?.into_iter().next();
    let spec = match &latest {
        Some(run) => store.task_run(&run.run_id)?,
        None => None,
    };
    let pr_url = spec.and_then(|spec| spec.pr_url);
    let closed = closed
        || latest
            .as_ref()
            .and_then(|run| run.message.as_deref())
            .is_some_and(|message| message.ends_with(CLOSED));
    let state = match (&latest, closed) {
        (_, true) => TaskState::ClosedInTracker,
        (None, false) => unrun,
        (Some(run), false) => match run.state {
            RunState::Pending => TaskState::Queued,
            RunState::Running => TaskState::Running,
            RunState::Done if pr_url.is_some() => TaskState::PrOpen,
            RunState::Done | RunState::Failed | RunState::Missed => TaskState::Failed,
            RunState::Skipped => TaskState::ClosedInTracker,
        },
    };
    let message = (state == TaskState::Failed).then(|| {
        latest
            .as_ref()
            .and_then(|run| run.message.clone())
            .unwrap_or_else(|| "it ended without a pull request".to_owned())
    });
    Ok(Standing {
        state,
        host_id: latest.as_ref().and_then(|run| run.host_id.clone()),
        session_id: latest.as_ref().and_then(|run| run.session_id.clone()),
        pr_url,
        message,
    })
}

/// The link a comment gives to a session: it opens in the herder app.
fn session_link(host: &HostId, session: &SessionId) -> String {
    format!("herder://session?host={host}&session={session}")
}

/// A tracker's name for people.
fn tracker_name(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::Basecamp => "Basecamp",
        Tracker::Jira => "Jira",
    }
}

/// The first prompt of a task's session: `template`, or [`DEFAULT_TASK_TEMPLATE`], filled in
/// with the task.
pub(crate) fn prompt(template: Option<&str>, tracker: Tracker, details: &Details) -> String {
    let or_none = |text: String| {
        if text.is_empty() {
            "None.".to_owned()
        } else {
            text
        }
    };
    let comments = or_none(details.comments.join("\n\n"));
    let attachments = or_none(
        details
            .attachments
            .iter()
            .map(|(name, url)| format!("- {name}: {url}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let description = or_none(details.description.trim().to_owned());
    fill(
        template.unwrap_or(DEFAULT_TASK_TEMPLATE),
        &[
            ("title", &details.title),
            ("url", &details.url),
            ("description", &description),
            ("comments", &comments),
            ("attachments", &attachments),
            ("tracker", tracker_name(tracker)),
        ],
    )
}

/// `template` with each `{name}` of `values` replaced by its value, as plain text in one pass:
/// what a value holds is never replaced again, and any other `{...}` stays as written.
pub(crate) fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let placeholder = values.iter().find(|(name, _)| {
            after
                .strip_prefix(name)
                .is_some_and(|tail| tail.starts_with('}'))
        });
        match placeholder {
            Some((name, value)) => {
                out.push_str(value);
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Waits up to `grace` for what `run`'s session left, as its host replicates it: once the
/// hub holds the session at rest with a pull request, it goes at once; else, at the end of
/// `grace`, with what it has. The pull request is the session's latest tracked one, else the
/// last pull request address in its final message.
async fn outcome(store: &Arc<Mutex<HubStore>>, run: ScheduleRun, grace: Duration) -> Finished {
    let (Some(host), Some(session)) = (run.host_id.clone(), run.session_id.clone()) else {
        return Finished {
            run,
            pr_url: None,
            reply: None,
        };
    };
    let deadline = tokio::time::Instant::now() + grace;
    // What was read of the session so far: up to `after`, and its last reply.
    let (mut after, mut reply) = (0, None);
    loop {
        let (host_id, session_id, last) = (host.clone(), session.clone(), reply.clone());
        let read = blocking(store, move |store| {
            let summary = store.summary(&host_id, &session_id)?;
            let held = store.held(&host_id, &session_id)?;
            let (mut after, mut reply) = (after, last);
            loop {
                let records = store.records(&host_id, &session_id, after, 512)?;
                let Some(newest) = records.last() else { break };
                after = newest.seq;
                for record in &records {
                    if record.body.event_type() != "item_added" {
                        continue;
                    }
                    if let EventBody::ItemAdded { item } = record.body.decode()
                        && let ItemBody::AssistantMessage { text } = item.body
                    {
                        reply = Some(text);
                    }
                }
            }
            Ok((summary, held, after, reply))
        })
        .await;
        let summary = match read {
            Ok((summary, held, read_to, last)) => {
                (after, reply) = (read_to, last);
                summary.filter(|summary| held >= summary.head_seq)
            }
            Err(err) => {
                warn!(run_id = %run.run_id, "cannot read a task run's session: {err:#}");
                None
            }
        };
        let at_rest = summary
            .as_ref()
            .is_some_and(|summary| summary.status != SessionStatus::Running);
        let pr_url = summary
            .as_ref()
            .and_then(|summary| summary.prs.last())
            .map(|pr| pr.url.clone())
            .or_else(|| reply.as_deref().and_then(pull_request_in));
        if (at_rest && pr_url.is_some()) || tokio::time::Instant::now() >= deadline {
            return Finished { run, pr_url, reply };
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The last pull request address in `text`, such as `https://github.com/org/app/pull/7`.
pub(crate) fn pull_request_in(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '[' | ']'))
        .map(|word| word.trim_end_matches(['.', ',', ';', ':', '!', '?', '"', '\'']))
        .rfind(|word| {
            (word.starts_with("https://") || word.starts_with("http://"))
                && word.rsplit_once("/pull/").is_some_and(|(_, number)| {
                    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
                })
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests;
