//! Skills, as the Mac app's (`SkillsView.swift`, `Skills.swift`): three tabs. **Library**:
//! every skill with the providers it reaches and its switch: one for every machine on the hub's
//! library, and one per machine that keeps its own. **Account**: the skills in each account's
//! own folder. **Project**: the skills checked in to a project. Owners add, import, edit and
//! delete skills; members only look.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    Bytes, CommandBody, HostId, ProjectId, Provider, Role, SessionSkill, SkillFile, SkillSource,
};

use crate::design::{DestructiveAction, Scope, confirm_destructive};
use crate::session_view::Sender;

/// Shows a refusal over the window.
pub type Toast = Rc<dyn Fn(&str)>;

/// A change of the library on its way to the machines.
type Write = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>>>>;

/// The Skills page's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Library,
    Account,
    Project,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Library, Tab::Account, Tab::Project];

    fn name(self) -> &'static str {
        match self {
            Tab::Library => "library",
            Tab::Account => "account",
            Tab::Project => "project",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Tab::Library => "Library",
            Tab::Account => "Accounts",
            Tab::Project => "Projects",
        }
    }

    /// What the tab lists, and where that comes from.
    pub fn about(self) -> &'static str {
        match self {
            Tab::Library => {
                "Every machine gives the library's skills on to the agents it runs. Linked to a \
                 hub, the library is the hub's, and a switch turns a skill on or off on every \
                 machine; else a switch turns it on or off on one machine."
            }
            Tab::Account => {
                "The skills in each account's own folder, such as ~/.claude/skills. Change them \
                 with that account's CLI."
            }
            Tab::Project => {
                "The skills a project checks in to .claude/skills or .agents/skills. They show \
                 once one of its sessions runs."
            }
        }
    }
}

// The library as the machines have it.

/// One machine's library.
#[derive(Clone, Debug, PartialEq)]
pub struct Checkout {
    pub host_id: HostId,
    pub name: String,
    pub connected: bool,
    pub owner: bool,
    /// Whether the machine has reported its library yet.
    pub reported: bool,
    /// Whether its library is the hub's, shared by every machine linked to it; `false` while
    /// it is the machine's own.
    pub hub: bool,
}

impl Checkout {
    /// Whether the user may change the library through this machine now.
    pub fn writable(&self) -> bool {
        self.connected && self.owner && self.reported
    }

    /// Why the user can't change the library through this machine, in their words; `None`
    /// when they can.
    pub fn read_only_reason(&self) -> Option<String> {
        if !self.owner {
            Some(format!(
                "Only {}'s owners can turn its skills on or off",
                self.name
            ))
        } else if !self.connected {
            Some(format!("{} is offline", self.name))
        } else if !self.reported {
            Some(format!("{} hasn't reported its skills yet", self.name))
        } else {
            None
        }
    }
}

/// A skill on one machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub host_id: HostId,
    pub enabled: bool,
    /// The providers whose CLIs load it there; none while it is disabled.
    pub providers: Vec<Provider>,
    /// Whether the user may turn it on or off there now.
    pub changeable: bool,
}

/// A skill of the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// The machines that have it, in the machines' order.
    pub machines: Vec<Presence>,
}

impl Skill {
    /// Every provider it reaches on any machine, by name.
    pub fn providers(&self) -> Vec<Provider> {
        let mut providers: Vec<Provider> = Vec::new();
        for provider in self.machines.iter().flat_map(|m| &m.providers) {
            if !providers.contains(provider) {
                providers.push(provider.clone());
            }
        }
        providers.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        providers
    }
}

/// The skill library: each machine's and every skill on any machine. The machines linked to a
/// hub, and the hub, share the hub's library, which a write to any one of them changes; a
/// machine with no hub keeps its own, which the app writes to one by one.
#[derive(Clone, Debug, PartialEq)]
pub struct Library {
    /// Every machine that keeps a library: every daemon, and a hub once it reports one.
    pub checkouts: Vec<Checkout>,
    /// Every skill on any machine, by name.
    pub skills: Vec<Skill>,
}

impl Library {
    pub fn new(machines: &[Machine]) -> Self {
        let daemons: Vec<&Machine> = machines
            .iter()
            .filter(|m| m.hosts.is_empty() || m.skills.is_some())
            .collect();
        let checkouts: Vec<Checkout> = daemons
            .iter()
            .map(|machine| {
                let status = machine.skills.as_ref();
                Checkout {
                    host_id: machine.host_id.clone(),
                    name: machine.name.clone(),
                    connected: machine.connection == ConnectionState::Connected,
                    owner: machine.role == Some(Role::Owner),
                    reported: status.is_some(),
                    hub: status.is_some_and(|s| s.hub),
                }
            })
            .collect();
        let mut skills: BTreeMap<String, Skill> = BTreeMap::new();
        for (machine, checkout) in daemons.iter().zip(&checkouts) {
            for skill in machine.skills.iter().flat_map(|s| &s.skills) {
                skills
                    .entry(skill.name.clone())
                    .or_insert_with(|| Skill {
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                        machines: Vec::new(),
                    })
                    .machines
                    .push(Presence {
                        host_id: machine.host_id.clone(),
                        enabled: skill.enabled,
                        providers: skill.providers.clone(),
                        changeable: checkout.writable(),
                    });
            }
        }
        Self {
            checkouts,
            skills: skills.into_values().collect(),
        }
    }

    /// Whether the library shown is the hub's: a machine reports it is.
    pub fn hub(&self) -> bool {
        self.checkouts.iter().any(|c| c.hub)
    }

    /// The machine a change of the hub's library goes through: the first the user can write to.
    pub fn hub_writer(&self) -> Option<&HostId> {
        self.checkouts
            .iter()
            .find(|c| c.hub && c.writable())
            .map(|c| &c.host_id)
    }

    /// The machine a write goes through: the hub's library's writer, else the first machine
    /// the user can write to.
    pub fn writer(&self) -> Option<&HostId> {
        self.hub_writer().or_else(|| {
            self.checkouts
                .iter()
                .find(|c| c.writable())
                .map(|c| &c.host_id)
        })
    }

