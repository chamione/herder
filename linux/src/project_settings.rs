//! A project's settings, as the Mac app's `ProjectSettingsPage`: its name, icon and
//! background, the permissions, account and setup command new sessions start with on each
//! machine, where it is cloned and where it could be, its checked-in skills, and removing it
//! from a machine. Each machine's owners change its settings; changes apply as they are made.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    AccountId, Bytes, CommandBody, CommandResult, HostId, Image, MAX_PROJECT_ICON_BYTES,
    PermissionMode, Project, ProjectId, Role, SessionStatus,
};

use crate::design::{self, Tone};
use crate::destructive::{Removal, Scope};
use crate::session_view::Sender;
use crate::skills::ProjectSkills;

/// The icon backgrounds to choose from; any other `#rrggbb` comes from the config file.
const BACKGROUNDS: [(&str, Option<&str>); 5] = [
    ("None", None),
    ("White", Some("#ffffff")),
    ("Light grey", Some("#e5e5e5")),
    ("Dark grey", Some("#2a2a2a")),
    ("Black", Some("#000000")),
];

pub(crate) const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

pub(crate) fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Read only",
        PermissionMode::Ask => "Ask",
        PermissionMode::AutoEdit => "Auto edit",
        PermissionMode::FullAccess => "Full access",
    }
}

/// A machine with the project: where its clones are and how many sessions it has there.
#[derive(Clone, Debug, PartialEq)]
pub struct Clone {
    pub host_id: HostId,
    pub name: String,
    pub paths: Vec<String>,
    pub sessions: usize,
    /// Sessions that are not archived, which block removing the project from the machine.
    pub live: usize,
    pub owner: bool,
}

/// A machine without the project, which could clone it.
#[derive(Clone, Debug, PartialEq)]
pub struct Missing {
    pub host_id: HostId,
    pub name: String,
    pub connected: bool,
    pub owner: bool,
}

/// Where a project is, and where it could be cloned.
#[derive(Clone, Debug, PartialEq)]
pub struct Reach {
    pub clones: Vec<Clone>,
    /// The `origin` remote of the project's first clone that has one.
    pub remote: Option<String>,
    pub missing: Vec<Missing>,
}

impl Reach {
    pub fn new(project_id: &ProjectId, machines: &[Machine]) -> Self {
        let clones = machines
            .iter()
            .filter_map(|machine| {
                let project = machine
                    .projects
                    .iter()
                    .find(|p| &p.project_id == project_id)?;
                let sessions: Vec<_> = machine
                    .sessions
                    .iter()
                    .filter(|s| s.project_id.as_ref() == Some(project_id))
                    .collect();
                Some(Clone {
                    host_id: machine.host_id.clone(),
                    name: machine.name.clone(),
                    paths: project.paths.clone(),
                    sessions: sessions.len(),
                    live: sessions
                        .iter()
                        .filter(|s| s.status != SessionStatus::Archived)
                        .count(),
                    owner: machine.role == Some(Role::Owner),
                })
            })
            .collect();
        let remote = machines
            .iter()
            .flat_map(|m| &m.projects)
            .find(|p| &p.project_id == project_id && p.remote.is_some())
            .and_then(|p| p.remote.clone());
        let missing = if remote.is_none() {
            Vec::new()
        } else {
            machines
                .iter()
                .filter(|m| {
                    m.hosts.is_empty()
                        && m.role.is_some()
                        && !m.projects.iter().any(|p| &p.project_id == project_id)
                })
                .map(|m| Missing {
                    host_id: m.host_id.clone(),
                    name: m.name.clone(),
                    connected: m.connection == ConnectionState::Connected,
                    owner: m.role == Some(Role::Owner),
                })
                .collect()
        };
        Self {
            clones,
            remote,
            missing,
        }
    }
}

/// "On 2 machines · github.com/acme/web".
fn status(project_id: &ProjectId, machines: &[&Machine]) -> String {
    let count = if machines.len() == 1 {
        "On 1 machine".to_owned()
    } else {
        format!("On {} machines", machines.len())
    };
    format!("{count} · {}", project_id.as_str())
}

