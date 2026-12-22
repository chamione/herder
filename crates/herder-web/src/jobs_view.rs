//! A hub's Scheduled jobs (`docs/specs/scheduled-jobs.md`), as the apps' `JobsPage`, `JobPage`
//! and `JobSheet`. While it is off, owners turn it on; members are told it is off. While it is
//! on: its jobs, each with its schedule in words, its next run and how its last run went, and
//! Turn off; a job's page with its schedule and runs, each run opening its session; and the
//! form that creates or edits one. Owners change jobs; members see them. The pages ask the hub
//! again after every change, every 15 seconds while shown, and from Reload.

use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, HostId, ProjectId, Provider, Role, ScheduleId, ScheduleRun,
    ScheduleSummary, ScheduledJobs, SessionId, Timestamp,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::hub::{self, provider_name};
use crate::hub_page_view::{Load, ask};
use crate::jobs::{self, Form, NEEDS, PROVIDERS};
use crate::machine_view::watch;
use crate::session_view::Opened;

/// How often an open page asks the hub again.
const POLL: Duration = Duration::from_secs(15);

/// Runs `reload` every [`POLL`] while the page is shown.
fn poll(reload: impl Fn() + 'static) {
    if let Ok(handle) = set_interval_with_handle(reload, POLL) {
        on_cleanup(move || handle.clear());
    }
}

