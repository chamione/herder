//! Tasks (`docs/specs/trackers.md`, "Where people see it"), as the Mac app's `TasksView`: the
//! Basecamp to-dos and Jira issues of every hub this device is on, in two sections, **Assigned
//! to me** and **For the agent**, each grouped by herder project with the tracker projects no
//! herder project takes tasks from last. Each task shows its tracker, title and state, links
//! to its session and pull request, opens its page, and has **Start** while it is not running;
//! one of an unlinked tracker project asks which herder project to run it in.
//!
//! Nothing pushes tasks to the apps: the page asks each hub with `list_tasks` when it shows,
//! on Reload, every 30 seconds while it or a project's list shows, and after a Start.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, ProjectId, SessionId, TaskSection, TaskState, Tracker,
    TrackerTask,
};

use crate::design::{self, Kind, Tone};
use crate::session_view::Sender;
use crate::trackers::OpenUrl;

/// How often the hubs are asked again while Tasks or a project's list shows.
pub const POLL: Duration = Duration::from_secs(30);

/// A task as a hub listed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubTask {
    pub hub: HostId,
    pub task: TrackerTask,
}

/// A section's tasks of one herder project, or of one tracker project no herder project takes
/// tasks from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The herder project's name, or "Basecamp · Website".
    pub title: String,
    /// Whether a herder project takes its tasks: Start runs them there.
    pub linked: bool,
    pub tasks: Vec<HubTask>,
}

/// A section of Tasks, its groups in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub section: TaskSection,
    pub groups: Vec<Group>,
}

/// A section's heading.
pub fn section_title(section: TaskSection) -> &'static str {
    match section {
        TaskSection::AssignedToMe => "Assigned to me",
        TaskSection::ForTheAgent => "For the agent",
    }
}

/// What a section with no tasks says.
pub fn section_empty(section: TaskSection) -> &'static str {
    match section {
        TaskSection::AssignedToMe => "Nothing is assigned to you",
        TaskSection::ForTheAgent => "No tasks for the agent",
    }
}

/// A state's word, and its dot's tone.
pub fn state_words(state: TaskState) -> (&'static str, Tone) {
    match state {
        TaskState::New => ("New", Tone::Neutral),
        TaskState::Queued => ("Queued", Tone::Info),
        TaskState::Running => ("Running", Tone::Success),
        TaskState::PrOpen => ("PR open", Tone::Success),
        TaskState::Failed => ("Failed", Tone::Danger),
        TaskState::ClosedInTracker => ("Closed in tracker", Tone::Neutral),
    }
}

/// Whether a task has **Start**: not while its run waits or goes, which the hub refuses.
pub fn startable(state: TaskState) -> bool {
    !matches!(state, TaskState::Queued | TaskState::Running)
}

/// What a task's row says under its title: its state, the tracker project when the group does
/// not say it, the hub when there are several, and why it failed.
pub fn task_status(task: &HubTask, hub_name: Option<&str>) -> String {
    let mut parts = vec![state_words(task.task.state).0.to_owned()];
    if task.task.project_id.is_some() {
        parts.push(task.task.tracker_project_name.clone());
    }
    if let Some(hub) = hub_name {
        parts.push(format!("on {hub}"));
    }
    if task.task.state == TaskState::Failed
        && let Some(message) = &task.task.message
    {
        parts.push(message.clone());
    }
    parts.join(" · ")
}