/// Who may change the shown machine's settings, when this device may not: above the form.
fn owners_only(machine: &Machine) -> Option<String> {
    (machine.role != Some(Role::Owner))
        .then(|| format!("Only {}’s owners can change these settings", machine.name))
}

/// The name the machine gives the project when none is set: the last segment of its id.
fn default_name(project_id: &ProjectId) -> String {
    project_id
        .as_str()
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(project_id.as_str())
        .to_owned()
}

/// The picture at `path` as an icon: a PNG of at most 256×256 pixels, halved until it fits.
fn icon_png(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let limit = MAX_PROJECT_ICON_BYTES;
    let mut side = 256;
    while side >= 16 {
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, side, side, true)
            .map_err(|_| "That file is not a picture herder can read.".to_owned())?;
        let png = pixbuf
            .save_to_bufferv("png", &[])
            .map_err(|_| "That picture cannot be made into an icon.".to_owned())?;
        if png.len() <= limit {
            return Ok(png);
        }
        side /= 2;
    }
    Err("That picture cannot be made into an icon.".to_owned())
}

/// What the page needs of the window.
pub struct Context {
    pub sender: Sender,
    /// Opens Skills, closing the page.
    pub open_skills: Rc<dyn Fn()>,
}

/// A project's settings page, as a dialog over the window. Cheap to clone.
// screen: project-settings
#[derive(Clone)]
pub struct ProjectSettings {
    dialog: adw::Dialog,
    title: adw::WindowTitle,
    page: adw::PreferencesPage,
    project_id: ProjectId,
    state: Rc<RefCell<State>>,
    context: Rc<Context>,
}

#[derive(Default)]
struct State {
    machines: Vec<Machine>,
    groups: Vec<adw::PreferencesGroup>,
    /// The machine whose new-session settings show.
    shown: Option<HostId>,
    /// The machines a clone is running on.
    cloning: Vec<HostId>,
    error: Option<String>,
}