    /// The machines a write goes to: one for the hub's library, which the hub gives the rest,
    /// then every machine with a library of its own the user can write to.
    pub fn writers(&self) -> Vec<HostId> {
        let mut writers: Vec<HostId> = self.hub_writer().cloned().into_iter().collect();
        writers.extend(
            self.checkouts
                .iter()
                .filter(|c| !c.hub && c.writable())
                .map(|c| c.host_id.clone()),
        );
        writers
    }

    /// The machines a change of a skill reaches, by name: every one on the hub's library once
    /// one of them takes it, and those with their own the change is written to.
    pub fn reach(&self) -> Vec<String> {
        let through_hub = self.hub_writer().is_some();
        self.checkouts
            .iter()
            .filter(|c| if c.hub { through_hub } else { c.writable() })
            .map(|c| c.name.clone())
            .collect()
    }

    /// Where a change of a skill lands, for its confirmation: every machine when it reaches all
    /// of them, else the ones it reaches.
    pub fn scope(&self) -> Scope {
        let names = self.reach();
        if names.len() > 1 && names.len() == self.checkouts.len() {
            Scope::AllMachines
        } else {
            Scope::Machine(join_names(&names))
        }
    }

    /// Writing over or deleting the skill `name`: `verb` it, with `consequences`.
    pub fn destructive(
        &self,
        verb: &str,
        name: &str,
        mut consequences: Vec<String>,
    ) -> DestructiveAction {
        let delete = verb == "Delete";
        if delete && self.hub_writer().is_some() {
            consequences.push("Every machine linked to your hub loses the skill.".to_owned());
        }
        DestructiveAction {
            verb: verb.to_owned(),
            object: "skill".to_owned(),
            identity: name.to_owned(),
            detail: String::new(),
            scope: self.scope(),
            preposition: if delete { "from" } else { "on" }.to_owned(),
            consequences,
            recovery: None,
            irreversible: Some(
                if delete {
                    "Its instructions and files are gone. To use it again, you have to write it again."
                } else {
                    "Its current instructions and files are gone. To use them again, you have to \
                     write them again."
                }
                .to_owned(),
            ),
        }
    }

    /// The page's status line: "14 in library".
    pub fn status(&self) -> String {
        if self.checkouts.is_empty() {
            return String::new();
        }
        format!("{} in library", self.skills.len())
    }
}

/// A project's skills, the ones checked in to its repository.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectSkills {
    pub project_id: Option<ProjectId>,
    pub name: String,
    /// By path, each once however many sessions see it.
    pub skills: Vec<SessionSkill>,
}

impl ProjectSkills {
    /// The project skills of every project with a live session that sees some, by name.
    pub fn all(machines: &[Machine]) -> Vec<ProjectSkills> {
        let mut found: HashMap<Option<ProjectId>, (String, BTreeMap<String, SessionSkill>)> =
            HashMap::new();
        for machine in machines
            .iter()
            .filter(|m| m.connection == ConnectionState::Connected)
        {
            for head in &machine.sessions {
                let skills: Vec<&SessionSkill> = machine
                    .session_skills
                    .get(&head.session_id)
                    .into_iter()
                    .flatten()
                    .filter(|s| s.source == SkillSource::Project)
                    .collect();
                if skills.is_empty() {
                    continue;
                }
                let project_id = head.project_id.clone();
                let name = machine
                    .projects
                    .iter()
                    .find(|p| Some(&p.project_id) == project_id.as_ref())
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| {
                        project_id
                            .as_ref()
                            .map_or("No project yet".to_owned(), |id| id.as_str().to_owned())
                    });
                let entry = found
                    .entry(project_id)
                    .or_insert_with(|| (name, BTreeMap::new()));
                for skill in skills {
                    let path = skill.path.clone().unwrap_or_else(|| skill.name.clone());
                    entry.1.entry(path).or_insert_with(|| skill.clone());
                }
            }
        }
        let mut all: Vec<ProjectSkills> = found
            .into_iter()
            .map(|(project_id, (name, skills))| ProjectSkills {
                project_id,
                name,
                skills: skills.into_values().collect(),
            })
            .collect();
        all.sort_by_key(|p| p.name.to_lowercase());
        all
    }
}

/// The skills in one account's own config dir, with the machine it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountSkills {
    /// The account's label and machine.
    pub title: String,
    pub skills: Vec<SessionSkill>,
}

impl AccountSkills {
    pub fn all(machines: &[Machine]) -> Vec<AccountSkills> {
        machines
            .iter()
            .flat_map(|machine| {
                machine
                    .skills
                    .iter()
                    .flat_map(|s| &s.accounts)
                    .map(move |account| {
                        let label = machine
                            .accounts
                            .iter()
                            .find(|a| a.account_id == account.account_id)
                            .map_or_else(
                                || account.account_id.as_str().to_owned(),
                                |a| a.label.clone(),
                            );
                        AccountSkills {
                            title: format!("{label} · {}", machine.name),
                            skills: account.skills.clone(),
                        }
                    })
            })
            .collect()
    }
}

// A skill as the app writes it.

/// Most characters a skill name may have, as the protocol allows.
const MAX_NAME: usize = 64;

/// Whether `name` may name a skill, as the daemon checks it: lowercase ASCII letters, digits
/// and hyphens, neither starting nor ending with a hyphen nor holding two in a row.
/// Names as a sentence lists them: "studio", "studio and laptop", "a, b and c".
pub fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// The `SKILL.md` of a skill: front matter with the name and the description on one line,
/// then the instructions.
pub fn skill_markdown(name: &str, description: &str, body: &str) -> String {
    let description = description
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "---\nname: {name}\ndescription: {}\n---\n\n{}\n",
        yaml_scalar(&description),
        body.trim()
    )
}

