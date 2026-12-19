//! A hub's Scheduled jobs integration, as the Mac app's `JobsPage`, `JobPage` and `JobSheet`
//! (`docs/specs/scheduled-jobs.md`), opened from Integrations. While it is off, owners tick the
//! machines that run its jobs and turn it on; members are told it is off. While it is on: the
//! Jobs list, with each job's schedule in words, its next run and how its last run went, then
//! the machines that run them, each with its checkbox, and Turn off; a job's page with its
//! schedule, next run and run history, each run opening its session; and the sheet that
//! creates or edits one. Owners create, edit, pause, resume, run now and delete; members
//! see the same pages without the actions.
//!
//! The hub answers `get_scheduled_jobs`, `list_schedules` and `get_schedule`; the pages ask
//! again after every change, every 15 seconds while shown, and from their Reload button.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use herder_protocol::{
    CommandBody, CommandResult, HostId, JobsMachine, Need, ProjectId, Provider, Role, RunState,
    ScheduleId, ScheduleRun, ScheduleSpec, ScheduleSummary, ScheduleTime, ScheduledJobs,
    SessionId, Timestamp,
};

use crate::design::{self, DestructiveAction, Kind, Scope, Tone};
use crate::session_view::Sender;

/// How often an open page asks the hub again.
const POLL: Duration = Duration::from_secs(15);

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The providers a job may pick, in the order the editor lists them.
const PROVIDERS: [Provider; 6] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Cursor,
    Provider::Gemini,
    Provider::Grok,
    Provider::Opencode,
];

/// What a machine needs, in the editor's order, with its name.
const NEEDS: [(Need, &str); 3] = [
    (Need::Macos, "macOS"),
    (Need::Linux, "Linux"),
    (Need::Xcode, "Xcode"),
];

/// A cron expression in words, read in the job's timezone: "Every day at 03:00",
/// "Weekdays at 09:30", "Every 15 minutes". One it cannot say plainly is shown as it is.
pub fn cron_words(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let plain = || format!("Cron {}", fields.join(" "));
    let [minute, hour, dom, month, dow] = fields[..] else {
        return plain();
    };
    let number = |field: &str, max: u32| field.parse::<u32>().ok().filter(|n| *n <= max);
    if month != "*" {
        return plain();
    }
    if hour == "*" && dom == "*" && dow == "*" {
        if minute == "*" {
            return "Every minute".to_owned();
        }
        if let Some(step) = minute.strip_prefix("*/").and_then(|s| number(s, 59)) {
            return match step {
                1 => "Every minute".to_owned(),
                n => format!("Every {n} minutes"),
            };
        }
        if let Some(m) = number(minute, 59) {
            return format!("Every hour at :{m:02}");
        }
        return plain();
    }
    let (Some(m), Some(h)) = (number(minute, 59), number(hour, 23)) else {
        return plain();
    };
    let at = format!("{h:02}:{m:02}");
    match (dom, dow) {
        ("*", "*") => format!("Every day at {at}"),
        ("*", "1-5") => format!("Weekdays at {at}"),
        ("*", "0,6" | "6,0" | "6-7" | "6,7") => format!("Weekends at {at}"),
        ("*", days) => {
            let names: Option<Vec<&str>> = days
                .split(',')
                .map(|d| number(d, 7).map(|d| DAYS[d as usize % 7]))
                .collect();
            match names {
                Some(names) if names.len() == 1 => format!("Every {} at {at}", names[0]),
                Some(names) => {
                    let plural: Vec<String> = names.iter().map(|n| format!("{n}s")).collect();
                    format!("{} at {at}", crate::directory::list(&plural))
                }
                None => plain(),
            }
        }
        (day, "*") => match number(day, 31).filter(|d| *d > 0) {
            Some(day) => format!("Monthly on day {day} at {at}"),
            None => plain(),
        },
        _ => plain(),
    }
}

/// `at` in `timezone`, as a job's times are said: "17 Dec 2026, 03:00". In UTC when the
/// timezone is unknown here.
pub fn local(at: Timestamp, timezone: &str) -> String {
    let zoned = at
        .in_tz(timezone)
        .unwrap_or_else(|_| at.to_zoned_datetime(jiff::tz::TimeZone::UTC));
    zoned.strftime("%-d %b %Y, %H:%M").to_string()
}

/// When a job fires, in words, with its timezone: "Every day at 03:00 · Europe/Vilnius".
pub fn when_words(when: &ScheduleTime, timezone: &str) -> String {
    match when {
        ScheduleTime::Cron(expr) => format!("{} · {timezone}", cron_words(expr)),
        ScheduleTime::At(at) => format!("Once, {} · {timezone}", local(*at, timezone)),
    }
}

/// "in 5 h", as the Jobs list says a next run.
pub fn until(at: Timestamp, now: Timestamp) -> String {
    let seconds = (at.as_second() - now.as_second()).max(0);
    match seconds {
        ..60 => "in under a minute".to_owned(),
        60..3600 => format!("in {} min", seconds / 60),
        3600..86_400 => format!("in {} h", seconds / 3600),
        _ => format!("in {} d", seconds / 86_400),
    }
}

/// What the list and page say of a job's next run.
pub fn next_words(job: &ScheduleSummary, now: Timestamp) -> String {
    if job.schedule.paused {
        return "Paused".to_owned();
    }
    match job.next_fire {
        Some(next) => format!(
            "Next {} ({})",
            until(next, now),
            local(next, &job.schedule.spec.timezone)
        ),
        None => "No run ahead".to_owned(),
    }
}

/// A run's outcome, as its row says it, and the tone of its dot.
pub fn outcome(state: RunState) -> (&'static str, Tone) {
    match state {
        RunState::Pending => ("Waiting for a machine", Tone::Info),
        RunState::Running => ("Running", Tone::Info),
        RunState::Done => ("Done", Tone::Success),
        RunState::Failed => ("Failed", Tone::Danger),
        RunState::Skipped => ("Skipped: the previous run was still going", Tone::Warning),
        RunState::Missed => ("Missed: no machine took it in time", Tone::Warning),
    }
}

/// The creator's timezone: this computer's, by its IANA name, or UTC.
pub fn own_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

/// What the create and edit sheet holds, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub name: String,
    pub prompt: String,
    pub project: Option<ProjectId>,
    /// Whether it repeats on `cron`, else fires once at `at`.
    pub repeats: bool,
    pub cron: String,
    /// "2026-12-24 09:00", in `timezone`.
    pub at: String,
    pub timezone: String,
    pub provider: Option<Provider>,
    pub model: String,
    pub needs: Vec<Need>,
    pub deadline_secs: u64,
}

impl Form {
    /// A new job: every day at 03:00 in this computer's timezone.
    pub fn new(project: Option<ProjectId>) -> Self {
        Self {
            project,
            repeats: true,
            cron: "0 3 * * *".to_owned(),
            timezone: own_timezone(),
            deadline_secs: herder_protocol::DEFAULT_SCHEDULE_DEADLINE_SECS,
            ..Self::default()
        }
    }