/// Every hub of the fleet with how Scheduled jobs stands on it, for a fleet with several.
// screen: scheduled-jobs-hubs
#[component]
pub fn ScheduledJobsHubs(ctx: Ctx, open: Callback<HostId>) -> impl IntoView {
    let machines = ctx.machines;
    let hubs = Memo::new(move |_| {
        machines.with(|m| {
            m.iter()
                .filter(|m| hub::is_hub(m))
                .map(|m| (m.host_id.clone(), m.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let rows = move || {
        hubs.get()
            .into_iter()
            .map(|(host_id, name)| {
                let standing = RwSignal::new(Load::<ScheduledJobs>::Asking);
                let (client, asked) = (ctx.client.clone(), host_id.clone());
                spawn_local(async move {
                    standing.set(
                        match ask(&client, asked, CommandBody::GetScheduledJobs).await {
                            Ok(CommandResult::ScheduledJobs { integration }) => {
                                Load::Loaded(integration)
                            }
                            Ok(_) => Load::Failed("no answer".to_owned()),
                            Err(err) => Load::Failed(err),
                        },
                    );
                });
                let line = move || match standing.get() {
                    Load::Asking => "Asking…".to_owned(),
                    Load::Loaded(i) if i.enabled => "On".to_owned(),
                    Load::Loaded(_) => "Off".to_owned(),
                    Load::Failed(why) => format!("Couldn’t ask: {why}"),
                };
                let id = host_id.clone();
                view! {
                    <li class="session" data-host=host_id.to_string()>
                        <button class="task-row" on:click=move |_| open.run(id.clone())>
                            <span class="task-text">
                                <span class="session-title">{name}</span>
                                <span class="task-line secondary-text">{line}</span>
                            </span>
                            <span class="chevron" aria-hidden="true">"›"</span>
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <div class="jobs-hubs">
            <p class="secondary-text">"Each hub keeps its own jobs and sends their runs to its owners’ machines marked 24/7."</p>
            <ul class="sessions card">{rows}</ul>
        </div>
    }
}

/// What the Jobs pages work with: the hub, whether you own it, and the fleet's projects and
/// hosts by name.
#[derive(Clone)]
pub struct JobsCtx {
    pub ctx: Ctx,
    pub hub: HostId,
    pub owned: Signal<bool>,
    pub hub_name: Signal<String>,
}

impl JobsCtx {
    pub fn new(ctx: &Ctx, hub: HostId) -> Self {
        let machine = watch(ctx, hub.clone());
        Self {
            ctx: ctx.clone(),
            hub,
            owned: Signal::derive(move || {
                machine.with(|m| m.as_ref().and_then(|m| m.role)) == Some(Role::Owner)
            }),
            hub_name: Signal::derive(move || {
                machine.with(|m| m.as_ref().map(|m| m.name.clone()).unwrap_or_default())
            }),
        }
    }

    /// Every project the fleet lists, by name.
    fn projects(&self) -> Vec<(ProjectId, String)> {
        let mut projects: Vec<(ProjectId, String)> = Vec::new();
        self.ctx.machines.with_untracked(|machines| {
            for project in machines.iter().flat_map(|m| &m.projects) {
                if !projects.iter().any(|(id, _)| id == &project.project_id) {
                    projects.push((project.project_id.clone(), project.name.clone()));
                }
            }
        });
        projects.sort_by_key(|(_, name)| name.to_lowercase());
        projects
    }

    fn project_name(&self, id: &ProjectId) -> String {
        self.projects()
            .into_iter()
            .find(|(p, _)| p == id)
            .map(|(_, name)| name)
            .unwrap_or_else(|| {
                let id = id.to_string();
                id.rsplit('/').next().unwrap_or(&id).to_owned()
            })
    }

    fn host_name(&self, id: &HostId) -> String {
        self.ctx.machines.with_untracked(|machines| {
            machines
                .iter()
                .find(|m| &m.host_id == id)
                .map(|m| m.name.clone())
                .or_else(|| {
                    machines
                        .iter()
                        .flat_map(|m| &m.hosts)
                        .find(|h| &h.host_id == id)
                        .map(|h| h.host_name.clone())
                })
                .unwrap_or_else(|| id.to_string())
        })
    }

    /// How a run's session opens: through its own machine when this browser is signed in
    /// there, else through the hub.
    fn opened(&self, host_id: Option<&HostId>, session_id: SessionId) -> Opened {
        let via = host_id
            .filter(|host| {
                self.ctx
                    .machines
                    .with_untracked(|m| m.iter().any(|m| &&m.host_id == host))
            })
            .cloned()
            .unwrap_or_else(|| self.hub.clone());
        Opened { via, session_id }
    }
}

/// A hub's Scheduled jobs: while off, what it does and Turn on; while on, its jobs, New job and
/// Turn off.
// screen: jobs
#[component]
pub fn JobsPage(jobs: JobsCtx, open: Callback<ScheduleId>) -> impl IntoView {
    let integration = RwSignal::new(Load::<ScheduledJobs>::Asking);
    let list = RwSignal::new(Load::<Vec<ScheduleSummary>>::Asking);
    let error = RwSignal::new(None::<String>);
    let creating = RwSignal::new(false);
    let client = jobs.ctx.client.clone();
    let hub = jobs.hub.clone();
    let reload = {
        let (client, hub) = (client.clone(), hub.clone());
        Callback::new(move |()| {
            let (client, hub) = (client.clone(), hub.clone());
            spawn_local(async move {
                let got = match ask(&client, hub.clone(), CommandBody::GetScheduledJobs).await {
                    Ok(CommandResult::ScheduledJobs { integration }) => Load::Loaded(integration),
                    Ok(_) => {
                        Load::Failed("the hub did not say how Scheduled jobs stands".to_owned())
                    }
                    Err(err) => Load::Failed(err),
                };
                let on = matches!(&got, Load::Loaded(i) if i.enabled);
                // A failure to ask again keeps what was read.
                if !(matches!(got, Load::Failed(_))
                    && matches!(integration.get_untracked(), Load::Loaded(_)))
                {
                    integration.set(got);
                }
                if on {
                    let listed = match ask(&client, hub, CommandBody::ListSchedules).await {
                        Ok(CommandResult::Schedules { schedules }) => Load::Loaded(schedules),
                        Ok(_) => Load::Failed("the hub did not list its jobs".to_owned()),
                        Err(err) => Load::Failed(err),
                    };
                    if list.get_untracked() != listed {
                        list.set(listed);
                    }
                }
            });
        })
    };
    reload.run(());
    poll(move || reload.run(()));
    let set = {
        let (client, hub) = (client.clone(), hub.clone());
        Callback::new(move |enabled: bool| {
            let (client, hub) = (client.clone(), hub.clone());
            error.set(None);
            spawn_local(async move {
                match ask(&client, hub, CommandBody::SetScheduledJobs { enabled }).await {
                    Ok(_) => reload.run(()),
                    Err(err) => error.set(Some(err)),
                }
            });
        })
    };
    let owned = jobs.owned;
    let hub_name = jobs.hub_name;
    let refused = move || {
        error
            .get()
            .map(|e| view! { <p class="error" role="alert">{format!("The hub refused: {e}")}</p> })
    };
    let jobs_list = jobs.clone();
    let body = move || {
        match integration.get() {
        Load::Asking => view! { <p class="secondary-text">"Asking the hub…"</p> }.into_any(),
        Load::Failed(why) => view! {
            <p class="error" role="alert">{format!("Couldn’t read Scheduled jobs on {}: {why}", hub_name.get())}</p>
        }
        .into_any(),
        Load::Loaded(i) if !i.enabled => {
            view! { <Setup hub_name=hub_name owned=owned turn_on=Callback::new(move |()| set.run(true)) /> }.into_any()
        }
        Load::Loaded(_) => {
            let jobs = jobs_list.clone();
            let now = Timestamp::now();
            let rows = move || match list.get() {
                Load::Asking => view! { <li class="session secondary-text">"Reading the jobs…"</li> }.into_any(),
                Load::Failed(why) => view! {
                    <li class="session error">{format!("Couldn’t load the jobs: {why}")}</li>
                }
                .into_any(),
                Load::Loaded(list) if list.is_empty() => view! {
                    <li class="session secondary-text">
                        {if owned.get() {
                            "No jobs yet. A job runs a prompt on a project on a schedule, on one of your machines marked 24/7. Add one with New job."
                        } else {
                            "No jobs yet. The hub’s owners schedule them."
                        }}
                    </li>
                }
                .into_any(),
                Load::Loaded(list) => list
                    .into_iter()
                    .map(|job| view! { <JobRow jobs=jobs.clone() job=job now=now open=open /> })
                    .collect_view()
                    .into_any(),
            };
            let status = move || {
                list.with(|list| match list {
                    Load::Loaded(list) => {
                        let paused = list.iter().filter(|j| j.schedule.paused).count();
                        let mut said = vec![match list.len() {
                            1 => "1 job".to_owned(),
                            n => format!("{n} jobs"),
                        }];
                        if paused > 0 {
                            said.push(format!("{paused} paused"));
                        }
                        said.push(format!("on {}", hub_name.get()));
                        said.join(" · ")
                    }
                    _ => format!("on {}", hub_name.get()),
                })
            };
            let editor = {
                let jobs = jobs_list.clone();
                move || {
                    creating.get().then(|| {
                        let timezone = jobs::own_timezone();
                        let project = jobs.projects().first().map(|(id, _)| id.clone());
                        view! {
                            <JobEditor
                                jobs=jobs.clone()
                                editing=None
                                form=Form::new(project.as_ref(), timezone)
                                done=Callback::new(move |saved: Option<ScheduleSummary>| {
                                    creating.set(false);
                                    if saved.is_some() { reload.run(()); }
                                })
                            />
                        }
                    })
                }
            };
            view! {
                <div class="page-actions">
                    <p class="secondary-text jobs-status">{status}</p>
                    <button class="secondary" on:click=move |_| reload.run(())>"Reload"</button>
                    <Show when=move || owned.get()>
                        <button class="primary" data-action="new-job" on:click=move |_| creating.set(true)>"New job…"</button>
                    </Show>
                </div>
                {editor}
                <section class="page-section">
                    <h2 class="section-heading">"Jobs"</h2>
                    <ul class="sessions card jobs-list">{rows}</ul>
                </section>
                <Show
                    when=move || owned.get()
                    fallback=|| view! { <p class="footnote">"Only the hub’s owners create and change jobs; you can see them and their runs."</p> }
                >
                    <div class="callout">
                        <p class="caption secondary-text">"Turning it off stops every job firing. The jobs and their runs are kept."</p>
                        <button class="danger small" data-action="turn-off-jobs" on:click=move |_| set.run(false)>"Turn off"</button>
                    </div>
                </Show>
            }
            .into_any()
        }
    }
    };
    view! {
        <div class="jobs-page" data-host=hub.to_string()>
            {refused}
            {body}
        </div>
    }
}

/// Scheduled jobs while it is off: for owners, what it does and Turn on; for members, that it
/// is off.
// screen: scheduled-jobs-setup
#[component]
fn Setup(hub_name: Signal<String>, owned: Signal<bool>, turn_on: Callback<()>) -> impl IntoView {
    view! {
        <section class="page-section jobs-setup">
            <h2 class="section-heading">{move || format!("Off on {}", hub_name.get())}</h2>
            <div class="card padded">
                <Show
                    when=move || owned.get()
                    fallback=move || view! {
                        <p>{move || format!("Scheduled jobs is off on {}. The hub’s owners turn it on.", hub_name.get())}</p>
                    }
                >
                    <p>{move || format!(
                        "Run prompts on a schedule on your machines. {} keeps the jobs and their clock, and sends each run to one of your machines marked 24/7. Mark a machine 24/7 on its page.",
                        hub_name.get()
                    )}</p>
                    <div class="actions">
                        <button class="primary" data-action="turn-on-jobs" on:click=move |_| turn_on.run(())>"Turn on"</button>
                    </div>
                </Show>
            </div>
        </section>
    }
}

/// A job: its name, its schedule in words and next run, and how its last run went.
#[component]
fn JobRow(
    jobs: JobsCtx,
    job: ScheduleSummary,
    now: Timestamp,
    open: Callback<ScheduleId>,
) -> impl IntoView {
    let spec = &job.schedule.spec;
    let line = format!(
        "{} · {} · {}",
        jobs::when_words(&spec.when, &spec.timezone),
        jobs.project_name(&spec.project_id),
        jobs::next_words(&job, now)
    );
    let last = match &job.last_run {
        Some(run) => {
            let (said, class) = jobs::outcome(run.state);
            let said = said.split(':').next().unwrap_or(said).to_owned();
            view! { <span class=format!("tag run-{class}")>{said}</span> }.into_any()
        }
        None => view! { <span class="caption secondary-text">"No runs yet"</span> }.into_any(),
    };
    let id = job.schedule.schedule_id.clone();
    view! {
        <li class="session" data-job=spec.name.clone()>
            <button class="task-row" on:click=move |_| open.run(id.clone())>
                <span class="task-text">
                    <span class="session-title">{spec.name.clone()}</span>
                    <span class="task-line secondary-text">{line}</span>
                </span>
                {job.schedule.paused.then(|| view! { <span class="tag">"Paused"</span> })}
                {last}
                <span class="chevron" aria-hidden="true">"›"</span>
            </button>
        </li>
    }
}

/// A job's page: Run now, Pause or Resume, Edit and Delete for owners; its schedule, its
/// prompt and its runs, each opening its session.
// screen: job-page
#[component]
pub fn JobPage(
    jobs: JobsCtx,
    id: ScheduleId,
    back: Callback<()>,
    open_session: Callback<Opened>,
) -> impl IntoView {
    let job = RwSignal::new(Load::<(ScheduleSummary, Vec<ScheduleRun>)>::Asking);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(false);
    let deleting = RwSignal::new(false);
    let client = jobs.ctx.client.clone();
    let hub = jobs.hub.clone();
    let send = {
        let (client, hub) = (client.clone(), hub.clone());
        Callback::new(move |command: CommandBody| {
            let (client, hub) = (client.clone(), hub.clone());
            let deletes = matches!(command, CommandBody::DeleteSchedule { .. });
            let reading = matches!(command, CommandBody::GetSchedule { .. });
            spawn_local(async move {
                match ask(&client, hub, command).await {
                    Ok(CommandResult::Schedule { schedule, runs }) => {
                        job.set(Load::Loaded((*schedule, runs)));
                        error.set(None);
                    }
                    Ok(_) if deletes => back.run(()),
                    Ok(_) => {}
                    Err(err) if reading && !matches!(job.get_untracked(), Load::Loaded(_)) => {
                        job.set(Load::Failed(err))
                    }
                    Err(err) => error.set(Some(err)),
                }
            });
        })
    };
    let get = {
        let id = id.clone();
        move || {
            send.run(CommandBody::GetSchedule {
                schedule_id: id.clone(),
            })
        }
    };
    get();
    poll(get.clone());
    let owned = jobs.owned;
    let body = move || match job.get() {
        Load::Asking => view! { <p class="secondary-text">"Reading the job…"</p> }.into_any(),
        Load::Failed(why) => view! {
            <p class="error" role="alert">{format!("Couldn’t load the job: {why}")}</p>
        }
        .into_any(),
        Load::Loaded((summary, runs)) => {
            let jobs = jobs.clone();
            let now = Timestamp::now();
            let spec = summary.schedule.spec.clone();
            let paused = summary.schedule.paused;
            let id = summary.schedule.schedule_id.clone();
            let provider = match (&spec.provider, &spec.model) {
                (None, None) => "The project’s".to_owned(),
                (Some(p), None) => provider_name(p),
                (None, Some(model)) => format!("The project’s, with {model}"),
                (Some(p), Some(model)) => format!("{} · {model}", provider_name(p)),
            };
            let needs = if spec.needs.is_empty() {
                "Any of your machines with the project".to_owned()
            } else {
                spec.needs
                    .iter()
                    .filter_map(|need| {
                        NEEDS
                            .iter()
                            .find(|(n, _)| n == need)
                            .map(|(_, name)| (*name).to_owned())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let rows = [
                ("Runs", jobs::when_words(&spec.when, &spec.timezone)),
                (
                    "Next run",
                    jobs::next_words(&summary, now)
                        .trim_start_matches("Next ")
                        .to_owned(),
                ),
                ("Project", jobs.project_name(&spec.project_id)),
                ("Provider", provider),
                ("Needs", needs),
                (
                    "Waits for a machine",
                    format!(
                        "Up to {}, then it is missed",
                        jobs::deadline_words(spec.deadline_secs)
                    ),
                ),
            ]
            .into_iter()
            .map(|(label, value)| {
                view! {
                    <div class="kv-row">
                        <span class="kv-label secondary-text">{label}</span>
                        <span class="kv-value">{value}</span>
                    </div>
                }
            })
            .collect_view();
            let history = if runs.is_empty() {
                view! { <li class="session secondary-text">"No runs yet."</li> }.into_any()
            } else {
                runs.into_iter()
                    .map(|run| view! { <RunRow jobs=jobs.clone() run=run timezone=spec.timezone.clone() open=open_session /> })
                    .collect_view()
                    .into_any()
            };
            let actions = {
                let id = id.clone();
                move || {
                    owned.get().then(|| {
                        let (run, pause, delete) = (id.clone(), id.clone(), id.clone());
                        view! {
                            <div class="page-actions job-actions">
                                <button class="primary" data-action="run-now"
                                    on:click=move |_| send.run(CommandBody::RunSchedule { schedule_id: run.clone() })>"Run now"</button>
                                <button class="secondary" data-action="pause"
                                    on:click=move |_| send.run(CommandBody::PauseSchedule { schedule_id: pause.clone(), paused: !paused })>
                                    {if paused { "Resume" } else { "Pause" }}
                                </button>
                                <button class="secondary" data-action="edit-job" on:click=move |_| editing.set(true)>"Edit…"</button>
                                <button class="danger" on:click=move |_| deleting.set(true)>"Delete…"</button>
                            </div>
                            <Show when=move || deleting.get()>
                                <div class="confirm" role="alertdialog">
                                    <p>"Delete this job? It no longer runs, and its run history is deleted with it. A run going now carries on as any other session."</p>
                                    <div class="actions">
                                        <button class="secondary" on:click=move |_| deleting.set(false)>"Cancel"</button>
                                        <button class="danger" data-action="delete-job" on:click={
                                            let delete = delete.clone();
                                            move |_| send.run(CommandBody::DeleteSchedule { schedule_id: delete.clone() })
                                        }>"Delete"</button>
                                    </div>
                                </div>
                            </Show>
                        }
                    })
                }
            };
            let editor = {
                let (jobs, spec, id) = (jobs.clone(), spec.clone(), id.clone());
                move || {
                    editing.get().then(|| view! {
                        <JobEditor
                            jobs=jobs.clone()
                            editing=Some(id.clone())
                            form=Form::of(&spec)
                            done=Callback::new(move |saved: Option<ScheduleSummary>| {
                                editing.set(false);
                                if let Some(saved) = saved {
                                    job.update(|job| if let Load::Loaded((summary, _)) = job { *summary = saved; });
                                }
                            })
                        />
                    })
                }
            };
            view! {
                <div class="job-head">
                    <h2 class="sub-heading">{spec.name.clone()}</h2>
                    {paused.then(|| view! { <span class="tag">"Paused"</span> })}
                </div>
                {actions}
                {editor}
                <section class="page-section">
                    <h2 class="section-heading">"Schedule"</h2>
                    <div class="card padded kv">{rows}</div>
                </section>
                <section class="page-section">
                    <h2 class="section-heading">"Prompt"</h2>
                    <pre class="card padded job-prompt">{spec.prompt.clone()}</pre>
                </section>
                <section class="page-section">
                    <h2 class="section-heading">"Runs"</h2>
                    <ul class="sessions card">{history}</ul>
                </section>
            }
            .into_any()
        }
    };
    view! {
        <div class="job-page" data-job=id.to_string()>
            {move || error.get().map(|e| view! { <p class="error" role="alert">{format!("The hub refused: {e}")}</p> })}
            {body}
        </div>
    }
}

/// A run: when it fired, how it went, where and for how long; it opens its session.
#[component]
fn RunRow(
    jobs: JobsCtx,
    run: ScheduleRun,
    timezone: String,
    open: Callback<Opened>,
) -> impl IntoView {
    let (said, class) = jobs::outcome(run.state);
    let mut status = vec![said.to_owned()];
    if let Some(host) = &run.host_id {
        status.push(format!("on {}", jobs.host_name(host)));
    }
    if let Some(ended) = run.ended_at {
        let took = ended.as_second() - run.fired_at.as_second();
        status.push(format!("took {}", hub::span(took)));
    }
    if let Some(message) = &run.message {
        status.push(message.clone());
    }
    let fired = jobs::local(run.fired_at, &timezone);
    let opened = run
        .session_id
        .clone()
        .map(|session| jobs.opened(run.host_id.as_ref(), session));
    let text = view! {
        <span class=format!("glyph {class}") aria-hidden="true"></span>
        <span class="task-text">
            <span class="session-title">{fired}</span>
            <span class="task-line secondary-text">{status.join(" · ")}</span>
        </span>
    };
    match opened {
        Some(opened) => view! {
            <li class="session">
                <button class="task-row" title="Open the run’s session" on:click=move |_| open.run(opened.clone())>
                    {text}
                    <span class="chevron" aria-hidden="true">"›"</span>
                </button>
            </li>
        }
        .into_any(),
        None => view! { <li class="session">{text}</li> }.into_any(),
    }
}

/// New job and Edit job: its name, prompt and project; when it runs; and what runs it.
// screen: job-editor
#[component]
fn JobEditor(
    jobs: JobsCtx,
    editing: Option<ScheduleId>,
    form: Form,
    done: Callback<Option<ScheduleSummary>>,
) -> impl IntoView {
    let form = RwSignal::new(form);
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let projects = jobs.projects();
    let title = if editing.is_some() {
        "Edit job"
    } else {
        "New job"
    };
    let submit = if editing.is_some() { "Save" } else { "Create" };
    let client = jobs.ctx.client.clone();
    let hub = jobs.hub.clone();
    let save = move || {
        let spec = match form.with_untracked(Form::spec) {
            Ok(spec) => spec,
            Err(why) => return error.set(Some(why)),
        };
        let command = match editing.clone() {
            Some(schedule_id) => CommandBody::EditSchedule { schedule_id, spec },
            None => CommandBody::AddSchedule { spec },
        };
        let (client, hub) = (client.clone(), hub.clone());
        saving.set(true);
        error.set(None);
        spawn_local(async move {
            let saved = ask(&client, hub, command).await;
            saving.set(false);
            match saved {
                Ok(CommandResult::Schedule { schedule, .. }) => done.run(Some(*schedule)),
                Ok(_) => done.run(None),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let project_options = projects
        .iter()
        .map(|(id, name)| view! { <option value=id.to_string()>{name.clone()}</option> })
        .collect_view();
    let provider_options = PROVIDERS
        .iter()
        .map(|p| {
            let selected = form.with_untracked(|f| f.provider.as_ref() == Some(p));
            view! { <option value=p.as_str().to_owned() selected=selected>{provider_name(p)}</option> }
        })
        .collect_view();
    let needs = NEEDS
        .iter()
        .map(|(need, label)| {
            let need = *need;
            view! {
                <label class="check-row">
                    <input type="checkbox" prop:checked=move || form.with(|f| f.needs.contains(&need))
                        on:change=move |_| form.update(|f| match f.needs.iter().position(|n| *n == need) {
                            Some(at) => { f.needs.remove(at); }
                            None => f.needs.push(need),
                        }) />
                    <span>{format!("Needs {label}")}</span>
                </label>
            }
        })
        .collect_view();
    view! {
        <form class="card padded sheet job-editor" on:submit=move |ev| { ev.prevent_default(); save(); }>
            <div class="section-head">
                <div>
                    <h2 class="sub-heading">{title}</h2>
                    <p class="caption secondary-text">{move || format!("On {}", jobs.hub_name.get())}</p>
                </div>
                <button type="button" class="secondary small" on:click=move |_| done.run(None)>"Cancel"</button>
            </div>
            <label for="job-name">"Name"</label>
            <input id="job-name" autocomplete="off" placeholder="Nightly dependency check"
                prop:value=move || form.with(|f| f.name.clone())
                on:input=move |ev| form.update(|f| f.name = event_target_value(&ev)) />
            <label for="job-prompt">"Prompt"</label>
            <textarea id="job-prompt" rows="4"
                prop:value=move || form.with(|f| f.prompt.clone())
                on:input=move |ev| form.update(|f| f.prompt = event_target_value(&ev))></textarea>
            <p class="caption secondary-text">"Each run is a new session that starts with this."</p>
            <label for="job-project">"Project"</label>
            <input id="job-project" class="mono" list="job-projects" autocomplete="off" spellcheck="false"
                placeholder="github.com/owner/repo"
                prop:value=move || form.with(|f| f.project.clone())
                on:input=move |ev| form.update(|f| f.project = event_target_value(&ev)) />
            <datalist id="job-projects">{project_options}</datalist>
            <label for="job-runs">"Runs"</label>
            <select id="job-runs" on:change=move |ev| {
                let repeats = event_target_value(&ev) == "repeats";
                form.update(|f| f.repeats = repeats);
            }>
                <option value="repeats" selected=move || form.with(|f| f.repeats)>"On a schedule"</option>
                <option value="once" selected=move || form.with(|f| !f.repeats)>"Once"</option>
            </select>
            <Show
                when=move || form.with(|f| f.repeats)
                fallback=move || view! {
                    <label for="job-at">"At"</label>
                    <input id="job-at" type="datetime-local"
                        prop:value=move || form.with(|f| f.at.clone())
                        on:input=move |ev| form.update(|f| f.at = event_target_value(&ev)) />
                }
            >
                <label for="job-cron">"Cron: minute hour day month weekday"</label>
                <input id="job-cron" class="mono" autocomplete="off" spellcheck="false"
                    prop:value=move || form.with(|f| f.cron.clone())
                    on:input=move |ev| form.update(|f| f.cron = event_target_value(&ev)) />
                <p class="caption secondary-text">{move || form.with(|f| jobs::cron_words(&f.cron))}</p>
            </Show>
            <label for="job-timezone">"Timezone"</label>
            <input id="job-timezone" class="mono" autocomplete="off" spellcheck="false"
                prop:value=move || form.with(|f| f.timezone.clone())
                on:input=move |ev| form.update(|f| f.timezone = event_target_value(&ev)) />
            <p class="label">"Runs on"</p>
            <p class="caption secondary-text">"Any of the owners’ machines marked 24/7 that has the project, the provider and what it needs."</p>
            <label for="job-provider">"Provider"</label>
            <select id="job-provider" on:change=move |ev| {
                let value = event_target_value(&ev);
                form.update(|f| f.provider = (!value.is_empty()).then(|| Provider::from(value)));
            }>
                <option value="" selected=move || form.with(|f| f.provider.is_none())>"The project’s"</option>
                {provider_options}
            </select>
            <label for="job-model">"Model " <span class="secondary-text">"(optional)"</span></label>
            <input id="job-model" class="mono" autocomplete="off" spellcheck="false"
                prop:value=move || form.with(|f| f.model.clone())
                on:input=move |ev| form.update(|f| f.model = event_target_value(&ev)) />
            <div class="check-list">{needs}</div>
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            <div class="actions">
                <button class="primary" type="submit" data-action="save-job" disabled=move || saving.get()>
                    {submit}
                </button>
            </div>
        </form>
    }
}