/// `text` as a YAML scalar on one line: bare when YAML reads it back unchanged, quoted
/// otherwise.
fn yaml_scalar(text: &str) -> String {
    let plain = !text.is_empty()
        && !text.contains(": ")
        && !text.contains(" #")
        && !text.ends_with(':')
        && !text
            .chars()
            .next()
            .is_some_and(|c| "-?:,[]{}#&*!|>'\"%@`".contains(c));
    if plain {
        text.to_owned()
    } else if !text.contains('"') && !text.contains('\\') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

/// A valid skill name made of a folder's name: lowercased, each run of other characters a
/// hyphen.
pub fn folder_name(folder: &str) -> String {
    let mut name = String::new();
    for c in folder.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    while name.ends_with('-') {
        name.pop();
    }
    name.chars().take(MAX_NAME).collect()
}

/// The files of the skill folder at `dir`, which has a `SKILL.md` at its top, as `put_skill`
/// takes them: every file but the hidden ones, with paths relative to it.
pub fn folder_files(dir: &Path) -> Result<Vec<SkillFile>, String> {
    let shown = dir.file_name().map_or_else(
        || dir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    if !dir.join("SKILL.md").is_file() {
        return Err(format!("{shown} has no SKILL.md at its top."));
    }
    let unreadable = |_| format!("{shown} cannot be read.");
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(at) = dirs.pop() {
        for entry in std::fs::read_dir(&at).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let kind = entry.file_type().map_err(unreadable)?;
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                use std::os::unix::fs::PermissionsExt;
                let data = std::fs::read(&path).map_err(unreadable)?;
                let executable =
                    entry.metadata().map_err(unreadable)?.permissions().mode() & 0o111 != 0;
                let Ok(relative) = path.strip_prefix(dir) else {
                    continue;
                };
                files.push(SkillFile {
                    path: relative.to_string_lossy().into_owned(),
                    data: Bytes(data),
                    executable,
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn provider_name(provider: &Provider) -> String {
    herder_client_core::catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |e| e.display_name.to_owned(),
    )
}

// The page.

/// Skills, in three tabs. Cheap to clone.
// screen: skills
#[derive(Clone)]
pub struct SkillsPage {
    root: adw::ToolbarView,
    status: gtk::Label,
    pages: Rc<Vec<(Tab, adw::PreferencesPage, gtk::StackPage)>>,
    import: gtk::Button,
    new_skill: gtk::Button,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    machines: Vec<Machine>,
    sender: Option<Sender>,
    toast: Option<Toast>,
    /// The groups each tab shows, to remove on a redraw.
    groups: Vec<(Tab, adw::PreferencesGroup)>,
    /// The skills whose machines show.
    expanded: Vec<String>,
    /// The project the Project tab shows.
    project: Option<Option<ProjectId>>,
}

impl SkillsPage {
    pub fn new() -> Self {
        let title = gtk::Label::builder().label("Skills").xalign(0.0).build();
        title.add_css_class("page-title");
        // A narrow window wraps the status onto more lines rather than cutting it.
        let status = gtk::Label::builder().xalign(0.0).wrap(true).build();
        status.add_css_class("meta");
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
        titles.set_valign(gtk::Align::Center);
        titles.append(&title);
        titles.append(&status);
        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        let mut pages = Vec::new();
        for tab in Tab::ALL {
            let page = adw::PreferencesPage::new();
            let stack_page = stack.add_titled(&page, Some(tab.name()), tab.title());
            pages.push((tab, page, stack_page));
        }
        let switcher = gtk::StackSwitcher::builder().stack(&stack).build();
        // What the shown tab is for, behind an info button rather than under the tabs.
        let about = crate::design::icon_button("help-about-symbolic", Tab::Library.about());
        stack.connect_visible_child_name_notify({
            let about = about.clone();
            move |stack| {
                let name = stack.visible_child_name();
                if let Some(tab) = Tab::ALL
                    .into_iter()
                    .find(|t| Some(t.name()) == name.as_deref())
                {
                    about.set_tooltip_text(Some(tab.about()));
                }
            }
        });
        let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tabs.set_halign(gtk::Align::Center);
        tabs.set_margin_top(12);
        tabs.append(&switcher);
        tabs.append(&about);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&tabs);
        content.append(&stack);
        let import = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Import")
            .build();
        import.add_css_class("flat");
        let new_label = gtk::Label::new(Some("New skill"));
        let new_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        new_content.append(&gtk::Image::from_icon_name("list-add-symbolic"));
        new_content.append(&new_label);
        let new_skill = gtk::Button::builder()
            .child(&new_content)
            .tooltip_text("New skill")
            .build();
        new_skill.add_css_class("header-action");
        let header = adw::HeaderBar::builder()
            .show_title(false)
            .show_start_title_buttons(false)
            .build();
        header.pack_start(&titles);
        header.pack_end(&new_skill);
        header.pack_end(&import);
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(&content));
        let this = Self {
            root,
            status,
            pages: Rc::new(pages),
            import,
            new_skill,
            state: Rc::default(),
        };
        let page = this.clone();
        this.import.connect_clicked(move |_| page.open_import());
        let page = this.clone();
        this.new_skill
            .connect_clicked(move |_| page.open_editor(None));
        this.redraw();
        this
    }

    pub fn widget(&self) -> &adw::ToolbarView {
        &self.root
    }

    pub fn set_sender(&self, sender: Sender) {
        self.state.borrow_mut().sender = Some(sender);
    }

    pub fn set_toast(&self, toast: Toast) {
        self.state.borrow_mut().toast = Some(toast);
    }

    /// Takes the machines, and redraws when they changed.
    pub fn show(&self, machines: &[Machine]) {
        if self.state.borrow().machines == machines {
            return;
        }
        self.state.borrow_mut().machines = machines.to_vec();
        self.redraw();
    }

    /// The library as the machines last reported it.
    fn library(&self) -> Library {
        Library::new(&self.state.borrow().machines)
    }

    /// Asks before writing `files` over the library's skill `name` over `anchor`, then writes
    /// them and closes `dialog`; a refusal shows as a toast.
    fn confirm_replace(
        &self,
        anchor: &gtk::Button,
        dialog: &adw::Dialog,
        name: String,
        files: Vec<SkillFile>,
        consequences: Vec<String>,
    ) {
        let destructive = self.library().destructive("Replace", &name, consequences);
        let (page, dialog) = (self.clone(), dialog.clone());
        confirm_destructive(anchor, &destructive, move || {
            let write = page.write(CommandBody::PutSkill {
                name: name.clone(),
                files: files.clone(),
            });
            let (page, dialog, name) = (page.clone(), dialog.clone(), name.clone());
            glib::spawn_future_local(async move {
                match write.await {
                    Ok(()) => {
                        dialog.close();
                    }
                    Err(err) => page.toast(&format!("Could not replace {name}: {err}")),
                }
            });
        });
    }

    /// Whether the library has a skill named `name`.
    fn has(&self, name: &str) -> bool {
        self.library().skills.iter().any(|s| s.name == name)
    }

    fn toast(&self, message: &str) {
        let toast = self.state.borrow().toast.clone();
        if let Some(toast) = toast {
            toast(message);
        }
    }

    /// Sends `command` to `host_id`, then says why it failed, headed `failure`.
    fn run(&self, host_id: HostId, command: CommandBody, failure: String) {
        let Some(sender) = self.state.borrow().sender.clone() else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            if let Err(err) = sender(host_id, command).await {
                page.toast(&format!("{failure}: {err}"));
            }
        });
    }

    /// Sends a change of the library to the machines it goes to.
    fn write(&self, command: CommandBody) -> Write {
        let writers = Library::new(&self.state.borrow().machines).writers();
        let sender = self.state.borrow().sender.clone();
        Box::pin(async move {
            let sender = sender.ok_or("No machine you own is connected.")?;
            if writers.is_empty() {
                return Err("No machine you own is connected.".to_owned());
            }
            for host_id in writers {
                sender(host_id, command.clone()).await?;
            }
            Ok(())
        })
    }

    fn redraw(&self) {
        let (library, accounts, projects, expanded, picked) = {
            let state = self.state.borrow();
            (
                Library::new(&state.machines),
                AccountSkills::all(&state.machines),
                ProjectSkills::all(&state.machines),
                state.expanded.clone(),
                state.project.clone(),
            )
        };
        self.status.set_label(&library.status());
        self.status.set_visible(!library.status().is_empty());
        self.import.set_visible(library.writer().is_some());
        self.new_skill.set_visible(library.writer().is_some());
        let counts = [
            library.skills.len(),
            accounts.iter().map(|a| a.skills.len()).sum(),
            projects.iter().map(|p| p.skills.len()).sum(),
        ];
        for ((tab, _, stack_page), count) in self.pages.iter().zip(counts) {
            stack_page.set_title(&format!("{} {count}", tab.title()));
        }
        let old: Vec<(Tab, adw::PreferencesGroup)> =
            std::mem::take(&mut self.state.borrow_mut().groups);
        for (tab, group) in old {
            self.page(tab).remove(&group);
        }
        let mut groups = Vec::new();
        groups.extend(
            self.library_tab(&library, &expanded)
                .into_iter()
                .map(|g| (Tab::Library, g)),
        );
        groups.extend(
            account_tab(&accounts)
                .into_iter()
                .map(|g| (Tab::Account, g)),
        );
        groups.extend(
            self.project_tab(&projects, picked)
                .into_iter()
                .map(|g| (Tab::Project, g)),
        );
        for (tab, group) in &groups {
            self.page(*tab).add(group);
        }
        self.state.borrow_mut().groups = groups;
    }

    fn page(&self, tab: Tab) -> &adw::PreferencesPage {
        self.pages
            .iter()
            .find(|(each, _, _)| *each == tab)
            .map_or(&self.pages[0].1, |(_, page, _)| page)
    }

    fn library_tab(&self, library: &Library, expanded: &[String]) -> Vec<adw::PreferencesGroup> {
        if library.checkouts.is_empty() {
            return vec![empty(
                "No machine yet",
                "Skills live on your machines; add one under Hub.",
            )];
        }
        let mut groups = Vec::new();
        if library.skills.is_empty() {
            let lead = if library.writer().is_some() {
                "Write one with New skill, or import a folder or a git repository. "
            } else {
                ""
            };
            groups.push(empty(
                "No skills yet",
                &format!("{lead}{}", Tab::Library.about()),
            ));
        } else {
            let group = adw::PreferencesGroup::new();
            for skill in &library.skills {
                group.add(&self.skill_row(library, skill, expanded));
            }
            groups.push(group);
        }
        if library.hub() {
            let row = adw::ActionRow::builder()
                .title("Synced through your hub")
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("emblem-synchronizing-symbolic"));
            let group = adw::PreferencesGroup::new();
            group.add(&row);
            groups.push(group);
        }
        if library.writer().is_none() {
            let text = if library.checkouts.iter().any(|c| c.owner) {
                "Connect a machine you own to change the library."
            } else {
                "Only a machine's owners can change its library."
            };
            let row = adw::ActionRow::builder().title(text).build();
            row.add_prefix(&gtk::Image::from_icon_name("changes-prevent-symbolic"));
            row.add_css_class("dim-label");
            let group = adw::PreferencesGroup::new();
            group.add(&row);
            groups.push(group);
        }
        groups
    }

    /// A skill with the providers it reaches and its actions; open, its switch per machine.
    fn skill_row(&self, library: &Library, skill: &Skill, expanded: &[String]) -> adw::ExpanderRow {
        let row = adw::ExpanderRow::builder()
            .title(glib::markup_escape_text(&skill.name))
            .subtitle(glib::markup_escape_text(&skill.description))
            // A long name wraps, at its hyphens, rather than being cut; the description takes
            // two lines, and the tooltip has both.
            .title_lines(3)
            .subtitle_lines(2)
            .tooltip_text(format!("{}\n{}", skill.name, skill.description).trim_end())
            .expanded(expanded.contains(&skill.name))
            .build();
        row.add_css_class("skill-row");
        let providers = skill.providers();
        let reaches = gtk::Label::new(Some(&if providers.is_empty() {
            "None".to_owned()
        } else {
            providers
                .iter()
                .map(provider_name)
                .collect::<Vec<_>>()
                .join(", ")
        }));
        reaches.add_css_class("dim-label");
        reaches.set_tooltip_text(Some("The provider CLIs it reaches"));
        row.add_suffix(&reaches);
        if library.writer().is_some() {
            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text(format!("Replace {}…", skill.name))
                .valign(gtk::Align::Center)
                .build();
            edit.add_css_class("flat");
            let page = self.clone();
            let editing = (skill.name.clone(), skill.description.clone());
            edit.connect_clicked(move |_| page.open_editor(Some(editing.clone())));
            let delete = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text(format!("Delete {}", skill.name))
                .valign(gtk::Align::Center)
                .build();
            delete.add_css_class("flat");
            let page = self.clone();
            let name = skill.name.clone();
            delete.connect_clicked(move |button| page.confirm_delete(button, &name));
            row.add_suffix(&edit);
            row.add_suffix(&delete);
        }
        if library.hub() {
            row.add_row(&self.hub_switch(library, skill));
        }
        for checkout in library.checkouts.iter().filter(|c| !c.hub) {
            match skill
                .machines
                .iter()
                .find(|p| p.host_id == checkout.host_id)
            {
                // Not a greyed switch: the state as a word, and why it can't change.
                Some(presence) if !presence.changeable => {
                    let state = gtk::Label::new(Some(if presence.enabled { "On" } else { "Off" }));
                    state.add_css_class("dim-label");
                    let fixed = adw::ActionRow::builder()
                        .title(glib::markup_escape_text(&checkout.name))
                        .subtitle(glib::markup_escape_text(
                            &checkout.read_only_reason().unwrap_or_default(),
                        ))
                        .build();
                    fixed.add_suffix(&state);
                    row.add_row(&fixed);
                }
                Some(presence) => {
                    let switch = adw::SwitchRow::builder()
                        .title(glib::markup_escape_text(&checkout.name))
                        .active(presence.enabled)
                        .build();
                    let page = self.clone();
                    let (name, host_id) = (skill.name.clone(), checkout.host_id.clone());
                    switch.connect_active_notify(move |switch| {
                        let enabled = switch.is_active();
                        let on = if enabled { "on" } else { "off" };
                        page.run(
                            host_id.clone(),
                            CommandBody::SetSkillEnabled {
                                name: name.clone(),
                                enabled,
                            },
                            format!("Could not turn {name} {on}"),
                        );
                    });
                    row.add_row(&switch);
                }
                None => {
                    // The row names the machine, so its second line need not again.
                    let missing = adw::ActionRow::builder()
                        .title(glib::markup_escape_text(&checkout.name))
                        .subtitle("Not on this machine")
                        .title_lines(1)
                        .build();
                    row.add_row(&missing);
                }
            }
        }
        let page = self.clone();
        let name = skill.name.clone();
        row.connect_expanded_notify(move |row| {
            let mut state = page.state.borrow_mut();
            state.expanded.retain(|each| each != &name);
            if row.is_expanded() {
                state.expanded.push(name.clone());
            }
        });
        row
    }

    /// The skill's switch on the hub's library: sent to one machine, it turns the skill on or
    /// off on every one.
    fn hub_switch(&self, library: &Library, skill: &Skill) -> adw::PreferencesRow {
        let title = "Every machine linked to your hub";
        let hub: Vec<&Checkout> = library.checkouts.iter().filter(|c| c.hub).collect();
        let enabled = skill
            .machines
            .iter()
            .find(|p| hub.iter().any(|c| c.host_id == p.host_id))
            .is_some_and(|p| p.enabled);
        let Some(writer) = library.hub_writer().cloned() else {
            // Not a greyed switch: the state as a word, and why it can't change.
            let state = gtk::Label::new(Some(if enabled { "On" } else { "Off" }));
            state.add_css_class("dim-label");
            let reason = hub
                .first()
                .and_then(|c| c.read_only_reason())
                .unwrap_or_default();
            let fixed = adw::ActionRow::builder()
                .title(title)
                .subtitle(glib::markup_escape_text(&reason))
                .build();
            fixed.add_suffix(&state);
            return fixed.upcast();
        };
        let switch = adw::SwitchRow::builder()
            .title(title)
            .active(enabled)
            .build();
        let page = self.clone();
        let name = skill.name.clone();
        switch.connect_active_notify(move |switch| {
            let enabled = switch.is_active();
            let on = if enabled { "on" } else { "off" };
            page.run(
                writer.clone(),
                CommandBody::SetSkillEnabled {
                    name: name.clone(),
                    enabled,
                },
                format!("Could not turn {name} {on}"),
            );
        });
        switch.upcast()
    }

    /// The project skills of one project: the one picked, else the first.
    fn project_tab(
        &self,
        projects: &[ProjectSkills],
        picked: Option<Option<ProjectId>>,
    ) -> Vec<adw::PreferencesGroup> {
        let shown = picked
            .and_then(|picked| projects.iter().find(|p| p.project_id == picked))
            .or_else(|| projects.first());
        let Some(shown) = shown else {
            return vec![empty("No project skills", Tab::Project.about())];
        };
        let group = adw::PreferencesGroup::new();
        if projects.len() > 1 {
            let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
            let combo = adw::ComboRow::builder()
                .title("Project")
                .model(&gtk::StringList::new(&names))
                .build();
            if let Some(at) = projects.iter().position(|p| p == shown) {
                combo.set_selected(u32::try_from(at).unwrap_or(0));
            }
            let page = self.clone();
            let ids: Vec<Option<ProjectId>> =
                projects.iter().map(|p| p.project_id.clone()).collect();
            combo.connect_selected_notify(move |combo| {
                let picked = usize::try_from(combo.selected())
                    .ok()
                    .and_then(|at| ids.get(at).cloned());
                page.state.borrow_mut().project = picked;
                let redraw = page.clone();
                // Not from inside the combo's own signal, which the redraw removes.
                glib::idle_add_local_once(move || redraw.redraw());
            });
            group.add(&combo);
        } else {
            group.set_title(&glib::markup_escape_text(&shown.name));
        }
        let skills = adw::PreferencesGroup::new();
        for skill in &shown.skills {
            skills.add(&sourced_row(
                skill,
                skill.path.as_deref().unwrap_or(&skill.name),
            ));
        }
        vec![group, skills]
    }

    fn confirm_delete(&self, parent: &gtk::Button, name: &str) {
        let destructive = self.library().destructive(
            "Delete",
            name,
            vec!["Its folder and every file in it are deleted.".to_owned()],
        );
        let page = self.clone();
        let name = name.to_owned();
        confirm_destructive(parent, &destructive, move || {
            let write = page.write(CommandBody::DeleteSkill { name: name.clone() });
            let page = page.clone();
            let name = name.clone();
            glib::spawn_future_local(async move {
                if let Err(err) = write.await {
                    page.toast(&format!("Could not delete {name}: {err}"));
                }
            });
        });
    }

    /// Writes a skill's `SKILL.md`: a new one, or one of the library's by name and description.
    fn open_editor(&self, editing: Option<(String, String)>) {
        skill_editor(self, editing).present(Some(&self.root));
    }

    fn open_import(&self) {
        skill_import(self).present(Some(&self.root));
    }
}