    /// The job as it is, to edit.
    pub fn of(spec: &ScheduleSpec) -> Self {
        let (repeats, cron, at) = match &spec.when {
            ScheduleTime::Cron(expr) => (true, expr.clone(), String::new()),
            ScheduleTime::At(at) => (
                false,
                String::new(),
                at.in_tz(&spec.timezone)
                    .map(|z| z.strftime("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default(),
            ),
        };
        Self {
            name: spec.name.clone(),
            prompt: spec.prompt.clone(),
            project: Some(spec.project_id.clone()),
            repeats,
            cron,
            at,
            timezone: spec.timezone.clone(),
            provider: spec.provider.clone(),
            model: spec.model.clone().unwrap_or_default(),
            needs: spec.needs.clone(),
            deadline_secs: spec.deadline_secs,
        }
    }

    /// The job's spec, or what to fix first.
    pub fn spec(&self) -> Result<ScheduleSpec, String> {
        let name = self.name.trim();
        if name.is_empty() || name.contains('\n') {
            return Err("Give the job a name, on one line.".to_owned());
        }
        let prompt = self.prompt.trim();
        if prompt.is_empty() {
            return Err("Write the prompt each run starts with.".to_owned());
        }
        let Some(project_id) = self.project.clone() else {
            return Err("Pick the project each run works on.".to_owned());
        };
        let timezone = self.timezone.trim();
        if jiff::tz::TimeZone::get(timezone).is_err() {
            return Err(format!(
                "{timezone:?} is not a timezone herder knows. Use an IANA name, such as \
                 Europe/Vilnius."
            ));
        }
        let when = if self.repeats {
            let fields: Vec<&str> = self.cron.split_whitespace().collect();
            if fields.len() != 5 {
                return Err(
                    "A schedule is 5 fields: minute, hour, day of month, month, day of week, \
                     such as 0 3 * * * for every day at 03:00."
                        .to_owned(),
                );
            }
            ScheduleTime::Cron(fields.join(" "))
        } else {
            let at = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", self.at.trim())
                .ok()
                .and_then(|civil| civil.in_tz(timezone).ok())
                .map(|zoned| zoned.timestamp())
                .ok_or("Give the time as 2026-12-24 09:00.")?;
            ScheduleTime::At(at)
        };
        let model = self.model.trim();
        Ok(ScheduleSpec {
            name: name.to_owned(),
            prompt: prompt.to_owned(),
            when,
            timezone: timezone.to_owned(),
            project_id,
            provider: self.provider.clone(),
            model: (!model.is_empty()).then(|| model.to_owned()),
            needs: self.needs.clone(),
            deadline_secs: self.deadline_secs,
        })
    }
}

/// Opens a run's session: its host, then its id.
pub type OpenSession = Rc<dyn Fn(&HostId, &SessionId)>;

/// A job and its runs, newest first.
type JobAndRuns = (ScheduleSummary, Vec<ScheduleRun>);

/// What the Jobs pages need from Hub.
pub struct Context {
    pub hub: HostId,
    pub hub_name: String,
    pub sender: Sender,
    /// Whether this device's user owns the hub: only owners change jobs.
    pub owned: bool,
    /// Every project the fleet lists, by name.
    pub projects: Vec<(ProjectId, String)>,
    /// Every host's name.
    pub hosts: Vec<(HostId, String)>,
    pub nav: adw::NavigationView,
    /// Opens a run's session: its host, then its id.
    pub open_session: OpenSession,
}

impl Context {
    /// The context of `hub`'s Scheduled jobs among `machines`, on `nav`; `None` when the hub
    /// is not one of them.
    pub fn of(
        machines: &[herder_client_core::Machine],
        hub: &HostId,
        sender: Sender,
        nav: adw::NavigationView,
        open_session: OpenSession,
    ) -> Option<Self> {
        let machine = machines.iter().find(|m| &m.host_id == hub)?;
        let mut projects: Vec<(ProjectId, String)> = Vec::new();
        for project in machines.iter().flat_map(|m| &m.projects) {
            if !projects.iter().any(|(id, _)| id == &project.project_id) {
                projects.push((project.project_id.clone(), project.name.clone()));
            }
        }
        projects.sort_by_key(|(_, name)| name.to_lowercase());
        let mut hosts: Vec<(HostId, String)> = machines
            .iter()
            .map(|m| (m.host_id.clone(), m.name.clone()))
            .collect();
        for host in &machine.hosts {
            if !hosts.iter().any(|(id, _)| id == &host.host_id) {
                hosts.push((host.host_id.clone(), host.host_name.clone()));
            }
        }
        Some(Self {
            hub: hub.clone(),
            hub_name: machine.name.clone(),
            sender,
            owned: machine.role == Some(Role::Owner),
            projects,
            hosts,
            nav,
            open_session,
        })
    }

    fn project_name(&self, id: &ProjectId) -> String {
        self.projects
            .iter()
            .find(|(p, _)| p == id)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| {
                let id = id.to_string();
                id.rsplit('/').next().unwrap_or(&id).to_owned()
            })
    }

    fn host_name(&self, id: &HostId) -> String {
        self.hosts
            .iter()
            .find(|(h, _)| h == id)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| id.to_string())
    }
}

/// What a hub said.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load<T> {
    Asking,
    Loaded(T),
    Failed(String),
}

/// The tags of the pages here on Hub's navigation, so Hub tells them from its own.
pub const TAGS: [&str; 2] = ["jobs", "job"];

/// A page's frame, tagged `tag`: a header bar over a clamped, scrolling column.
fn frame(
    nav: &adw::NavigationView,
    tag: &str,
    title: &str,
    column: &gtk::Box,
    reload: &gtk::Button,
) {
    let header = adw::HeaderBar::new();
    header.pack_end(reload);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(
                &adw::Clamp::builder()
                    .maximum_size(920)
                    .child(column)
                    .build(),
            )
            .build(),
    ));
    nav.push(
        &adw::NavigationPage::builder()
            .title(title)
            .tag(tag)
            .child(&view)
            .build(),
    );
}

fn column() -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 18);
    column.set_margin_top(18);
    column.set_margin_bottom(24);
    column.set_margin_start(12);
    column.set_margin_end(12);
    column
}

fn clear(column: &gtk::Box) {
    while let Some(child) = column.first_child() {
        column.remove(&child);
    }
}

fn heading(title: &str, status: &str) -> gtk::Box {
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    heading.append(&crate::name_label::NameLabel::new(title, &["title-2"]));
    if !status.is_empty() {
        let status = gtk::Label::builder()
            .label(status)
            .xalign(0.0)
            .wrap(true)
            .build();
        status.add_css_class("dim-label");
        heading.append(&status);
    }
    heading
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    label.add_css_class("dim-label");
    label
}