impl ProjectSettings {
    pub fn new(project_id: ProjectId, context: Context) -> Self {
        let title = adw::WindowTitle::new("Project", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let page = adw::PreferencesPage::new();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title("Project settings")
            .content_width(640)
            .content_height(720)
            .child(&view)
            .build();
        Self {
            dialog,
            title,
            page,
            project_id,
            state: Rc::default(),
            context: Rc::new(context),
        }
    }

    pub fn dialog(&self) -> &adw::Dialog {
        &self.dialog
    }

    /// Takes the machines: redraws, or closes once no machine has the project.
    pub fn show(&self, machines: &[Machine]) {
        if self.state.borrow().machines == machines && !self.state.borrow().groups.is_empty() {
            return;
        }
        self.state.borrow_mut().machines = machines.to_vec();
        if !machines
            .iter()
            .any(|m| m.projects.iter().any(|p| p.project_id == self.project_id))
            && !self.state.borrow().groups.is_empty()
        {
            self.dialog.close();
            return;
        }
        self.redraw();
    }

    fn send(&self, host_id: HostId, command: CommandBody) -> crate::session_view::Reply {
        (self.context.sender)(host_id, command)
    }

    /// Runs a change; a refusal shows on the page.
    fn run(&self, host_id: HostId, command: CommandBody) {
        let reply = self.send(host_id, command);
        let page = self.clone();
        glib::spawn_future_local(async move {
            let error = reply.await.err();
            let changed = page.state.borrow().error != error;
            page.state.borrow_mut().error = error;
            if changed {
                page.redraw();
            }
        });
    }

    fn redraw(&self) {
        let old = std::mem::take(&mut self.state.borrow_mut().groups);
        for group in old {
            self.page.remove(&group);
        }
        let state = self.state.borrow();
        let machines: Vec<&Machine> = state
            .machines
            .iter()
            .filter(|m| m.projects.iter().any(|p| p.project_id == self.project_id))
            .collect();
        let machine = machines
            .iter()
            .find(|m| Some(&m.host_id) == state.shown.as_ref())
            .or(machines.first())
            .copied();
        let project =
            machine.and_then(|m| m.projects.iter().find(|p| p.project_id == self.project_id));
        self.title
            .set_title(project.map_or("Project", |p| p.name.as_str()));
        self.title
            .set_subtitle(&status(&self.project_id, &machines));
        let mut groups = Vec::new();
        match (machine, project) {
            (Some(machine), Some(project)) => {
                if let Some(notice) = owners_only(machine) {
                    let group = adw::PreferencesGroup::new();
                    group.add(&design::callout(Tone::Info, &notice, "", &[]));
                    groups.push(group);
                }
                groups.push(self.appearance(machine, project));
                groups.push(self.new_sessions(machine, project, &machines));
            }
            _ => {
                groups.push(
                    adw::PreferencesGroup::builder()
                        .title("No connected machine has this project")
                        .description("Connect to one of its machines to change its settings.")
                        .build(),
                );
            }
        }
        let reach = Reach::new(&self.project_id, &state.machines);
        groups.push(self.machines_group(&reach, &state.cloning));
        groups.push(self.skills_link(&state.machines));
        if let Some(tasks) = self.tasks_link(&state.machines, project) {
            groups.push(tasks);
        }
        if let Some(error) = &state.error {
            let group = adw::PreferencesGroup::new();
            group.add(&design::callout(
                Tone::Danger,
                "That didn’t work",
                error,
                &[],
            ));
            groups.push(group);
        }
        if !reach.clones.is_empty() {
            groups.push(self.danger_zone(&reach.clones));
        }
        drop(state);
        for group in &groups {
            self.page.add(group);
        }
        self.state.borrow_mut().groups = groups;
    }

    /// The project's icon, name and background, sent to every machine this device owns.
    fn appearance(&self, machine: &Machine, project: &Project) -> adw::PreferencesGroup {
        let owner = machine.role == Some(Role::Owner);
        let group = adw::PreferencesGroup::builder()
            .title("Appearance")
            .sensitive(owner)
            .build();
        let icon = adw::ActionRow::builder()
            .title("Icon")
            .subtitle(if project.icon_uploaded {
                "Uploaded"
            } else if project.icon.is_none() {
                "None found in the clone"
            } else {
                "Found in the clone"
            })
            .build();
        icon.add_suffix(&crate::window::tile(&project.name));
        if project.icon_uploaded {
            let reset = gtk::Button::builder()
                .label("Reset")
                .valign(gtk::Align::Center)
                .build();
            let page = self.clone();
            reset.connect_clicked(move |_| page.upload_icon(None));
            icon.add_suffix(&reset);
        }
        let choose = gtk::Button::builder()
            .label("Choose image…")
            .valign(gtk::Align::Center)
            .build();
        let page = self.clone();
        choose.connect_clicked(move |button| page.choose_icon(button));
        icon.add_suffix(&choose);
        group.add(&icon);

        let name = adw::EntryRow::builder()
            .title("Name")
            .text(&project.name)
            .show_apply_button(true)
            .tooltip_text("Blank goes back to the repository's")
            .build();
        let page = self.clone();
        name.connect_apply(move |row| {
            let name = row.text().trim().to_owned();
            let name = if name.is_empty() {
                default_name(&page.project_id)
            } else {
                name
            };
            page.set_appearance(Some(name), None);
        });
        group.add(&name);

        let mut labels: Vec<String> = BACKGROUNDS.iter().map(|(l, _)| (*l).to_owned()).collect();
        let custom = project
            .icon_background
            .as_deref()
            .filter(|c| !BACKGROUNDS.iter().any(|(_, b)| b == &Some(*c)));
        if let Some(custom) = custom {
            labels.push(custom.to_owned());
        }
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let background = adw::ComboRow::builder()
            .title("Background")
            .subtitle("Fills the tile behind the icon")
            .model(&gtk::StringList::new(&label_refs))
            .build();
        let at = BACKGROUNDS
            .iter()
            .position(|(_, b)| *b == project.icon_background.as_deref())
            .unwrap_or(BACKGROUNDS.len());
        background.set_selected(u32::try_from(at).unwrap_or(0));
        let page = self.clone();
        let custom = custom.map(str::to_owned);
        background.connect_selected_notify(move |row| {
            let at = usize::try_from(row.selected()).unwrap_or(0);
            let colour = BACKGROUNDS
                .get(at)
                .map_or(custom.clone(), |(_, b)| b.map(str::to_owned));
            page.set_appearance(None, Some(colour));
        });
        group.add(&background);
        group
    }

    /// The name and background go to every machine this device owns that lists the project,
    /// keeping each machine's other settings for it.
    fn set_appearance(&self, name: Option<String>, background: Option<Option<String>>) {
        let owned: Vec<(HostId, Project)> = self
            .state
            .borrow()
            .machines
            .iter()
            .filter(|m| m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected)
            .filter_map(|m| {
                let project = m
                    .projects
                    .iter()
                    .find(|p| p.project_id == self.project_id)?;
                Some((m.host_id.clone(), project.clone()))
            })
            .collect();
        for (host_id, project) in owned {
            let name = name.clone().unwrap_or_else(|| project.name.clone());
            let background = background
                .clone()
                .unwrap_or_else(|| project.icon_background.clone());
            if name == project.name && background == project.icon_background {
                continue;
            }
            self.run(host_id, settings_command(&project, Some(name), background));
        }
    }

    fn choose_icon(&self, button: &gtk::Button) {
        let filter = gtk::FileFilter::new();
        filter.add_pixbuf_formats();
        filter.set_name(Some("Images"));
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Choose image…")
            .filters(&filters)
            .build();
        let page = self.clone();
        let parent = button.root().and_downcast::<gtk::Window>();
        dialog.open(
            parent.as_ref(),
            gtk::gio::Cancellable::NONE,
            move |picked| {
                let Some(path) = picked.ok().and_then(|file| file.path()) else {
                    return;
                };
                match icon_png(&path) {
                    Ok(png) => page.upload_icon(Some(png)),
                    Err(err) => {
                        page.state.borrow_mut().error = Some(err);
                        page.redraw();
                    }
                }
            },
        );
    }

    /// Sends the icon to every connected machine this device owns that lists the project, or
    /// clears the uploads with `None`.
    fn upload_icon(&self, png: Option<Vec<u8>>) {
        let hosts: Vec<HostId> = self
            .state
            .borrow()
            .machines
            .iter()
            .filter(|m| m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected)
            .filter(|m| m.projects.iter().any(|p| p.project_id == self.project_id))
            .map(|m| m.host_id.clone())
            .collect();
        for host_id in hosts {
            self.run(
                host_id,
                CommandBody::SetProjectIcon {
                    project_id: self.project_id.clone(),
                    icon: png.clone().map(|data| Image {
                        media_type: "image/png".to_owned(),
                        data: Bytes(data),
                    }),
                },
            );
        }
    }

    /// The settings new sessions start with on the shown one of `machines`.
    fn new_sessions(
        &self,
        machine: &Machine,
        project: &Project,
        machines: &[&Machine],
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("New sessions")
            .build();
        let owner = machine.role == Some(Role::Owner);
        if machines.len() > 1 {
            let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
            let on = adw::ComboRow::builder()
                .title("On")
                .subtitle("Each machine keeps its own")
                .model(&gtk::StringList::new(&names))
                .build();
            let at = machines
                .iter()
                .position(|m| m.host_id == machine.host_id)
                .unwrap_or(0);
            on.set_selected(u32::try_from(at).unwrap_or(0));
            let page = self.clone();
            let hosts: Vec<HostId> = machines.iter().map(|m| m.host_id.clone()).collect();
            on.connect_selected_notify(move |row| {
                let picked = usize::try_from(row.selected())
                    .ok()
                    .and_then(|at| hosts.get(at).cloned());
                page.state.borrow_mut().shown = picked;
                let redraw = page.clone();
                // Not from inside the row's own signal, which the redraw removes.
                glib::idle_add_local_once(move || redraw.redraw());
            });
            group.add(&on);
        }
        let host_id = machine.host_id.clone();
        let save = {
            let page = self.clone();
            let project = project.clone();
            move |change: &dyn Fn(&mut Project)| {
                let mut changed = project.clone();
                change(&mut changed);
                if changed == project {
                    return;
                }
                page.run(
                    host_id.clone(),
                    settings_command(
                        &changed,
                        Some(changed.name.clone()),
                        changed.icon_background.clone(),
                    ),
                );
            }
        };
        let save = Rc::new(save);

        let modes: Vec<&str> = MODES.iter().map(|m| mode_label(*m)).collect();
        let permissions = adw::ComboRow::builder()
            .title("Permissions")
            .subtitle("What agents may do without asking")
            .model(&gtk::StringList::new(&modes))
            .sensitive(owner)
            .build();
        // No mode set starts sessions asking, as Ask does.
        let mode = project
            .default_permission_mode
            .unwrap_or(PermissionMode::Ask);
        let at = MODES.iter().position(|m| *m == mode).unwrap_or(1);
        permissions.set_selected(u32::try_from(at).unwrap_or(1));
        let saved = Rc::clone(&save);
        permissions.connect_selected_notify(move |row| {
            let mode = usize::try_from(row.selected())
                .ok()
                .and_then(|at| MODES.get(at).copied());
            saved(&|p: &mut Project| p.default_permission_mode = mode);
        });
        group.add(&permissions);

        let mut accounts = vec!["Most room left".to_owned()];
        accounts.extend(
            machine
                .accounts
                .iter()
                .map(|a| format!("{} · {}", a.label, crate::draft::provider_name(&a.provider))),
        );
        let account_refs: Vec<&str> = accounts.iter().map(String::as_str).collect();
        let account = adw::ComboRow::builder()
            .title("Account")
            .subtitle("Rotates to another when it runs out")
            .model(&gtk::StringList::new(&account_refs))
            .sensitive(owner)
            .build();
        let ids: Vec<AccountId> = machine
            .accounts
            .iter()
            .map(|a| a.account_id.clone())
            .collect();
        let at = project
            .default_account
            .as_ref()
            .and_then(|id| ids.iter().position(|each| each == id))
            .map_or(0, |at| at + 1);
        account.set_selected(u32::try_from(at).unwrap_or(0));
        let saved = Rc::clone(&save);
        account.connect_selected_notify(move |row| {
            let id = usize::try_from(row.selected())
                .ok()
                .and_then(|at| at.checked_sub(1))
                .and_then(|at| ids.get(at).cloned());
            saved(&|p: &mut Project| p.default_account = id.clone());
        });
        group.add(&account);

        let setup = adw::EntryRow::builder()
            .title("Setup command")
            .text(project.setup_command.as_deref().unwrap_or(""))
            .show_apply_button(true)
            .tooltip_text("Runs once in each new worktree")
            .sensitive(owner)
            .build();
        setup.add_css_class("monospace");
        let saved = Rc::clone(&save);
        setup.connect_apply(move |row| {
            let command = row.text().trim().to_owned();
            saved(&|p: &mut Project| {
                p.setup_command = (!command.is_empty()).then(|| command.clone());
            });
        });
        group.add(&setup);

        let private = adw::SwitchRow::builder()
            .title("Keep artifacts private")
            .subtitle("Shown in the thread, never uploaded for a public link")
            .active(project.private_artifacts)
            .sensitive(owner)
            .build();
        private.connect_active_notify(move |row| {
            let private = row.is_active();
            save(&|p: &mut Project| p.private_artifacts = private);
        });
        group.add(&private);
        group
    }

    /// Each machine with its clones and sessions, then each it could be cloned onto.
    fn machines_group(&self, reach: &Reach, cloning: &[HostId]) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("Machines").build();
        for clone in &reach.clones {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&clone.name))
                .subtitle(glib::markup_escape_text(&clone.paths.join("\n")))
                .subtitle_selectable(true)
                .build();
            let sessions = gtk::Label::new(Some(&if clone.sessions == 1 {
                "1 session".to_owned()
            } else {
                format!("{} sessions", clone.sessions)
            }));
            sessions.add_css_class("dim-label");
            row.add_suffix(&sessions);
            if let Some(path) = clone.paths.first() {
                let copy = gtk::Button::builder()
                    .icon_name("edit-copy-symbolic")
                    .tooltip_text("Copy path")
                    .valign(gtk::Align::Center)
                    .build();
                copy.add_css_class("flat");
                let path = path.clone();
                copy.connect_clicked(move |button| button.clipboard().set_text(&path));
                row.add_suffix(&copy);
            }
            group.add(&row);
        }
        if let Some(remote) = &reach.remote {
            for machine in &reach.missing {
                let busy = cloning.contains(&machine.host_id);
                let detail = if busy {
                    format!("Cloning {remote}…")
                } else if !machine.owner {
                    "Not cloned · only its owners can clone it there".to_owned()
                } else if !machine.connected {
                    "Not cloned · connect to it to clone it there".to_owned()
                } else {
                    format!("Not cloned · clones {remote} into its projects folder")
                };
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&machine.name))
                    .subtitle(glib::markup_escape_text(&detail))
                    .build();
                if busy {
                    row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
                } else {
                    let clone = gtk::Button::builder()
                        .label("Clone")
                        .valign(gtk::Align::Center)
                        .sensitive(machine.owner && machine.connected)
                        .build();
                    let page = self.clone();
                    let (remote, host_id) = (remote.clone(), machine.host_id.clone());
                    clone.connect_clicked(move |_| page.clone_on(&remote, &host_id));
                    row.add_suffix(&clone);
                }
                group.add(&row);
            }
        }
        group
    }

    fn clone_on(&self, remote: &str, host_id: &HostId) {
        self.state.borrow_mut().cloning.push(host_id.clone());
        self.redraw();
        let reply = self.send(
            host_id.clone(),
            CommandBody::CloneProject {
                url: remote.to_owned(),
                path: None,
            },
        );
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let error = match reply.await {
                Ok(CommandResult::ProjectAdded { .. }) => None,
                Ok(_) => Some("the machine did not clone the project".to_owned()),
                Err(err) => Some(err),
            };
            {
                let mut state = page.state.borrow_mut();
                state.cloning.retain(|each| each != &host_id);
                state.error = error;
            }
            page.redraw();
        });
    }

    /// The skills the project checks in, and the way to Skills, where the library is turned
    /// on per machine.
    fn skills_link(&self, machines: &[Machine]) -> adw::PreferencesGroup {
        let count = ProjectSkills::all(machines)
            .iter()
            .find(|p| p.project_id.as_ref() == Some(&self.project_id))
            .map_or(0, |p| p.skills.len());
        let group = adw::PreferencesGroup::builder()
            .title("MCP servers &amp; skills")
            .build();
        let row = adw::ActionRow::builder()
            .title(if count == 0 {
                "No checked-in skills".to_owned()
            } else if count == 1 {
                "1 checked-in skill".to_owned()
            } else {
                format!("{count} checked-in skills")
            })
            .subtitle("The library and MCP servers are set per machine")
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let open = Rc::clone(&self.context.open_skills);
        let dialog = self.dialog.clone();
        row.connect_activated(move |_| {
            dialog.close();
            open();
        });
        group.add(&row);
        group
    }

    /// The project's Basecamp and Jira tasks on each hub, each opening them; none without a
    /// hub.
    fn tasks_link(
        &self,
        machines: &[Machine],
        project: Option<&Project>,
    ) -> Option<adw::PreferencesGroup> {
        let hubs = crate::trackers::task_hubs(machines);
        if hubs.is_empty() {
            return None;
        }
        let group = adw::PreferencesGroup::builder()
            .title("Tasks")
            .description("Basecamp and Jira tasks the hub runs in this project.")
            .build();
        let name = project.map_or_else(|| default_name(&self.project_id), |p| p.name.clone());
        for hub in hubs {
            let row = adw::ActionRow::builder()
                .title("Sources, prompt and how they run")
                .subtitle(format!("On {}", hub.name))
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let (dialog, hub, machines, name) = (
                self.dialog.clone(),
                hub.clone(),
                machines.to_vec(),
                name.clone(),
            );
            let (project_id, sender) = (self.project_id.clone(), self.context.sender.clone());
            row.connect_activated(move |_| {
                crate::trackers::ProjectTasks::open(
                    &dialog,
                    &hub,
                    &project_id,
                    &name,
                    &machines,
                    sender.clone(),
                );
            });
            group.add(&row);
        }
        Some(group)
    }

    /// Removing the project from one of its machines, once its sessions there are archived.
    fn danger_zone(&self, clones: &[Clone]) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("Danger zone")
            .build();
        let row = adw::ActionRow::builder()
            .title("Remove from a machine")
            .subtitle("The clones stay on disk; you can add it again")
            .build();
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).build();
        for clone in clones {
            let label = if clone.live == 0 {
                clone.name.clone()
            } else {
                format!(
                    "{} · archive its {} live session{} first",
                    clone.name,
                    clone.live,
                    if clone.live == 1 { "" } else { "s" }
                )
            };
            let item = gtk::Button::builder()
                .label(label)
                .sensitive(clone.owner && clone.live == 0)
                .build();
            item.add_css_class("flat");
            let page = self.clone();
            let (popover, clone) = (popover.clone(), clone.clone());
            item.connect_clicked(move |_| {
                popover.popdown();
                page.confirm_remove(&clone);
            });
            list.append(&item);
        }
        let remove = gtk::MenuButton::builder()
            .label("Remove…")
            .popover(&popover)
            .valign(gtk::Align::Center)
            .sensitive(clones.iter().any(|c| c.owner))
            .build();
        remove.add_css_class("destructive-action");
        row.add_suffix(&remove);
        group.add(&row);
        group
    }

    fn confirm_remove(&self, clone: &Clone) {
        let name = self.title.title();
        let removal = Removal::new(
            "Remove",
            "project",
            &name,
            Scope::Machine(clone.name.clone()),
        )
        .also("Its clones stay on disk. Archived sessions keep their history.")
        .undo(format!("Add the project to {} again.", clone.name));
        let page = self.clone();
        let host_id = clone.host_id.clone();
        crate::destructive::confirm(&self.page, &removal, move || {
            page.run(
                host_id.clone(),
                CommandBody::RemoveProject {
                    project_id: page.project_id.clone(),
                },
            );
        });
    }
}

/// `set_project_settings` for `project`, with its name and background as given.
fn settings_command(
    project: &Project,
    name: Option<String>,
    background: Option<String>,
) -> CommandBody {
    CommandBody::SetProjectSettings {
        project_id: project.project_id.clone(),
        name,
        default_permission_mode: project.default_permission_mode,
        default_account: project.default_account.clone(),
        setup_command: project.setup_command.clone(),
        icon_background: background,
        private_artifacts: project.private_artifacts,
    }
}

#[cfg(test)]
impl ProjectSettings {
    pub fn rows(&self) -> Vec<adw::PreferencesRow> {
        let mut rows = Vec::new();
        crate::window::find_all_for_test(self.page.upcast_ref(), &mut rows);
        rows
    }

    pub fn subtitle(&self) -> String {
        self.title.subtitle().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_name_is_the_ids_last_segment() {
        assert_eq!(default_name(&ProjectId::new("github.com/acme/web")), "web");
        assert_eq!(default_name(&ProjectId::new("git@host:acme")), "acme");
    }
}