/// A tab with nothing to list: what it would list, and where that comes from.
fn empty(title: &str, text: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder()
        .title(title)
        .description(text)
        .build()
}

/// An account or project skill, with where it is.
fn sourced_row(skill: &SessionSkill, place: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&skill.name))
        .subtitle(glib::markup_escape_text(&skill.description))
        .build();
    row.add_css_class("skill-row");
    let place = gtk::Label::builder()
        .label(place)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(32)
        .build();
    place.add_css_class("dim-label");
    row.add_suffix(&place);
    row
}

fn account_tab(accounts: &[AccountSkills]) -> Vec<adw::PreferencesGroup> {
    if accounts.is_empty() {
        return vec![empty("No account skills", Tab::Account.about())];
    }
    let group = adw::PreferencesGroup::new();
    let mut rows: Vec<(&SessionSkill, &str)> = accounts
        .iter()
        .flat_map(|a| a.skills.iter().map(move |s| (s, a.title.as_str())))
        .collect();
    rows.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    for (skill, place) in rows {
        group.add(&sourced_row(skill, place));
    }
    vec![group]
}

/// A sheet's frame as the Mac's `SheetScaffold` has it: its title and subtitle in the header,
/// its action at the header's end, then its content, a hint and an error line.
struct Sheet {
    dialog: adw::Dialog,
    content: gtk::Box,
    action: gtk::Button,
    hint: gtk::Label,
    error: gtk::Label,
}