/// Asks the hub again every [`POLL`] while `widget` is shown, until it is gone.
fn poll(widget: &gtk::Box, reload: impl Fn() + 'static) {
    let weak = widget.downgrade();
    glib::timeout_add_local(POLL, move || {
        let Some(widget) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if widget.is_mapped() {
            reload();
        }
        glib::ControlFlow::Continue
    });
}

/// A hub's Scheduled jobs: how to turn it on while it is off, else its Jobs list and the
/// machines that run them. Cheap to clone.
// screen: jobs
#[derive(Clone)]
pub struct JobsPage {
    root: gtk::Box,
    context: Rc<Context>,
    integration: Rc<RefCell<Load<ScheduledJobs>>>,
    jobs: Rc<RefCell<Load<Vec<ScheduleSummary>>>>,
    /// The machines ticked while it is off, to turn it on with.
    ticked: Rc<RefCell<HashSet<HostId>>>,
    /// Why the last change to the integration failed.
    error: Rc<RefCell<Option<String>>>,
}

impl JobsPage {
    /// Opens the Scheduled jobs of `context`'s hub on its navigation.
    pub fn open(context: Context) -> Self {
        let page = Self {
            root: column(),
            context: Rc::new(context),
            integration: Rc::new(RefCell::new(Load::Asking)),
            jobs: Rc::new(RefCell::new(Load::Asking)),
            ticked: Rc::default(),
            error: Rc::default(),
        };
        let reload = design::icon_button("view-refresh-symbolic", "Reload");
        {
            let page = page.clone();
            reload.connect_clicked(move |_| page.reload());
        }
        frame(
            &page.context.nav,
            "jobs",
            "Scheduled jobs",
            &page.root,
            &reload,
        );
        page.redraw();
        page.reload();
        let polled = page.clone();
        poll(&page.root, move || polled.reload());
        page
    }

    /// Asks the hub how the integration stands, then, while it is on, for its jobs.
    pub fn reload(&self) {
        let page = self.clone();
        let ask = (self.context.sender)(self.context.hub.clone(), CommandBody::GetScheduledJobs);
        glib::spawn_future_local(async move {
            let integration = match ask.await {
                Ok(CommandResult::ScheduledJobs { integration }) => Load::Loaded(integration),
                Ok(_) => Load::Failed("the hub did not say how Scheduled jobs stands".to_owned()),
                Err(err) => Load::Failed(err),
            };
            page.took(integration);
        });
    }

    /// Takes how the integration stands: redraws when it changed, and asks for the jobs while
    /// it is on.
    fn took(&self, integration: Load<ScheduledJobs>) {
        let on = matches!(&integration, Load::Loaded(i) if i.enabled);
        // A failure to ask again keeps what was read.
        let keep = matches!(integration, Load::Failed(_))
            && matches!(*self.integration.borrow(), Load::Loaded(_));
        if !keep && *self.integration.borrow() != integration {
            *self.integration.borrow_mut() = integration;
            self.redraw();
        }
        if on {
            self.reload_jobs();
        }
    }

    /// Asks the hub for its jobs.
    fn reload_jobs(&self) {
        let page = self.clone();
        let ask = (self.context.sender)(self.context.hub.clone(), CommandBody::ListSchedules);
        glib::spawn_future_local(async move {
            let jobs = match ask.await {
                Ok(CommandResult::Schedules { schedules }) => Load::Loaded(schedules),
                Ok(_) => Load::Failed("the hub did not list its jobs".to_owned()),
                Err(err) => Load::Failed(err),
            };
            if *page.jobs.borrow() != jobs {
                *page.jobs.borrow_mut() = jobs;
                page.redraw();
            }
        });
    }

    /// Turns the integration on or off with `hosts` ticked; a refusal shows on the page.
    fn set(&self, enabled: bool, hosts: Vec<HostId>) {
        let page = self.clone();
        let ask = (self.context.sender)(
            self.context.hub.clone(),
            CommandBody::SetScheduledJobs { enabled, hosts },
        );
        glib::spawn_future_local(async move {
            match ask.await {
                Ok(CommandResult::ScheduledJobs { integration }) => {
                    *page.error.borrow_mut() = None;
                    page.took(Load::Loaded(integration));
                    page.redraw();
                }
                Ok(_) => {
                    *page.error.borrow_mut() =
                        Some("the hub did not say how Scheduled jobs stands".to_owned());
                    page.redraw();
                }
                Err(err) => {
                    *page.error.borrow_mut() = Some(err);
                    page.redraw();
                    page.reload();
                }
            }
        });
    }

    fn redraw(&self) {
        clear(&self.root);
        let integration = self.integration.borrow().clone();
        match integration {
            Load::Asking => {
                self.root.append(&heading(
                    "Scheduled jobs",
                    &format!("on {}", self.context.hub_name),
                ));
                self.root
                    .append(&gtk::Spinner::builder().spinning(true).build());
            }
            Load::Failed(why) => {
                self.root.append(&heading(
                    "Scheduled jobs",
                    &format!("on {}", self.context.hub_name),
                ));
                self.root.append(&design::callout(
                    Tone::Danger,
                    &format!("Couldn’t read Scheduled jobs on {}", self.context.hub_name),
                    &why,
                    &[],
                ));
            }
            Load::Loaded(integration) if !integration.enabled => self.setup(&integration),
            Load::Loaded(integration) => {
                self.list();
                self.root.append(&self.machines(&integration));
                if self.context.owned {
                    self.turn_off(&integration);
                }
            }
        }
    }