/// The sections, Assigned to me first, of `tasks` (of the herder project `only`, when given):
/// each by herder project in name order, then the tracker projects no herder project takes
/// tasks from, by name. A task keeps the order its hub listed it in.
pub fn sections(
    tasks: &[HubTask],
    project_name: impl Fn(&ProjectId) -> String,
    only: Option<&ProjectId>,
) -> Vec<Section> {
    [TaskSection::AssignedToMe, TaskSection::ForTheAgent]
        .into_iter()
        .map(|section| {
            // (unlinked, title, key) → tasks
            let mut groups: Vec<(bool, String, String, Vec<HubTask>)> = Vec::new();
            for task in tasks.iter().filter(|t| {
                t.task.section == section
                    && only.is_none_or(|only| t.task.project_id.as_ref() == Some(only))
            }) {
                let (unlinked, title, key) = match &task.task.project_id {
                    Some(project) => (false, project_name(project), project.to_string()),
                    None => (
                        true,
                        format!(
                            "{} · {}",
                            crate::trackers::name(task.task.task.tracker),
                            task.task.tracker_project_name
                        ),
                        format!(
                            "{}/{}",
                            task.task.task.tracker.as_str(),
                            task.task.tracker_project
                        ),
                    ),
                };
                match groups
                    .iter_mut()
                    .find(|(u, _, k, _)| *u == unlinked && *k == key)
                {
                    Some((_, _, _, found)) => found.push(task.clone()),
                    None => groups.push((unlinked, title, key, vec![task.clone()])),
                }
            }
            groups.sort_by(|a, b| {
                (a.0, a.1.to_lowercase(), &a.2).cmp(&(b.0, b.1.to_lowercase(), &b.2))
            });
            Section {
                section,
                groups: groups
                    .into_iter()
                    .map(|(unlinked, title, _, tasks)| Group {
                        title,
                        linked: !unlinked,
                        tasks,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// How many of the agent's tasks of `project` are open: new, queued or running.
pub fn open_agent_tasks(tasks: &[HubTask], project: &ProjectId) -> usize {
    tasks
        .iter()
        .filter(|t| {
            t.task.section == TaskSection::ForTheAgent
                && t.task.project_id.as_ref() == Some(project)
                && matches!(
                    t.task.state,
                    TaskState::New | TaskState::Queued | TaskState::Running
                )
        })
        .count()
}

/// A project's count, as its button says it: "3 agent tasks".
pub fn count_words(count: usize) -> String {
    if count == 1 {
        "1 agent task".to_owned()
    } else {
        format!("{count} agent tasks")
    }
}

/// A project's count of its open agent tasks, in its list's header: it opens Tasks filtered
/// to the project. Hidden until the project has some.
// screen: project-task-count
pub fn count_button() -> gtk::Button {
    let button = gtk::Button::builder()
        .label(count_words(0))
        .tooltip_text("Show the project’s tasks")
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    button.add_css_class("flat");
    button
}

/// Why a Start failed, in plain words: the hub's reason as a sentence after what failed.
pub fn start_error(title: &str, why: &str) -> String {
    let why = why.trim();
    let mut chars = why.chars();
    let mut sentence: String = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    format!("Couldn’t start “{title}”. {sentence}")
}

/// The hubs Tasks asks: those this device is on, connected.
pub fn hubs(machines: &[Machine]) -> Vec<&Machine> {
    machines
        .iter()
        .filter(|m| {
            crate::hub::is_hub(m) && m.role.is_some() && m.connection == ConnectionState::Connected
        })
        .collect()
}

/// Every herder project the machines list, once each, by name: where Start may run a task.
pub fn projects(machines: &[Machine]) -> Vec<(ProjectId, String)> {
    let mut projects: Vec<(ProjectId, String)> = Vec::new();
    for project in machines.iter().flat_map(|m| &m.projects) {
        if !projects.iter().any(|(id, _)| id == &project.project_id) {
            projects.push((project.project_id.clone(), project.name.clone()));
        }
    }
    projects.sort_by_key(|(_, name)| name.to_lowercase());
    projects
}

/// Opens a session on a machine.
pub type OpenSession = Rc<dyn Fn(&HostId, &SessionId)>;

#[derive(Default)]
struct State {
    machines: Vec<Machine>,
    sender: Option<Sender>,
    open_url: Option<OpenUrl>,
    open_session: Option<OpenSession>,
    /// Why the last Start was refused, in plain words.
    refusal: Option<String>,
    /// Told when the tasks change, for the projects' counts.
    changed: Option<Rc<dyn Fn()>>,
    /// What each hub last answered, in the machines' order.
    read: Vec<(HostId, Result<Vec<TrackerTask>, String>)>,
    /// The herder project the page is filtered to.
    only: Option<ProjectId>,
    /// The tasks being started, by hub, tracker and id.
    starting: Vec<(HostId, Tracker, String)>,
}

/// The Tasks page. Cheap to clone.
// screen: tasks
#[derive(Clone)]
pub struct TasksPage {
    root: adw::ToolbarView,
    status: gtk::Label,
    column: gtk::Box,
    state: Rc<RefCell<State>>,
}

impl Default for TasksPage {
    fn default() -> Self {
        Self::new()
    }
}

impl TasksPage {
    pub fn new() -> Self {
        let title = gtk::Label::builder().label("Tasks").xalign(0.0).build();
        title.add_css_class("page-title");
        let status = gtk::Label::builder().xalign(0.0).wrap(true).build();
        status.add_css_class("meta");
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
        titles.set_valign(gtk::Align::Center);
        titles.append(&title);
        titles.append(&status);
        let reload = design::icon_button("view-refresh-symbolic", "Reload");
        let header = adw::HeaderBar::builder()
            .show_title(false)
            .show_start_title_buttons(false)
            .build();
        header.pack_start(&titles);
        header.pack_end(&reload);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 18);
        column.set_margin_top(18);
        column.set_margin_bottom(24);
        column.set_margin_start(12);
        column.set_margin_end(12);
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(
                    &adw::Clamp::builder()
                        .maximum_size(920)
                        .child(&column)
                        .build(),
                )
                .build(),
        ));
        let page = Self {
            root,
            status,
            column,
            state: Rc::default(),
        };
        let reloaded = page.clone();
        reload.connect_clicked(move |_| reloaded.refresh());
        page.redraw();
        page
    }

    pub fn widget(&self) -> &adw::ToolbarView {
        &self.root
    }

    pub fn set_sender(&self, sender: Sender) {
        self.state.borrow_mut().sender = Some(sender);
    }

    pub fn set_open_session(&self, open: OpenSession) {
        self.state.borrow_mut().open_session = Some(open);
    }

    #[cfg(test)]
    pub fn set_open_url(&self, open: OpenUrl) {
        self.state.borrow_mut().open_url = Some(open);
    }

    pub fn set_changed(&self, changed: Rc<dyn Fn()>) {
        self.state.borrow_mut().changed = Some(changed);
    }

    /// Takes the machines; whether the hubs to ask changed.
    pub fn show(&self, machines: &[Machine]) -> bool {
        let before: Vec<HostId> = hubs(&self.state.borrow().machines)
            .iter()
            .map(|m| m.host_id.clone())
            .collect();
        self.state.borrow_mut().machines = machines.to_vec();
        let now: Vec<HostId> = hubs(machines).iter().map(|m| m.host_id.clone()).collect();
        if before != now {
            self.state
                .borrow_mut()
                .read
                .retain(|(hub, _)| now.contains(hub));
            self.redraw();
        }
        before != now
    }

    /// Filters the page to the herder project `only`, or shows every task.
    pub fn filter(&self, only: Option<ProjectId>) {
        self.state.borrow_mut().only = only;
        self.redraw();
    }

    /// Every task the hubs last listed.
    pub fn tasks(&self) -> Vec<HubTask> {
        self.state
            .borrow()
            .read
            .iter()
            .filter_map(|(hub, read)| read.as_ref().ok().map(|tasks| (hub, tasks)))
            .flat_map(|(hub, tasks)| {
                tasks.iter().map(|task| HubTask {
                    hub: hub.clone(),
                    task: task.clone(),
                })
            })
            .collect()
    }

    /// Asks each hub for its tasks.
    pub fn refresh(&self) {
        let (sender, hubs): (Option<Sender>, Vec<HostId>) = {
            let state = self.state.borrow();
            (
                state.sender.clone(),
                hubs(&state.machines)
                    .iter()
                    .map(|m| m.host_id.clone())
                    .collect(),
            )
        };
        let Some(sender) = sender else {
            return;
        };
        for hub in hubs {
            let reply = sender(hub.clone(), CommandBody::ListTasks);
            let page = self.clone();
            glib::spawn_future_local(async move {
                let read = match reply.await {
                    Ok(CommandResult::Tasks { tasks }) => Ok(tasks),
                    Ok(_) => Err("the hub did not list its tasks".to_owned()),
                    // A hub too old for tasks has none.
                    Err(why) if why == crate::app::NEWER_HERDER => Ok(Vec::new()),
                    Err(why) => Err(why),
                };
                page.took(hub, read);
            });
        }
    }

    /// Takes what `hub` answered; a failure to ask again keeps what it listed before.
    fn took(&self, hub: HostId, read: Result<Vec<TrackerTask>, String>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let order: Vec<HostId> = hubs(&state.machines)
                .iter()
                .map(|m| m.host_id.clone())
                .collect();
            if !order.contains(&hub) {
                return;
            }
            match state.read.iter_mut().find(|(h, _)| *h == hub) {
                Some((_, Ok(_))) if read.is_err() => false,
                Some((_, old)) if *old == read => false,
                Some((_, old)) => {
                    *old = read;
                    true
                }
                None => {
                    state.read.push((hub, read));
                    state
                        .read
                        .sort_by_key(|(h, _)| order.iter().position(|o| o == h));
                    true
                }
            }
        };
        if changed {
            self.redraw();
            let changed = self.state.borrow().changed.clone();
            if let Some(changed) = changed {
                changed();
            }
        }
    }

    fn open_url(&self, url: &str) {
        let open = self.state.borrow().open_url.clone();
        match open {
            Some(open) => open(url),
            None => {
                let window = self.root.root().and_downcast::<gtk::Window>();
                gtk::UriLauncher::new(url).launch(
                    window.as_ref(),
                    gtk::gio::Cancellable::NONE,
                    |_| {},
                );
            }
        }
    }

    /// Starts `task`, in `project` when its tracker project feeds none; a refusal shows over
    /// the tasks in plain words. The tasks are asked for again after.
    fn start(&self, task: &HubTask, project: Option<ProjectId>) {
        let Some(sender) = self.state.borrow().sender.clone() else {
            return;
        };
        let key = (
            task.hub.clone(),
            task.task.task.tracker,
            task.task.task.task_id.clone(),
        );
        self.state.borrow_mut().starting.push(key.clone());
        self.redraw();
        let reply = sender(
            task.hub.clone(),
            CommandBody::StartTask {
                tracker: task.task.task.tracker,
                task_id: task.task.task.task_id.clone(),
                project_id: project,
            },
        );
        let (page, title) = (self.clone(), task.task.title.clone());
        glib::spawn_future_local(async move {
            let answer = reply.await;
            {
                let mut state = page.state.borrow_mut();
                state.starting.retain(|k| *k != key);
                state.refusal = answer.as_ref().err().map(|why| start_error(&title, why));
            }
            match answer {
                Ok(CommandResult::Task { task }) => {
                    {
                        let mut state = page.state.borrow_mut();
                        if let Some((_, Ok(tasks))) =
                            state.read.iter_mut().find(|(h, _)| *h == key.0)
                            && let Some(old) = tasks
                                .iter_mut()
                                .find(|t| t.task.tracker == key.1 && t.task.task_id == key.2)
                        {
                            *old = task;
                        }
                    }
                    page.redraw();
                }
                _ => page.redraw(),
            }
            page.refresh();
        });
    }

    fn redraw(&self) {
        while let Some(child) = self.column.first_child() {
            self.column.remove(&child);
        }
        let (machines, read, only, starting, refusal) = {
            let state = self.state.borrow();
            (
                state.machines.clone(),
                state.read.clone(),
                state.only.clone(),
                state.starting.clone(),
                state.refusal.clone(),
            )
        };
        let hubs = hubs(&machines);
        let several = hubs.len() > 1;
        let hub_name = |id: &HostId| {
            hubs.iter()
                .find(|m| &m.host_id == id)
                .map_or_else(|| id.to_string(), |m| m.name.clone())
        };
        let projects = projects(&machines);
        let project_name = |id: &ProjectId| {
            projects
                .iter()
                .find(|(p, _)| p == id)
                .map_or_else(|| id.to_string(), |(_, name)| name.clone())
        };
        let tasks = self.tasks();
        let shown = sections(&tasks, project_name, only.as_ref());
        let count = |section: TaskSection| {
            shown
                .iter()
                .filter(|s| s.section == section)
                .flat_map(|s| &s.groups)
                .map(|g| g.tasks.len())
                .sum::<usize>()
        };
        self.status.set_label(&if hubs.is_empty() {
            String::new()
        } else {
            format!(
                "{} assigned to you · {} for the agent",
                count(TaskSection::AssignedToMe),
                count(TaskSection::ForTheAgent)
            )
        });
        if hubs.is_empty() {
            self.column.append(
                &adw::StatusPage::builder()
                    .icon_name("checkbox-checked-symbolic")
                    .title("Tasks need a hub")
                    .description(
                        "Basecamp to-dos and Jira issues come through a hub with the \
                         integrations on.",
                    )
                    .build(),
            );
            return;
        }
        if let Some(only) = &only {
            let all = design::button("Show all", Kind::Secondary);
            let page = self.clone();
            all.connect_clicked(move |_| page.filter(None));
            self.column.append(&design::callout(
                Tone::Info,
                &format!("Only {}’s tasks", project_name(only)),
                "",
                &[all],
            ));
        }
        if let Some(refusal) = refusal {
            let dismiss = design::button("Dismiss", Kind::Secondary);
            let page = self.clone();
            dismiss.connect_clicked(move |_| {
                page.state.borrow_mut().refusal = None;
                page.redraw();
            });
            self.column
                .append(&design::callout(Tone::Danger, &refusal, "", &[dismiss]));
        }
        for (hub, read) in &read {
            if let Err(why) = read {
                let again = design::button("Try again", Kind::Secondary);
                let page = self.clone();
                again.connect_clicked(move |_| page.refresh());
                self.column.append(&design::callout(
                    Tone::Danger,
                    &format!("Couldn’t list the tasks on {}", hub_name(hub)),
                    why,
                    &[again],
                ));
            }
        }
        if read.is_empty() {
            let spinner = gtk::Spinner::builder()
                .spinning(true)
                .margin_top(48)
                .build();
            self.column.append(&spinner);
            return;
        }
        for section in shown {
            let heading = gtk::Label::builder()
                .label(section_title(section.section))
                .xalign(0.0)
                .build();
            heading.add_css_class("title-4");
            self.column.append(&heading);
            if section.groups.is_empty() {
                let group = design::group("", None);
                let empty = adw::ActionRow::builder()
                    .title(section_empty(section.section))
                    .build();
                empty.add_css_class("dim-label");
                group.add(&empty);
                self.column.append(&group);
            }
            for group in &section.groups {
                let box_ = design::group(&group.title, None);
                if !group.linked {
                    box_.set_description(Some("Feeds no herder project"));
                }
                for task in &group.tasks {
                    let going = starting.iter().any(|(h, t, id)| {
                        *h == task.hub
                            && *t == task.task.task.tracker
                            && *id == task.task.task.task_id
                    });
                    let hub = several.then(|| hub_name(&task.hub));
                    box_.add(&self.task_row(task, hub.as_deref(), going, &projects));
                }
                self.column.append(&box_);
            }
        }
    }

    /// A task's row: its tracker's logo, title and state, its session's and pull request's
    /// links and Start; the row opens the task's page.
    fn task_row(
        &self,
        task: &HubTask,
        hub: Option<&str>,
        going: bool,
        projects: &[(ProjectId, String)],
    ) -> adw::ActionRow {
        let tracker = task.task.task.tracker;
        let mut suffixes: Vec<gtk::Widget> = Vec::new();
        if let (Some(host), Some(session)) = (&task.task.host_id, &task.task.session_id) {
            let open = design::button("Session", Kind::Ghost);
            open.set_tooltip_text(Some("Open its session in herder"));
            let (page, host, session) = (self.clone(), host.clone(), session.clone());
            open.connect_clicked(move |_| {
                let open = page.state.borrow().open_session.clone();
                if let Some(open) = open {
                    open(&host, &session);
                }
            });
            suffixes.push(open.upcast());
        }
        if let Some(url) = &task.task.pr_url {
            let open = design::button("Pull request", Kind::Ghost);
            open.set_tooltip_text(Some(url));
            let (page, url) = (self.clone(), url.clone());
            open.connect_clicked(move |_| page.open_url(&url));
            suffixes.push(open.upcast());
        }
        if startable(task.task.state) {
            suffixes.push(self.start_button(task, going, projects));
        }
        let (_, tone) = state_words(task.task.state);
        let row = design::status_row(
            &task.task.title,
            &task_status(task, hub),
            Some(tone),
            Some(&crate::integrations::logo(
                Some(crate::trackers::logo(tracker)),
                28,
            )),
            &suffixes,
            false,
        );
        row.set_activatable(true);
        row.set_tooltip_text(Some(&format!("Open in {}", crate::trackers::name(tracker))));
        let (page, url) = (self.clone(), task.task.task.url.clone());
        row.connect_activated(move |_| page.open_url(&url));
        row
    }

    /// **Start**: a button for a task whose tracker project feeds a herder project; for one
    /// that feeds none, a menu of the herder projects to run it in.
    // screen: task-start
    fn start_button(
        &self,
        task: &HubTask,
        going: bool,
        projects: &[(ProjectId, String)],
    ) -> gtk::Widget {
        if task.task.project_id.is_some() {
            let start = design::button("Start", Kind::Secondary);
            start.set_sensitive(!going);
            let (page, task) = (self.clone(), task.clone());
            start.connect_clicked(move |_| page.start(&task, None));
            return start.upcast();
        }
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let heading = gtk::Label::builder()
            .label("Run it in")
            .xalign(0.0)
            .margin_start(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        heading.add_css_class("dim-label");
        list.append(&heading);
        let popover = gtk::Popover::new();
        for (id, name) in projects {
            let entry = design::button(name, Kind::Ghost);
            entry.set_halign(gtk::Align::Fill);
            let (page, task, id, popover) =
                (self.clone(), task.clone(), id.clone(), popover.clone());
            entry.connect_clicked(move |_| {
                popover.popdown();
                page.start(&task, Some(id.clone()));
            });
            list.append(&entry);
        }
        if projects.is_empty() {
            list.append(
                &gtk::Label::builder()
                    .label("No herder projects yet")
                    .margin_start(8)
                    .margin_end(8)
                    .build(),
            );
        }
        popover.set_child(Some(&list));
        let menu = gtk::MenuButton::builder()
            .label("Start")
            .popover(&popover)
            .valign(gtk::Align::Center)
            .tooltip_text("Pick the herder project to run it in")
            .sensitive(!going)
            .build();
        menu.upcast()
    }
}

#[cfg(test)]
pub mod fixtures {
    use herder_protocol::{
        HostId, ProjectId, SessionId, TaskRef, TaskSection, TaskState, Tracker, TrackerTask,
    };

    /// A task of the fake trackers.
    pub fn task(
        tracker: Tracker,
        id: &str,
        title: &str,
        section: TaskSection,
        project: Option<&str>,
        state: TaskState,
    ) -> TrackerTask {
        let (tracker_project, tracker_project_name, url) = match tracker {
            Tracker::Basecamp => (
                "2085958499",
                "Website",
                format!("https://3.basecamp.com/1/buckets/2085958499/todos/{id}"),
            ),
            Tracker::Jira => (
                "WEB",
                "WEB",
                format!("https://acme.atlassian.net/browse/{id}"),
            ),
        };
        let ran = !matches!(state, TaskState::New);
        TrackerTask {
            task: TaskRef {
                tracker,
                task_id: id.to_owned(),
                url,
            },
            title: title.to_owned(),
            tracker_project: tracker_project.to_owned(),
            tracker_project_name: tracker_project_name.to_owned(),
            section,
            project_id: project.map(ProjectId::new),
            state,
            host_id: ran.then(|| HostId::new("devbox")),
            session_id: (ran && state != TaskState::Queued).then(|| SessionId::new("s-r5")),
            pr_url: (state == TaskState::PrOpen)
                .then(|| "https://github.com/herder-sh/herder/pull/1400".to_owned()),
            message: (state == TaskState::Failed)
                .then(|| "the run ended without a pull request".to_owned()),
        }
    }

    /// The tasks home-hub lists: one in every state, assigned to the person and the agent's,
    /// linked to `project` or not.
    pub fn tasks(project: &str) -> Vec<TrackerTask> {
        use TaskSection::{AssignedToMe, ForTheAgent};
        use TaskState::*;
        vec![
            task(
                Tracker::Jira,
                "WEB-12",
                "Fix the login redirect",
                AssignedToMe,
                Some(project),
                New,
            ),
            task(
                Tracker::Jira,
                "WEB-31",
                "Cache the avatars",
                AssignedToMe,
                None,
                PrOpen,
            ),
            task(
                Tracker::Basecamp,
                "7001",
                "Add a dark mode toggle",
                ForTheAgent,
                Some(project),
                Running,
            ),
            task(
                Tracker::Basecamp,
                "7002",
                "Translate the settings page",
                ForTheAgent,
                Some(project),
                Queued,
            ),
            task(
                Tracker::Basecamp,
                "7003",
                "Update the pricing table",
                ForTheAgent,
                Some(project),
                PrOpen,
            ),
            task(
                Tracker::Basecamp,
                "7004",
                "Retire the old API keys",
                ForTheAgent,
                Some(project),
                Failed,
            ),
            task(
                Tracker::Basecamp,
                "7005",
                "Move the blog to the new host",
                ForTheAgent,
                Some(project),
                ClosedInTracker,
            ),
            task(
                Tracker::Jira,
                "WEB-40",
                "Index the search page",
                ForTheAgent,
                Some(project),
                New,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{HostId, ProjectId, TaskSection, TaskState, Tracker};

    use super::fixtures::task;
    use super::*;

    fn on(hub: &str, task: TrackerTask) -> HubTask {
        HubTask {
            hub: HostId::new(hub),
            task,
        }
    }

    fn named(id: &ProjectId) -> String {
        match id.to_string().as_str() {
            "p-site" => "Website".to_owned(),
            "p-app" => "app".to_owned(),
            other => other.to_owned(),
        }
    }

    #[test]
    fn tasks_are_grouped_by_herder_project_with_unlinked_tracker_projects_last() {
        use TaskSection::{AssignedToMe, ForTheAgent};
        let tasks = vec![
            on(
                "h",
                task(
                    Tracker::Jira,
                    "WEB-1",
                    "unlinked",
                    AssignedToMe,
                    None,
                    TaskState::New,
                ),
            ),
            on(
                "h",
                task(
                    Tracker::Jira,
                    "WEB-2",
                    "site",
                    AssignedToMe,
                    Some("p-site"),
                    TaskState::New,
                ),
            ),
            on(
                "h",
                task(
                    Tracker::Basecamp,
                    "3",
                    "app",
                    AssignedToMe,
                    Some("p-app"),
                    TaskState::New,
                ),
            ),
            on(
                "h",
                task(
                    Tracker::Basecamp,
                    "4",
                    "agent",
                    ForTheAgent,
                    Some("p-app"),
                    TaskState::Running,
                ),
            ),
            on(
                "h",
                task(
                    Tracker::Basecamp,
                    "5",
                    "app again",
                    AssignedToMe,
                    Some("p-app"),
                    TaskState::New,
                ),
            ),
        ];
        let shown = sections(&tasks, named, None);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0].section, AssignedToMe);
        let groups: Vec<(&str, bool, Vec<&str>)> = shown[0]
            .groups
            .iter()
            .map(|g| {
                (
                    g.title.as_str(),
                    g.linked,
                    g.tasks.iter().map(|t| t.task.title.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            vec![
                ("app", true, vec!["app", "app again"]),
                ("Website", true, vec!["site"]),
                ("Jira · WEB", false, vec!["unlinked"]),
            ]
        );
        assert_eq!(shown[1].section, ForTheAgent);
        assert_eq!(shown[1].groups.len(), 1);
        assert_eq!(shown[1].groups[0].tasks[0].task.title, "agent");
    }

    #[test]
    fn a_project_filters_tasks_to_its_own() {
        let tasks: Vec<HubTask> = fixtures::tasks("p-app")
            .into_iter()
            .map(|t| on("h", t))
            .collect();
        let only = ProjectId::new("p-app");
        let shown = sections(&tasks, named, Some(&only));
        let all: Vec<&HubTask> = shown
            .iter()
            .flat_map(|s| &s.groups)
            .flat_map(|g| &g.tasks)
            .collect();
        assert_eq!(all.len(), 7);
        assert!(
            all.iter()
                .all(|t| t.task.project_id.as_ref() == Some(&only))
        );
    }

    #[test]
    fn a_projects_count_is_its_open_agent_tasks() {
        let tasks: Vec<HubTask> = fixtures::tasks("p-app")
            .into_iter()
            .map(|t| on("h", t))
            .collect();
        // Running, queued and new; not the PR open, failed, closed or assigned ones.
        assert_eq!(open_agent_tasks(&tasks, &ProjectId::new("p-app")), 3);
        assert_eq!(open_agent_tasks(&tasks, &ProjectId::new("p-site")), 0);
        assert_eq!(count_words(1), "1 agent task");
        assert_eq!(count_words(3), "3 agent tasks");
    }

    #[test]
    fn each_state_has_its_word_and_start_waits_for_a_run_to_end() {
        let words: Vec<&str> = [
            TaskState::New,
            TaskState::Queued,
            TaskState::Running,
            TaskState::PrOpen,
            TaskState::Failed,
            TaskState::ClosedInTracker,
        ]
        .into_iter()
        .map(|s| state_words(s).0)
        .collect();
        assert_eq!(
            words,
            [
                "New",
                "Queued",
                "Running",
                "PR open",
                "Failed",
                "Closed in tracker"
            ]
        );
        assert!(startable(TaskState::New));
        assert!(startable(TaskState::Failed));
        assert!(startable(TaskState::PrOpen));
        assert!(startable(TaskState::ClosedInTracker));
        assert!(!startable(TaskState::Queued));
        assert!(!startable(TaskState::Running));
    }

    #[test]
    fn a_rows_status_says_state_tracker_project_hub_and_why_it_failed() {
        let failed = on(
            "h",
            task(
                Tracker::Basecamp,
                "9",
                "t",
                TaskSection::ForTheAgent,
                Some("p-app"),
                TaskState::Failed,
            ),
        );
        assert_eq!(
            task_status(&failed, Some("home-hub")),
            "Failed · Website · on home-hub · the run ended without a pull request"
        );
        let unlinked = on(
            "h",
            task(
                Tracker::Jira,
                "WEB-1",
                "t",
                TaskSection::AssignedToMe,
                None,
                TaskState::New,
            ),
        );
        assert_eq!(task_status(&unlinked, None), "New");
    }

    #[test]
    fn a_refused_start_says_why_in_a_sentence() {
        assert_eq!(
            start_error("Fix it", "Jira task WEB-1 is already running"),
            "Couldn’t start “Fix it”. Jira task WEB-1 is already running."
        );
        assert_eq!(
            start_error("Fix it", "connect your own Jira account to start its tasks"),
            "Couldn’t start “Fix it”. Connect your own Jira account to start its tasks."
        );
        assert_eq!(
            start_error("Fix it", crate::app::NEWER_HERDER),
            format!("Couldn’t start “Fix it”. {}", crate::app::NEWER_HERDER)
        );
    }
}