impl Sheet {
    fn new(title: &str, subtitle: &str, action: &str) -> Self {
        let action = gtk::Button::builder().label(action).build();
        action.add_css_class("suggested-action");
        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(title, subtitle))
            .build();
        header.pack_end(&action);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let hint = gtk::Label::builder().xalign(0.0).wrap(true).build();
        hint.add_css_class("dim-label");
        hint.add_css_class("caption");
        let error = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        error.add_css_class("error");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_top(12);
        body.set_margin_bottom(24);
        body.set_margin_start(24);
        body.set_margin_end(24);
        body.append(&content);
        body.append(&hint);
        body.append(&error);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .child(&body)
                .build(),
        ));
        let dialog = adw::Dialog::builder()
            .title(title)
            .content_width(520)
            .child(&view)
            .build();
        Self {
            dialog,
            content,
            action,
            hint,
            error,
        }
    }

    /// Runs `write` from the action: closes the sheet once it is done, else shows why not.
    fn on_action(&self, write: impl Fn() -> Option<Write> + 'static) {
        let dialog = self.dialog.clone();
        let error = self.error.clone();
        self.action.connect_clicked(move |button| {
            let Some(done) = write() else { return };
            button.set_sensitive(false);
            let (dialog, error, button) = (dialog.clone(), error.clone(), button.clone());
            glib::spawn_future_local(async move {
                match done.await {
                    Ok(()) => {
                        dialog.close();
                    }
                    Err(err) => {
                        error.set_label(&err);
                        error.set_visible(true);
                        button.set_sensitive(true);
                    }
                }
            });
        });
    }
}