    /// Scheduled jobs while it is off: for owners, the machines to tick, every one unticked at
    /// first, and Turn on; for members, that it is off.
    // screen: scheduled-jobs-setup
    fn setup(&self, integration: &ScheduledJobs) {
        self.root.append(&heading(
            "Scheduled jobs",
            &format!("Off on {}", self.context.hub_name),
        ));
        if !self.context.owned {
            self.root.append(&design::callout(
                Tone::Neutral,
                &format!("Scheduled jobs is off on {}", self.context.hub_name),
                "The hub's owners turn it on.",
                &[],
            ));
            return;
        }
        self.root.append(&caption(&format!(
            "Run prompts on a schedule on your machines. {} keeps the jobs and their clock, and \
             sends each run to one of the machines you tick here. A machine you don't tick \
             never runs one.",
            self.context.hub_name
        )));
        let group = design::group(
            "Machines",
            Some("Machines of the hub's owners. One linked later starts unticked."),
        );
        if integration.machines.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title(format!(
                        "No machine of yours is connected to {}",
                        self.context.hub_name
                    ))
                    .build(),
            );
        }
        for machine in &integration.machines {
            let ticked = self.ticked.borrow().contains(&machine.host_id);
            let page = self.clone();
            let host = machine.host_id.clone();
            group.add(&tick_row(machine, ticked, true, move |on| {
                let mut ticked = page.ticked.borrow_mut();
                if on {
                    ticked.insert(host.clone());
                } else {
                    ticked.remove(&host);
                }
            }));
        }
        self.root.append(&group);
        if let Some(error) = self.error.borrow().as_ref() {
            self.root.append(&design::callout(
                Tone::Danger,
                "The hub refused",
                error,
                &[],
            ));
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.set_halign(gtk::Align::End);
        let on = design::button("Turn on", Kind::Primary);
        let page = self.clone();
        let machines: Vec<HostId> = integration
            .machines
            .iter()
            .map(|m| m.host_id.clone())
            .collect();
        on.connect_clicked(move |_| {
            let ticked = page.ticked.borrow().clone();
            let hosts = machines
                .iter()
                .filter(|host| ticked.contains(*host))
                .cloned()
                .collect();
            page.set(true, hosts);
        });
        row.append(&on);
        self.root.append(&row);
    }

    /// The machines that run the jobs, each with its checkbox; owners tick and untick them,
    /// each change going to the hub at once.
    // screen: jobs-machines
    fn machines(&self, integration: &ScheduledJobs) -> adw::PreferencesGroup {
        let group = design::group(
            "Machines",
            Some(if self.context.owned {
                "Ticked machines run the jobs. One linked later starts unticked."
            } else {
                "The machines the hub's owners ticked run the jobs."
            }),
        );
        if integration.machines.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("No machine of the hub's owners is connected")
                    .build(),
            );
        }
        let ticked: Vec<HostId> = integration
            .machines
            .iter()
            .filter(|m| m.allowed)
            .map(|m| m.host_id.clone())
            .collect();
        for machine in &integration.machines {
            let page = self.clone();
            let host = machine.host_id.clone();
            let ticked = ticked.clone();
            group.add(&tick_row(
                machine,
                machine.allowed,
                self.context.owned,
                move |on| {
                    let mut hosts: Vec<HostId> =
                        ticked.iter().filter(|h| **h != host).cloned().collect();
                    if on {
                        hosts.push(host.clone());
                    }
                    page.set(true, hosts);
                },
            ));
        }
        group
    }

    /// Turn off, for owners: the jobs and their runs stay.
    fn turn_off(&self, integration: &ScheduledJobs) {
        if let Some(error) = self.error.borrow().as_ref() {
            self.root.append(&design::callout(
                Tone::Danger,
                "The hub refused",
                error,
                &[],
            ));
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let said = caption("Turning it off stops every job firing. The jobs and their runs are kept.");
        said.set_hexpand(true);
        row.append(&said);
        let off = design::button("Turn off", Kind::Danger);
        off.set_valign(gtk::Align::Center);
        let page = self.clone();
        let ticked: Vec<HostId> = integration
            .machines
            .iter()
            .filter(|m| m.allowed)
            .map(|m| m.host_id.clone())
            .collect();
        off.connect_clicked(move |_| page.set(false, ticked.clone()));
        row.append(&off);
        self.root.append(&row);
    }

    /// The Jobs list, with New job for owners.
    fn list(&self) {
        let now = Timestamp::now();
        let jobs = self.jobs.borrow().clone();
        let status = match &jobs {
            Load::Loaded(jobs) => {
                let paused = jobs.iter().filter(|j| j.schedule.paused).count();
                let mut said = vec![match jobs.len() {
                    1 => "1 job".to_owned(),
                    n => format!("{n} jobs"),
                }];
                if paused > 0 {
                    said.push(format!("{paused} paused"));
                }
                said.push(format!("on {}", self.context.hub_name));
                said.join(" · ")
            }
            _ => format!("on {}", self.context.hub_name),
        };
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let heading = heading("Scheduled jobs", &status);
        heading.set_hexpand(true);
        top.append(&heading);
        if self.context.owned {
            let new = design::button("New job…", Kind::Primary);
            let page = self.clone();
            new.connect_clicked(move |button| {
                let (page, context) = (page.clone(), Rc::clone(&page.context));
                let project = context.projects.first().map(|(id, _)| id.clone());
                editor(
                    button,
                    &context,
                    None,
                    Form::new(project),
                    Rc::new(move || page.reload()),
                );
            });
            top.append(&new);
        }
        self.root.append(&top);
        let group = design::group("Jobs", None);
        match &jobs {
            Load::Asking => group.add(&gtk::Spinner::builder().spinning(true).build()),
            Load::Failed(why) => {
                self.root.append(&design::callout(
                    Tone::Danger,
                    &format!("Couldn’t load the jobs on {}", self.context.hub_name),
                    why,
                    &[],
                ));
                return;
            }
            Load::Loaded(jobs) if jobs.is_empty() => {
                group.set_description(Some(if self.context.owned {
                    "No jobs yet. A job runs a prompt on a project on a schedule, on one of the \
                     machines ticked below. Add one with New job."
                } else {
                    "No jobs yet. The hub's owners schedule them."
                }));
            }
            Load::Loaded(jobs) => {
                for job in jobs {
                    group.add(&self.job_row(job, now));
                }
            }
        }
        self.root.append(&group);
        if !self.context.owned {
            self.root.append(&caption(
                "Only the hub's owners create and change jobs; you can see them and their runs.",
            ));
        }
    }

    /// A job: its name, its schedule in words and next run, and how its last run went.
    fn job_row(&self, job: &ScheduleSummary, now: Timestamp) -> adw::ActionRow {
        let spec = &job.schedule.spec;
        let mut suffixes: Vec<gtk::Widget> = Vec::new();
        if job.schedule.paused {
            suffixes.push(design::badge("Paused", None, Tone::Neutral).upcast());
        }
        match &job.last_run {
            Some(run) => {
                let (said, tone) = outcome(run.state);
                let said = said.split(':').next().unwrap_or(said);
                suffixes.push(design::status(said, tone).upcast());
            }
            None => suffixes.push(caption("No runs yet").upcast()),
        }
        let subtitle = format!(
            "{} · {} · {}",
            when_words(&spec.when, &spec.timezone),
            self.context.project_name(&spec.project_id),
            next_words(job, now)
        );
        let row = design::data_row(
            &spec.name,
            &subtitle,
            &design::mark(Some("alarm-symbolic"), ""),
            &suffixes,
            true,
        );
        let (page, id) = (self.clone(), job.schedule.schedule_id.clone());
        row.connect_activated(move |_| {
            JobPage::open(Rc::clone(&page.context), id.clone(), {
                let page = page.clone();
                Rc::new(move || page.reload())
            });
        });
        row
    }
}

/// A machine with its checkbox, whether it runs the hub's jobs; `toggled` takes each change.
fn tick_row(
    machine: &JobsMachine,
    ticked: bool,
    sensitive: bool,
    toggled: impl Fn(bool) + 'static,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&machine.host_name))
        .subtitle(if machine.online { "Online" } else { "Offline" })
        .build();
    let check = gtk::CheckButton::builder()
        .active(ticked)
        .sensitive(sensitive)
        .valign(gtk::Align::Center)
        .build();
    check.connect_toggled(move |check| toggled(check.is_active()));
    row.add_prefix(&check);
    row.set_activatable_widget(Some(&check));
    row
}

/// A job's page: its schedule, next run and run history, and for owners its actions.
// screen: job-page
#[derive(Clone)]
pub struct JobPage {
    root: gtk::Box,
    context: Rc<Context>,
    id: ScheduleId,
    job: Rc<RefCell<Load<JobAndRuns>>>,
    error: Rc<RefCell<Option<String>>>,
    /// Asks the Jobs list again after a change.
    changed: Rc<dyn Fn()>,
}

impl JobPage {
    pub fn open(context: Rc<Context>, id: ScheduleId, changed: Rc<dyn Fn()>) -> Self {
        let page = Self {
            root: column(),
            context,
            id,
            job: Rc::new(RefCell::new(Load::Asking)),
            error: Rc::default(),
            changed,
        };
        let reload = design::icon_button("view-refresh-symbolic", "Reload");
        {
            let page = page.clone();
            reload.connect_clicked(move |_| page.reload());
        }
        frame(&page.context.nav, "job", "Job", &page.root, &reload);
        page.redraw();
        page.reload();
        let polled = page.clone();
        poll(&page.root, move || polled.reload());
        page
    }

    /// Asks the hub for the job and its runs.
    pub fn reload(&self) {
        let page = self.clone();
        let ask = (self.context.sender)(
            self.context.hub.clone(),
            CommandBody::GetSchedule {
                schedule_id: self.id.clone(),
            },
        );
        glib::spawn_future_local(async move {
            let job = match ask.await {
                Ok(CommandResult::Schedule { schedule, runs }) => Load::Loaded((*schedule, runs)),
                Ok(_) => Load::Failed("the hub did not send the job".to_owned()),
                Err(err) => Load::Failed(err),
            };
            if *page.job.borrow() != job {
                *page.job.borrow_mut() = job;
                page.redraw();
            }
        });
    }

    /// Sends `command`, then asks for the job and the list again; a refusal shows on the page.
    fn change(&self, command: CommandBody, then: Option<Rc<dyn Fn()>>) {
        let page = self.clone();
        let ask = (self.context.sender)(self.context.hub.clone(), command);
        glib::spawn_future_local(async move {
            let result = ask.await;
            let failed = result.is_err();
            *page.error.borrow_mut() = result.err();
            (page.changed)();
            match then {
                Some(then) if !failed => then(),
                _ => {
                    page.redraw();
                    page.reload();
                }
            }
        });
    }

    fn redraw(&self) {
        clear(&self.root);
        let job = self.job.borrow().clone();
        let (job, runs) = match job {
            Load::Asking => {
                self.root
                    .append(&gtk::Spinner::builder().spinning(true).build());
                return;
            }
            Load::Failed(why) => {
                self.root.append(&design::callout(
                    Tone::Danger,
                    &format!("Couldn’t load the job on {}", self.context.hub_name),
                    &why,
                    &[],
                ));
                return;
            }
            Load::Loaded(job) => job,
        };
        let now = Timestamp::now();
        let spec = &job.schedule.spec;
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let heading = heading(&spec.name, &when_words(&spec.when, &spec.timezone));
        heading.set_hexpand(true);
        top.append(&heading);
        if job.schedule.paused {
            top.append(&design::badge("Paused", None, Tone::Neutral));
        }
        self.root.append(&top);
        if self.context.owned {
            self.root.append(&self.actions(&job));
        }
        if let Some(error) = self.error.borrow().as_ref() {
            self.root.append(&design::callout(
                Tone::Danger,
                "The hub refused",
                error,
                &[],
            ));
        }
        let history = design::group("Runs", None);
        if runs.is_empty() {
            history.set_description(Some("No runs yet."));
        }
        for run in &runs {
            history.add(&self.run_row(run, &spec.timezone));
        }
        self.root.append(&history);
        let schedule = design::group("Schedule", None);
        let row = |title: &str, value: &str| {
            adw::ActionRow::builder()
                .title(title)
                .subtitle(glib::markup_escape_text(value))
                .subtitle_selectable(true)
                .build()
        };
        schedule.add(&row("Runs", &when_words(&spec.when, &spec.timezone)));
        schedule.add(&row(
            "Next run",
            next_words(&job, now).trim_start_matches("Next "),
        ));
        schedule.add(&row(
            "Project",
            &self.context.project_name(&spec.project_id),
        ));
        let provider = match (&spec.provider, &spec.model) {
            (None, None) => "The project's".to_owned(),
            (Some(p), None) => crate::draft::provider_name(p),
            (None, Some(model)) => format!("The project's, with {model}"),
            (Some(p), Some(model)) => format!("{} · {model}", crate::draft::provider_name(p)),
        };
        schedule.add(&row("Provider", &provider));
        let needs: Vec<String> = NEEDS
            .iter()
            .filter(|(need, _)| spec.needs.contains(need))
            .map(|(_, name)| (*name).to_owned())
            .collect();
        schedule.add(&row(
            "Needs",
            &if needs.is_empty() {
                "Any of your machines with the project".to_owned()
            } else {
                crate::directory::list(&needs)
            },
        ));
        schedule.add(&row(
            "Waits for a machine",
            &format!(
                "Up to {}, then it is missed",
                crate::hub_page::span(i64::try_from(spec.deadline_secs).unwrap_or(i64::MAX))
            ),
        ));
        self.root.append(&schedule);
        let prompt = design::group("Prompt", None);
        let text = gtk::Label::builder()
            .label(&spec.prompt)
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .build();
        let framed = gtk::Box::new(gtk::Orientation::Vertical, 0);
        framed.add_css_class("card");
        text.set_margin_start(12);
        text.set_margin_end(12);
        text.set_margin_top(10);
        text.set_margin_bottom(10);
        framed.append(&text);
        prompt.add(&framed);
        self.root.append(&prompt);
    }