/// A text box for instructions, in Markdown.
fn instructions_box() -> (gtk::Widget, gtk::TextView) {
    let text = gtk::TextView::builder()
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(10)
        .right_margin(10)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(180)
        .child(&text)
        .build();
    scroll.add_css_class("card");
    (scroll.upcast(), text)
}

/// Writes a skill's `SKILL.md`: its name, description and instructions.
// screen: skill-editor
fn skill_editor(page: &SkillsPage, editing: Option<(String, String)>) -> adw::Dialog {
    let is_new = editing.is_none();
    let (name, description) = editing.unwrap_or_default();
    let sheet = Sheet::new(
        &if is_new {
            "New skill".to_owned()
        } else {
            format!("Replace {name}")
        },
        "Saved to the library on your machines",
        if is_new { "Save" } else { "Replace…" },
    );
    let warning = crate::design::callout(
        crate::design::Tone::Warning,
        "Saving replaces the skill on every machine it reaches",
        REPLACE_HINT,
        &[],
    );
    warning.set_visible(!is_new);
    sheet.content.append(&warning);
    let fields = adw::PreferencesGroup::new();
    let name_row = adw::EntryRow::builder()
        .title("Name")
        .text(&name)
        .editable(is_new)
        .build();
    name_row.add_css_class("monospace");
    let description_row = adw::EntryRow::builder()
        .title("Description")
        .text(&description)
        .build();
    fields.add(&name_row);
    fields.add(&description_row);
    sheet.content.append(&fields);
    let heading = gtk::Label::builder()
        .label("Instructions")
        .xalign(0.0)
        .build();
    heading.add_css_class("heading");
    let (instructions, body) = instructions_box();
    sheet.content.append(&heading);
    sheet.content.append(&instructions);
    let ready = {
        let (name_row, description_row) = (name_row.clone(), description_row.clone());
        move || is_valid_name(&name_row.text()) && !description_row.text().trim().is_empty()
    };
    let action = sheet.action.clone();
    let check = {
        let (page, name_row, hint) = (page.clone(), name_row.clone(), warning.clone());
        Rc::new(move || {
            action.set_sensitive(ready());
            // A new skill named as one of the library's replaces it, so the sheet says so.
            let replaces = page.has(&name_row.text());
            action.set_label(if replaces { "Replace…" } else { "Save" });
            hint.set_visible(replaces);
        })
    };
    check();
    let checked = Rc::clone(&check);
    name_row.connect_changed(move |_| checked());
    description_row.connect_changed(move |_| check());
    let page = page.clone();
    let (dialog, anchor) = (sheet.dialog.clone(), sheet.action.clone());
    sheet.on_action(move || {
        let name = name_row.text().to_string();
        let buffer = body.buffer();
        let markdown = skill_markdown(
            &name,
            &description_row.text(),
            &buffer.text(&buffer.start_iter(), &buffer.end_iter(), false),
        );
        let files = vec![SkillFile {
            path: "SKILL.md".to_owned(),
            data: Bytes(markdown.into_bytes()),
            executable: false,
        }];
        if page.has(&name) {
            page.confirm_replace(
                &anchor,
                &dialog,
                name,
                files,
                vec![
                    "Its instructions become the ones written here.".to_owned(),
                    "Its other files are deleted.".to_owned(),
                ],
            );
            return None;
        }
        Some(page.write(CommandBody::PutSkill { name, files }))
    });
    sheet.dialog
}

/// What the editor says when it writes over a skill of the library.
const REPLACE_HINT: &str = "herder can't read a skill's files back, so its current instructions \
                            aren't shown. Saving writes a new SKILL.md with only what is here and \
                            deletes the skill's other files.";

/// Imports a skill: a folder picked on this device, or one in a git repository.
// screen: skill-import
fn skill_import(page: &SkillsPage) -> adw::Dialog {
    const FOLDER_HINT: &str = "A folder with a SKILL.md at its top; all of it is copied.";
    const GIT_HINT: &str = "The machine clones it with its own git access. A skill of the same \
                            name already in the library is replaced.";
    let sheet = Sheet::new(
        "Import skill",
        "Copied into the library on your machines",
        "Import",
    );
    sheet.hint.set_label(FOLDER_HINT);
    let folder_toggle = gtk::ToggleButton::builder()
        .label("Folder")
        .tooltip_text("On this device")
        .active(true)
        .build();
    let git_toggle = gtk::ToggleButton::builder()
        .label("Git")
        .tooltip_text("From a repository")
        .group(&folder_toggle)
        .build();
    let toggles = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    toggles.add_css_class("linked");
    toggles.set_halign(gtk::Align::Start);
    toggles.append(&folder_toggle);
    toggles.append(&git_toggle);
    sheet.content.append(&toggles);

    let folder_fields = adw::PreferencesGroup::new();
    let choose = adw::ActionRow::builder()
        .title("Folder")
        .subtitle("Choose a folder…")
        .activatable(true)
        .build();
    choose.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
    let name_row = adw::EntryRow::builder()
        .title("Name")
        .visible(false)
        .build();
    name_row.add_css_class("monospace");
    folder_fields.add(&choose);
    folder_fields.add(&name_row);
    let git_fields = adw::PreferencesGroup::builder().visible(false).build();
    let url_row = adw::EntryRow::builder()
        .title("https://github.com/you/skills.git")
        .build();
    url_row.add_css_class("monospace");
    let path_row = adw::EntryRow::builder()
        .title("skills/review-pr, or empty for the whole repository")
        .build();
    path_row.add_css_class("monospace");
    git_fields.add(&url_row);
    git_fields.add(&path_row);
    sheet.content.append(&folder_fields);
    let replacing = crate::design::callout(
        crate::design::Tone::Warning,
        "The library has a skill of this name",
        "Importing replaces it, with all of its files, on every machine it reaches.",
        &[],
    );
    replacing.set_visible(false);
    sheet.content.append(&replacing);
    sheet.content.append(&git_fields);

    let files: Rc<RefCell<Vec<SkillFile>>> = Rc::default();
    let ready = {
        let (folder_toggle, files, name_row, url_row) = (
            folder_toggle.clone(),
            Rc::clone(&files),
            name_row.clone(),
            url_row.clone(),
        );
        move || {
            if folder_toggle.is_active() {
                !files.borrow().is_empty() && is_valid_name(&name_row.text())
            } else {
                !url_row.text().trim().is_empty()
            }
        }
    };
    let action = sheet.action.clone();
    let check: Rc<dyn Fn()> = {
        let (page, folder_toggle, name_row) =
            (page.clone(), folder_toggle.clone(), name_row.clone());
        Rc::new(move || {
            action.set_sensitive(ready());
            let replaces = folder_toggle.is_active() && page.has(&name_row.text());
            action.set_label(if replaces { "Replace…" } else { "Import" });
            replacing.set_visible(replaces);
        })
    };
    check();
    {
        let (check, hint, folder_fields, git_fields) = (
            Rc::clone(&check),
            sheet.hint.clone(),
            folder_fields.clone(),
            git_fields.clone(),
        );
        folder_toggle.connect_toggled(move |toggle| {
            let folder = toggle.is_active();
            folder_fields.set_visible(folder);
            git_fields.set_visible(!folder);
            hint.set_label(if folder { FOLDER_HINT } else { GIT_HINT });
            check();
        });
    }
    for row in [&name_row, &url_row] {
        let check = Rc::clone(&check);
        row.connect_changed(move |_| check());
    }
    {
        let (check, files, name_row, error) = (
            Rc::clone(&check),
            Rc::clone(&files),
            name_row.clone(),
            sheet.error.clone(),
        );
        choose.connect_activated(move |row| {
            let dialog = gtk::FileDialog::builder().title("Choose a folder").build();
            let (check, files, name_row, error, row) = (
                Rc::clone(&check),
                Rc::clone(&files),
                name_row.clone(),
                error.clone(),
                row.clone(),
            );
            let parent = row.root().and_downcast::<gtk::Window>();
            dialog.select_folder(
                parent.as_ref(),
                gtk::gio::Cancellable::NONE,
                move |picked| {
                    let Some(path) = picked.ok().and_then(|folder| folder.path()) else {
                        return;
                    };
                    pick_folder(&path, &files, &row, &name_row, &error);
                    check();
                },
            );
        });
    }
    let page = page.clone();
    let (dialog, anchor) = (sheet.dialog.clone(), sheet.action.clone());
    sheet.on_action(move || {
        let command = if folder_toggle.is_active() {
            let name = name_row.text().to_string();
            let files = files.borrow().clone();
            if page.has(&name) {
                let count = files.len();
                page.confirm_replace(
                    &anchor,
                    &dialog,
                    name,
                    files,
                    vec![format!(
                        "Its files become the {count} in the folder; the others are deleted."
                    )],
                );
                return None;
            }
            CommandBody::PutSkill { name, files }
        } else {
            let path = path_row.text().trim().to_owned();
            CommandBody::ImportSkill {
                git_url: url_row.text().trim().to_owned(),
                path: (!path.is_empty()).then_some(path),
            }
        };
        Some(page.write(command))
    });
    sheet.dialog
}