    /// Run now, Pause or Resume, Edit and Delete.
    fn actions(&self, job: &ScheduleSummary) -> gtk::Box {
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let run = design::button("Run now", Kind::Primary);
        {
            let (page, id) = (self.clone(), self.id.clone());
            run.connect_clicked(move |_| {
                page.change(
                    CommandBody::RunSchedule {
                        schedule_id: id.clone(),
                    },
                    None,
                );
            });
        }
        actions.append(&run);
        let paused = job.schedule.paused;
        let pause = design::button(if paused { "Resume" } else { "Pause" }, Kind::Secondary);
        {
            let (page, id) = (self.clone(), self.id.clone());
            pause.connect_clicked(move |_| {
                page.change(
                    CommandBody::PauseSchedule {
                        schedule_id: id.clone(),
                        paused: !paused,
                    },
                    None,
                );
            });
        }
        actions.append(&pause);
        let edit = design::button("Edit…", Kind::Secondary);
        {
            let (page, spec) = (self.clone(), job.schedule.spec.clone());
            edit.connect_clicked(move |button| {
                let (page, context, id) = (page.clone(), Rc::clone(&page.context), page.id.clone());
                editor(
                    button,
                    &context,
                    Some(id),
                    Form::of(&spec),
                    Rc::new(move || {
                        (page.changed)();
                        page.reload();
                    }),
                );
            });
        }
        actions.append(&edit);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        actions.append(&spacer);
        let delete = design::button("Delete…", Kind::Danger);
        {
            let (page, name) = (self.clone(), job.schedule.spec.name.clone());
            delete.connect_clicked(move |button| {
                let action = DestructiveAction {
                    verb: "Delete".to_owned(),
                    object: "job".to_owned(),
                    identity: name.clone(),
                    detail: String::new(),
                    scope: Scope::Hub(page.context.hub_name.clone()),
                    preposition: "from".to_owned(),
                    consequences: vec![
                        "It no longer runs.".to_owned(),
                        "Its run history is deleted with it.".to_owned(),
                        "A run going now carries on as any other session.".to_owned(),
                    ],
                    recovery: None,
                    irreversible: Some(
                        "The run history cannot be brought back; add the job again to run it."
                            .to_owned(),
                    ),
                };
                let (page, nav) = (page.clone(), page.context.nav.clone());
                design::confirm_destructive(button, &action, move || {
                    let nav = nav.clone();
                    page.change(
                        CommandBody::DeleteSchedule {
                            schedule_id: page.id.clone(),
                        },
                        Some(Rc::new(move || {
                            nav.pop();
                        })),
                    );
                });
            });
        }
        actions.append(&delete);
        actions
    }

    /// A run: when it fired, the machine, its outcome, and its session to open.
    fn run_row(&self, run: &ScheduleRun, timezone: &str) -> adw::ActionRow {
        let (said, tone) = outcome(run.state);
        let mut status = vec![said.to_owned()];
        if let Some(host) = &run.host_id {
            status.push(format!("on {}", self.context.host_name(host)));
        }
        if let Some(ended) = run.ended_at {
            let took = (ended.as_second() - run.fired_at.as_second()).max(0);
            if matches!(run.state, RunState::Done | RunState::Failed) {
                status.push(format!("took {}", crate::hub_page::span(took)));
            }
        }
        if let Some(message) = &run.message {
            status.push(message.clone());
        }
        let opens = run.host_id.is_some() && run.session_id.is_some();
        let row = design::status_row(
            &local(run.fired_at, timezone),
            &status.join(" · "),
            Some(tone),
            None,
            &[],
            opens,
        );
        if let (Some(host), Some(session)) = (run.host_id.clone(), run.session_id.clone()) {
            row.set_tooltip_text(Some("Open the run's session"));
            let open = Rc::clone(&self.context.open_session);
            row.connect_activated(move |_| open(&host, &session));
        }
        row
    }
}

/// The sheet that creates a job, or edits `editing` with `form` as it is; `saved` runs once
/// the hub took it.
// screen: job-editor
pub fn editor(
    anchor: &impl IsA<gtk::Widget>,
    context: &Rc<Context>,
    editing: Option<ScheduleId>,
    form: Form,
    saved: Rc<dyn Fn()>,
) {
    let name = adw::EntryRow::builder()
        .title("Name")
        .text(&form.name)
        .build();
    let prompt = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .accepts_tab(false)
        .build();
    prompt.buffer().set_text(&form.prompt);
    let prompt_frame = gtk::Frame::builder()
        .child(
            &gtk::ScrolledWindow::builder()
                .min_content_height(120)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&prompt)
                .build(),
        )
        .build();
    prompt_frame.add_css_class("view");
    let what = adw::PreferencesGroup::builder().title("Job").build();
    what.add(&name);
    let prompt_group = adw::PreferencesGroup::builder()
        .title("Prompt")
        .description("Each run is a new session that starts with this.")
        .build();
    prompt_group.add(&prompt_frame);
    let names: Vec<&str> = context.projects.iter().map(|(_, n)| n.as_str()).collect();
    let project = adw::ComboRow::builder()
        .title("Project")
        .model(&gtk::StringList::new(&names))
        .build();
    if let Some(index) = form
        .project
        .as_ref()
        .and_then(|id| context.projects.iter().position(|(p, _)| p == id))
    {
        project.set_selected(u32::try_from(index).unwrap_or(0));
    }
    what.add(&project);
    let schedule = adw::PreferencesGroup::builder().title("Schedule").build();
    let repeats = adw::ComboRow::builder()
        .title("Runs")
        .model(&gtk::StringList::new(&["On a schedule", "Once"]))
        .selected(if form.repeats { 0 } else { 1 })
        .build();
    let cron = adw::EntryRow::builder()
        .title("Cron: minute hour day month weekday")
        .text(&form.cron)
        .build();
    cron.add_css_class("mono");
    let words = caption(&cron_words(&form.cron));
    words.set_margin_top(6);
    {
        let words = words.clone();
        cron.connect_changed(move |cron| words.set_label(&cron_words(&cron.text())));
    }
    let at = adw::EntryRow::builder()
        .title("At, such as 2026-12-24 09:00")
        .text(&form.at)
        .build();
    let timezone = adw::EntryRow::builder()
        .title("Timezone")
        .text(&form.timezone)
        .build();
    schedule.add(&repeats);
    schedule.add(&cron);
    schedule.add(&at);
    schedule.add(&timezone);
    schedule.add(&words);
    let shown = {
        let (cron, at, words) = (cron.clone(), at.clone(), words.clone());
        move |repeating: bool| {
            cron.set_visible(repeating);
            words.set_visible(repeating);
            at.set_visible(!repeating);
        }
    };
    shown(form.repeats);
    repeats.connect_selected_notify(move |row| shown(row.selected() == 0));
    let runs = adw::PreferencesGroup::builder()
        .title("Runs on")
        .description(
            "Any machine ticked in Scheduled jobs that has the project, the provider and \
             what it needs.",
        )
        .build();
    let mut provider_names = vec!["The project's".to_owned()];
    provider_names.extend(PROVIDERS.iter().map(crate::draft::provider_name));
    let provider_refs: Vec<&str> = provider_names.iter().map(String::as_str).collect();
    let provider = adw::ComboRow::builder()
        .title("Provider")
        .model(&gtk::StringList::new(&provider_refs))
        .build();
    if let Some(index) = form
        .provider
        .as_ref()
        .and_then(|p| PROVIDERS.iter().position(|q| q == p))
    {
        provider.set_selected(u32::try_from(index + 1).unwrap_or(0));
    }
    let model = adw::EntryRow::builder()
        .title("Model (optional)")
        .text(&form.model)
        .build();
    runs.add(&provider);
    runs.add(&model);
    let mut need_rows = Vec::new();
    for (need, label) in NEEDS {
        let row = adw::SwitchRow::builder()
            .title(format!("Needs {label}"))
            .active(form.needs.contains(&need))
            .build();
        runs.add(&row);
        need_rows.push((need, row));
    }
    let message = caption("");
    message.add_css_class("error");
    message.set_visible(false);
    let content = adw::PreferencesPage::new();
    content.add(&what);
    content.add(&prompt_group);
    content.add(&schedule);
    content.add(&runs);
    let foot = adw::PreferencesGroup::new();
    foot.add(&message);
    content.add(&foot);
    let save = gtk::Button::with_label(if editing.is_some() { "Save" } else { "Create" });
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder()
        .title_widget(
            &adw::WindowTitle::builder()
                .title(if editing.is_some() {
                    "Edit job"
                } else {
                    "New job"
                })
                .subtitle(format!("On {}", context.hub_name))
                .build(),
        )
        .build();
    header.pack_end(&save);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&content));
    let dialog = adw::Dialog::builder()
        .child(&view)
        .content_width(560)
        .content_height(720)
        .build();
    let (context, closing) = (Rc::clone(context), dialog.clone());
    save.connect_clicked(move |save| {
        let buffer = prompt.buffer();
        let typed = Form {
            name: name.text().to_string(),
            prompt: buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string(),
            project: context
                .projects
                .get(project.selected() as usize)
                .map(|(id, _)| id.clone()),
            repeats: repeats.selected() == 0,
            cron: cron.text().to_string(),
            at: at.text().to_string(),
            timezone: timezone.text().to_string(),
            provider: (provider.selected() as usize)
                .checked_sub(1)
                .and_then(|i| PROVIDERS.get(i).cloned()),
            model: model.text().to_string(),
            needs: need_rows
                .iter()
                .filter(|(_, row)| row.is_active())
                .map(|(need, _)| *need)
                .collect(),
            deadline_secs: form.deadline_secs,
        };
        let spec = match typed.spec() {
            Ok(spec) => spec,
            Err(why) => {
                crate::mcp::show(&message, &why, true);
                return;
            }
        };
        let command = match &editing {
            Some(id) => CommandBody::EditSchedule {
                schedule_id: id.clone(),
                spec,
            },
            None => CommandBody::AddSchedule { spec },
        };
        save.set_sensitive(false);
        let ask = (context.sender)(context.hub.clone(), command);
        let (message, closing, saved, save) = (
            message.clone(),
            closing.clone(),
            Rc::clone(&saved),
            save.clone(),
        );
        glib::spawn_future_local(async move {
            match ask.await {
                Ok(_) => {
                    closing.close();
                    saved();
                }
                Err(why) => {
                    save.set_sensitive(true);
                    crate::mcp::show(&message, &why, true);
                }
            }
        });
    });
    dialog.present(Some(anchor));
}

/// Made-up jobs on `home-hub` for the tests and screenshots: a nightly job with a run going
/// and a history of each outcome, a paused weekly one, and a one-shot that ran.
#[cfg(test)]
pub mod fixtures {
    use herder_protocol::{CommandBody, CommandResult, ScheduleRun, ScheduleSummary};
    use serde_json::json;

    pub const PROJECT: &str = "github.com/herder-sh/herder";

    fn run(
        id: &str,
        job: &str,
        fired: &str,
        state: &str,
        host: &str,
        extra: serde_json::Value,
    ) -> ScheduleRun {
        let mut run = json!({
            "run_id": id, "schedule_id": job, "fired_at": fired, "state": state,
        });
        if !host.is_empty() {
            run["host_id"] = json!(host);
            run["session_id"] = json!(format!("s-{id}"));
        }
        if let (Some(run), Some(extra)) = (run.as_object_mut(), extra.as_object()) {
            run.extend(extra.clone());
        }
        serde_json::from_value(run).expect("a run")
    }

    /// The nightly job's runs, newest first.
    pub fn runs() -> Vec<ScheduleRun> {
        vec![
            run(
                "r5",
                "j-nightly",
                "2026-12-17T01:00:00Z",
                "running",
                "devbox",
                json!({}),
            ),
            run(
                "r4",
                "j-nightly",
                "2026-12-16T01:00:00Z",
                "done",
                "work-mbp",
                json!({ "ended_at": "2026-12-16T01:42:00Z" }),
            ),
            run(
                "r3",
                "j-nightly",
                "2026-12-15T01:00:00Z",
                "failed",
                "devbox",
                json!({ "ended_at": "2026-12-15T01:05:00Z", "message": "cargo test failed in herder-daemon" }),
            ),
            run(
                "r2",
                "j-nightly",
                "2026-12-14T01:00:00Z",
                "missed",
                "",
                json!({ "ended_at": "2026-12-14T13:00:00Z" }),
            ),
            run(
                "r1",
                "j-nightly",
                "2026-12-13T01:00:00Z",
                "skipped",
                "",
                json!({ "ended_at": "2026-12-13T01:00:00Z" }),
            ),
        ]
    }

    pub fn jobs() -> Vec<ScheduleSummary> {
        let job = |id: &str,
                   name: &str,
                   when: serde_json::Value,
                   extra: serde_json::Value|
         -> ScheduleSummary {
            let mut job = json!({
                "schedule_id": id, "name": name, "when": when, "timezone": "Europe/Vilnius",
                "project_id": PROJECT, "created_by": "u-owner", "created_at": "2026-12-01T09:00:00Z",
                "prompt": "Find improvements and fixes in herder and open a PR for each one. \
                           Fixes to the Apple apps go to a Mac as children.",
            });
            if let (Some(job), Some(extra)) = (job.as_object_mut(), extra.as_object()) {
                job.extend(extra.clone());
            }
            serde_json::from_value(job).expect("a job")
        };
        let mut nightly = job(
            "j-nightly",
            "Nightly fixes",
            json!({ "cron": "0 3 * * *" }),
            json!({ "provider": "claude", "needs": ["macos"], "next_fire": "2026-12-18T01:00:00Z" }),
        );
        nightly.last_run = runs().into_iter().next();
        let mut weekly = job(
            "j-deps",
            "Update dependencies",
            json!({ "cron": "0 9 * * 1" }),
            json!({ "paused": true }),
        );
        weekly.last_run = Some(run(
            "w1",
            "j-deps",
            "2026-12-14T07:00:00Z",
            "done",
            "devbox",
            json!({ "ended_at": "2026-12-14T07:20:00Z" }),
        ));
        let mut once = job(
            "j-release",
            "Cut the 0.30 release",
            json!({ "at": "2026-12-16T08:00:00Z" }),
            json!({}),
        );
        once.last_run = Some(run(
            "o1",
            "j-release",
            "2026-12-16T08:00:00Z",
            "done",
            "devbox",
            json!({ "ended_at": "2026-12-16T08:31:00Z" }),
        ));
        vec![weekly, nightly, once]
    }