/// Takes the folder picked for an import: its files and a name made of it, or why not.
fn pick_folder(
    path: &Path,
    files: &RefCell<Vec<SkillFile>>,
    row: &adw::ActionRow,
    name_row: &adw::EntryRow,
    error: &gtk::Label,
) {
    match folder_files(path) {
        Ok(picked) => {
            let folder = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let count = picked.len();
            row.set_subtitle(&glib::markup_escape_text(&format!(
                "{folder} · {count} file{}",
                if count == 1 { "" } else { "s" }
            )));
            name_row.set_text(&folder_name(&folder));
            name_row.set_visible(true);
            *files.borrow_mut() = picked;
            error.set_visible(false);
        }
        Err(err) => {
            row.set_subtitle("Choose a folder…");
            name_row.set_visible(false);
            files.borrow_mut().clear();
            error.set_label(&err);
            error.set_visible(true);
        }
    }
}

#[cfg(test)]
impl SkillsPage {
    pub fn texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        for (_, page, _) in self.pages.iter() {
            crate::window::collect_labels_for_test(page.upcast_ref(), &mut texts);
        }
        texts
    }

    pub fn tab_titles(&self) -> Vec<String> {
        self.pages
            .iter()
            .map(|(_, _, page)| page.title().map(|t| t.to_string()).unwrap_or_default())
            .collect()
    }

    pub fn rows(&self, tab: Tab) -> Vec<adw::PreferencesRow> {
        let mut rows = Vec::new();
        crate::window::find_all_for_test(self.page(tab).upcast_ref(), &mut rows);
        rows
    }

    pub fn header_buttons(&self) -> (gtk::Button, gtk::Button) {
        (self.import.clone(), self.new_skill.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_the_user_cannot_change_says_why() {
        let checkout = |connected, owner, reported| Checkout {
            host_id: HostId::new("box"),
            name: "build-box".to_owned(),
            connected,
            owner,
            reported,
            hub: false,
        };
        assert_eq!(checkout(true, true, true).read_only_reason(), None);
        assert_eq!(
            checkout(true, false, true).read_only_reason().as_deref(),
            Some("Only build-box's owners can turn its skills on or off")
        );
        assert_eq!(
            checkout(false, true, true).read_only_reason().as_deref(),
            Some("build-box is offline")
        );
        assert_eq!(
            checkout(true, true, false).read_only_reason().as_deref(),
            Some("build-box hasn't reported its skills yet")
        );
    }

    #[test]
    fn a_change_says_what_is_lost_for_good() {
        let library = Library {
            checkouts: Vec::new(),
            skills: Vec::new(),
        };
        let replace = library.destructive("Replace", "deploy", Vec::new());
        assert!(replace.recovery.is_none());
        assert_eq!(
            replace.irreversible_message(),
            "Its current instructions and files are gone. To use them again, you have to write \
             them again."
        );
        let delete = library.destructive("Delete", "deploy", Vec::new());
        assert_eq!(
            delete.irreversible_message(),
            "Its instructions and files are gone. To use it again, you have to write it again."
        );
    }

    #[test]
    fn the_hubs_library_is_written_through_one_machine_and_reaches_every_one() {
        let checkout = |id: &str, connected, hub| Checkout {
            host_id: HostId::new(id),
            name: id.to_owned(),
            connected,
            owner: true,
            reported: true,
            hub,
        };
        let library = Library {
            checkouts: vec![
                checkout("laptop", false, true),
                checkout("devbox", true, true),
                checkout("build-box", true, true),
                checkout("pi", true, false),
            ],
            skills: Vec::new(),
        };
        assert!(library.hub());
        assert_eq!(library.writer(), Some(&HostId::new("devbox")));
        assert_eq!(
            library.writers(),
            [HostId::new("devbox"), HostId::new("pi")]
        );
        assert_eq!(library.scope(), Scope::AllMachines);
        let delete = library.destructive("Delete", "deploy", Vec::new());
        assert_eq!(
            delete.consequences,
            ["Every machine linked to your hub loses the skill."]
        );

        // Without a hub, each machine keeps its own, and a write goes to each.
        let own = Library {
            checkouts: vec![checkout("devbox", true, false), checkout("pi", true, false)],
            skills: Vec::new(),
        };
        assert!(!own.hub());
        assert_eq!(own.writers(), [HostId::new("devbox"), HostId::new("pi")]);
        assert!(
            own.destructive("Delete", "deploy", Vec::new())
                .consequences
                .is_empty()
        );
    }

    #[test]
    fn names_are_checked_as_the_daemon_does_and_made_from_folders() {
        assert!(is_valid_name("review-pr"));
        assert!(is_valid_name("a1"));
        for bad in ["", "-a", "a-", "a--b", "Review", "a_b", &"a".repeat(65)] {
            assert!(!is_valid_name(bad), "{bad}");
        }
        assert_eq!(folder_name("My Skill (v2)!"), "my-skill-v2");
        assert_eq!(folder_name("__x__"), "x");
    }

    #[test]
    fn the_markdown_has_front_matter_with_a_safe_description() {
        assert_eq!(
            skill_markdown("review-pr", "Review a PR\n  carefully", "  Steps.\n"),
            "---\nname: review-pr\ndescription: Review a PR carefully\n---\n\nSteps.\n"
        );
        assert_eq!(yaml_scalar("When: always"), "\"When: always\"");
        assert_eq!(yaml_scalar("say \"hi\": now"), "'say \"hi\": now'");
        assert_eq!(yaml_scalar("-dash"), "\"-dash\"");
    }

    #[test]
    fn a_folder_is_read_without_its_hidden_files() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let skill = dir.path().join("Review PR");
        std::fs::create_dir_all(skill.join("scripts")).expect("dirs");
        std::fs::create_dir_all(skill.join(".git")).expect("dirs");
        std::fs::write(skill.join("SKILL.md"), "---\n").expect("written");
        std::fs::write(skill.join("scripts/run.sh"), "#!/bin/sh\n").expect("written");
        std::fs::write(skill.join(".git/HEAD"), "x").expect("written");
        std::fs::write(skill.join(".hidden"), "x").expect("written");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            skill.join("scripts/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        let files = folder_files(&skill).expect("the files");
        let paths: Vec<(&str, bool)> = files
            .iter()
            .map(|f| (f.path.as_str(), f.executable))
            .collect();
        assert_eq!(paths, [("SKILL.md", false), ("scripts/run.sh", true)]);
        assert_eq!(
            folder_files(dir.path()),
            Err(format!(
                "{} has no SKILL.md at its top.",
                dir.path().file_name().expect("a name").to_string_lossy()
            ))
        );
    }
}