    /// Scheduled jobs on or off, with `ticked` among devbox and work-mbp.
    pub fn integration(enabled: bool, ticked: &[HostId]) -> herder_protocol::ScheduledJobs {
        let machine = |id: &str, online| herder_protocol::JobsMachine {
            host_id: HostId::new(id),
            host_name: id.to_owned(),
            online,
            allowed: ticked.contains(&HostId::new(id)),
        };
        herder_protocol::ScheduledJobs {
            enabled,
            machines: vec![machine("devbox", true), machine("work-mbp", false)],
        }
    }

    /// What the hub answers about its jobs; `None` for anything else.
    pub fn answer(command: &CommandBody) -> Option<CommandResult> {
        let find = |id: &herder_protocol::ScheduleId| {
            jobs()
                .into_iter()
                .find(|job| &job.schedule.schedule_id == id)
        };
        Some(match command {
            CommandBody::ListSchedules => CommandResult::Schedules { schedules: jobs() },
            CommandBody::GetSchedule { schedule_id } => {
                let job = find(schedule_id)?;
                let runs = if schedule_id.as_str() == "j-nightly" {
                    runs()
                } else {
                    job.last_run.clone().into_iter().collect()
                };
                CommandResult::Schedule {
                    schedule: Box::new(job),
                    runs,
                }
            }
            CommandBody::RunSchedule { .. } => CommandResult::ScheduleRun {
                run: runs().remove(0),
            },
            CommandBody::AddSchedule { .. }
            | CommandBody::EditSchedule { .. }
            | CommandBody::PauseSchedule { .. } => {
                let job = jobs().remove(1);
                CommandResult::Schedule {
                    schedule: Box::new(job),
                    runs: Vec::new(),
                }
            }
            CommandBody::DeleteSchedule { .. } => CommandResult::Applied,
            CommandBody::GetScheduledJobs => CommandResult::ScheduledJobs {
                integration: integration(true, &[HostId::new("devbox")]),
            },
            CommandBody::SetScheduledJobs { enabled, hosts } => CommandResult::ScheduledJobs {
                integration: integration(*enabled, hosts),
            },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_reads_in_words() {
        assert_eq!(cron_words("0 3 * * *"), "Every day at 03:00");
        assert_eq!(cron_words("30 9 * * 1-5"), "Weekdays at 09:30");
        assert_eq!(cron_words("0 9 * * 1"), "Every Monday at 09:00");
        assert_eq!(cron_words("0 9 * * 1,4"), "Mondays and Thursdays at 09:00");
        assert_eq!(cron_words("*/15 * * * *"), "Every 15 minutes");
        assert_eq!(cron_words("5 * * * *"), "Every hour at :05");
        assert_eq!(cron_words("0 6 1 * *"), "Monthly on day 1 at 06:00");
        assert_eq!(cron_words("0 6 1 1 *"), "Cron 0 6 1 1 *");
        assert_eq!(cron_words("nonsense"), "Cron nonsense");
    }

    #[test]
    fn a_one_shot_time_reads_in_its_timezone() {
        let at: Timestamp = "2026-12-24T07:00:00Z".parse().expect("a time");
        assert_eq!(
            when_words(&ScheduleTime::At(at), "Europe/Vilnius"),
            "Once, 24 Dec 2026, 09:00 · Europe/Vilnius"
        );
    }

    #[test]
    fn each_outcome_has_its_words() {
        assert_eq!(outcome(RunState::Done), ("Done", Tone::Success));
        assert_eq!(outcome(RunState::Failed).1, Tone::Danger);
        assert!(outcome(RunState::Missed).0.starts_with("Missed"));
        assert!(outcome(RunState::Skipped).0.starts_with("Skipped"));
    }

    fn form() -> Form {
        Form {
            name: "Nightly fixes".to_owned(),
            prompt: "Find improvements and open a PR for each.".to_owned(),
            project: Some(ProjectId::new("github.com/herder-sh/herder")),
            repeats: true,
            cron: "0  3 * * *".to_owned(),
            at: String::new(),
            timezone: "Europe/Vilnius".to_owned(),
            provider: Some(Provider::Claude),
            model: " ".to_owned(),
            needs: vec![Need::Macos],
            deadline_secs: 3600,
        }
    }

    #[test]
    fn the_form_makes_a_spec_or_says_what_to_fix() {
        let spec = form().spec().expect("a spec");
        assert_eq!(spec.when, ScheduleTime::Cron("0 3 * * *".to_owned()));
        assert_eq!(spec.model, None);
        assert_eq!(spec.needs, vec![Need::Macos]);
        assert_eq!(spec.deadline_secs, 3600);
        assert_eq!(Form::of(&spec).spec(), Ok(spec));
        let once = Form {
            repeats: false,
            at: "2026-12-24 09:00".to_owned(),
            ..form()
        };
        let at: Timestamp = "2026-12-24T07:00:00Z".parse().expect("a time");
        assert_eq!(once.spec().map(|s| s.when), Ok(ScheduleTime::At(at)));
        assert_eq!(
            Form::of(&once.spec().expect("a spec")).at,
            "2026-12-24 09:00"
        );
        for broken in [
            Form {
                cron: "0 3 * *".to_owned(),
                ..form()
            },
            Form {
                name: " ".to_owned(),
                ..form()
            },
            Form {
                timezone: "Mars/Olympus".to_owned(),
                ..form()
            },
            Form {
                repeats: false,
                at: "tomorrow".to_owned(),
                ..form()
            },
            Form {
                project: None,
                ..form()
            },
        ] {
            assert!(broken.spec().is_err(), "{broken:?}");
        }
    }

    #[test]
    fn a_paused_job_says_so_instead_of_its_next_run() {
        let now: Timestamp = "2026-12-17T10:00:00Z".parse().expect("a time");
        let next: Timestamp = "2026-12-18T01:00:00Z".parse().expect("a time");
        let mut job: ScheduleSummary = serde_json::from_value(serde_json::json!({
            "schedule_id": "j1", "name": "Nightly", "prompt": "p", "when": { "cron": "0 3 * * *" },
            "timezone": "Europe/Vilnius", "project_id": "github.com/a/b",
            "created_by": "u1", "created_at": "2026-12-01T00:00:00Z",
        }))
        .expect("a job");
        job.next_fire = Some(next);
        assert_eq!(next_words(&job, now), "Next in 15 h (18 Dec 2026, 03:00)");
        job.schedule.paused = true;
        assert_eq!(next_words(&job, now), "Paused");
    }
}
